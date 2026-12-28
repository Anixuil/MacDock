//! Native island system tools. User actions and subscription changes enter
//! through the main frame loop. No capture or recording starts during polling.
mod auto_scroll;
mod battery;
mod capture;
mod devices;
mod files;
mod image;
mod media;
mod ocr;
mod record;
mod scroll;
mod selection;
mod storage;
mod text;
mod text_review;
mod tools;
mod topmost;
mod ui;
mod writes;

use super::api::{Action, Activity, Context, Effect, InputKind, Module, Page, Row};
use crate::{i18n::t, shell};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use tools::{Kind, Notice, Request, Task};

pub(crate) use text::translation;
pub(crate) use topmost::translation as topmost_translation;
pub(crate) const SCREENSHOT: u32 = 1;
pub(crate) const RECORD: u32 = 2;
pub(crate) const TOGGLE_TOPMOST: u32 = 1;
const SCREEN_READY: u32 = 101;
const MOVIE_READY: u32 = 102;
const SOUND: u32 = 3;
const MIC: u32 = 4;
const CURSOR: u32 = 5;
const SMOOTH: u32 = 6;
const STOP: u32 = 7;
const PAUSE: u32 = 8;
const REVIEW: u32 = 9;
const REVEAL: u32 = 10;
const COPY: u32 = 11;
const SHELF: u32 = 12;
const UNPIN: u32 = 13;
const CLOSE_TOOLS: u32 = 14;
const RETURN_EDITOR: u32 = 15;

struct Translation {
    source: String,
    reply: std::sync::mpsc::Sender<TranslationReply>,
}

enum TranslationReply {
    Apply(String),
    Resume,
    Cancel,
}

impl Translation {
    fn accepts(&self, source: &str, text: &str) -> bool {
        self.source == source
            && !source.trim().is_empty()
            && !text.trim().is_empty()
            && !text.contains('\0')
            && text.chars().count() <= 16_384
    }
}

static DEVICE_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Windows may deliver several notifications for a single USB device.
pub(crate) fn device_change() {
    DEVICE_EPOCH.fetch_add(1, Ordering::Relaxed);
}

fn pref(ctx: &Context, key: &str) -> Vec<Effect> {
    vec![Effect::Set(key.into(), json!(!ctx.on(key)))]
}

fn remaining(secs: u64) -> String {
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

#[derive(Default)]
struct EyeCare {
    next: Option<Instant>,
    suspended: Option<Duration>,
    interval: u64,
    rest_until: Option<Instant>,
    deferred: bool,
}

impl EyeCare {
    fn settings(ctx: &Context) -> (u64, u64) {
        let work = ctx.settings["system_focus_minutes"]
            .as_u64()
            .unwrap_or(20)
            .clamp(1, 180);
        let rest = ctx.settings["system_focus_seconds"]
            .as_u64()
            .unwrap_or(20)
            .clamp(5, 600);
        (work * 60, rest)
    }

    fn reset(&mut self, now: Instant, interval: u64) {
        self.next = Some(now + Duration::from_secs(interval));
        self.suspended = None;
        self.interval = interval;
        self.rest_until = None;
        self.deferred = false;
    }

    fn pause(&mut self, now: Instant) {
        if let Some(left) = self.suspended.take() {
            self.next = Some(now + left);
        } else if let Some(until) = self.next.take() {
            self.suspended = Some(until.saturating_duration_since(now));
        }
    }

    fn due(&mut self, now: Instant, interval: u64, blocked: bool) -> bool {
        if self.rest_until.is_some() {
            return false;
        }
        if self.interval != interval {
            self.reset(now, interval);
        }
        if self.next.is_none_or(|next| next > now) {
            return false;
        }
        if blocked {
            self.deferred = true;
            return false;
        }
        self.next = None;
        self.deferred = false;
        true
    }

    fn rows(&self, ctx: &Context) -> Vec<Row> {
        let on = ctx.on("focus");
        let mut rows = vec![Row::toggle(1, t("Eye care reminders"), on)];
        if !on {
            rows.push(Row::text(t(
                "Take regular screen breaks without locking the computer.",
            )));
            return rows;
        }
        let (work, rest) = Self::settings(ctx);
        let now = Instant::now();
        if let Some(end) = self.rest_until {
            rows.push(Row::Progress {
                title: format!(
                    "{}   {}",
                    t("Eye break"),
                    remaining(end.saturating_duration_since(now).as_secs())
                ),
                fraction: (1. - end.saturating_duration_since(now).as_secs_f32() / rest as f32).clamp(0., 1.),
            });
            rows.push(Row::buttons([(2, t("End break"))]));
        } else {
            let left = self
                .suspended
                .or_else(|| self.next.map(|at| at.saturating_duration_since(now)))
                .unwrap_or_else(|| Duration::from_secs(work));
            let title = if self.deferred {
                "Reminder deferred"
            } else if self.suspended.is_some() {
                "Paused"
            } else {
                "Next break"
            };
            rows.push(Row::Progress {
                title: format!("{}    {}", t(title), remaining(left.as_secs())),
                fraction: (1. - left.as_secs_f32() / work as f32).clamp(0., 1.),
            });
            rows.push(Row::buttons([
                (2, t("Break now")),
                (
                    3,
                    t(if self.suspended.is_some() {
                        "Resume"
                    } else {
                        "Pause"
                    }),
                ),
                (4, t("In 5 min")),
            ]));
        }
        rows.push(Row::item(
            5,
            t("Work interval (minutes)"),
            (work / 60).to_string(),
        ));
        rows.push(Row::item(6, t("Break length (seconds)"), rest.to_string()));
        rows.push(Row::toggle(
            7,
            t("Show on every display"),
            ctx.on("system_focus_all"),
        ));
        rows
    }
}

#[derive(Default)]
pub(crate) struct System {
    writes: writes::Gate,
    jobs: Vec<Task>,
    devices: devices::Devices,
    storage: storage::Storage,
    pins: topmost::Pins,
    eyes: EyeCare,
    movie: Option<media::Movie>,
    latest: Option<PathBuf>,
    redirected: bool,
    translation: Option<Translation>,
    epoch: u64,
    active: bool,
}

impl System {
    pub(crate) fn computer_low(&self, ctx: &Context) -> bool {
        self.active && self.devices.computer_low(ctx)
    }

    /// Called only after the host has reserved space for a real text banner.
    /// A blocked reminder stays pending until the next available slot.
    pub(crate) fn battery_banner(&mut self) -> Option<String> {
        if self.active && !self.writes.closed() {
            self.devices.battery_banner()
        } else {
            None
        }
    }

    /// Called before the normal frame loop is allowed to exit. Do not block
    /// here: a shell progress dialog may still need the UI to pump messages.
    pub(crate) fn begin_exit(&mut self) {
        if self.writes.close() {
            self.stop_tasks();
        }
    }

    pub(crate) fn exit_pending(&self) -> bool {
        self.writes.pending()
    }

    /// Resume the island after a user-cancelled shutdown. A new generation
    /// invalidates any old save dialog, even if it outlives the cancellation.
    pub(crate) fn cancel_exit(&mut self) {
        self.writes.reopen();
    }

    /// Return text only to the live editor which explicitly requested it.
    /// There is no global clipboard or file transfer on this path.
    pub(crate) fn annotate_translation(&mut self, source: &str, text: String) -> bool {
        if !self.active
            || self
                .job(Kind::Screenshot)
                .is_none_or(|j| !j.running() || j.cancelled())
            || !self
                .translation
                .as_ref()
                .is_some_and(|t| t.accepts(source, &text))
        {
            return false;
        }
        self.translation
            .take()
            .is_some_and(|t| t.reply.send(TranslationReply::Apply(text)).is_ok())
    }

    /// A page switch cancels the return ticket without stealing focus from
    /// the newly selected application. A committed translation has already
    /// consumed its ticket, so this call is also safe after a successful edit.
    pub(crate) fn return_to_editor(&mut self) {
        if let Some(ticket) = self.translation.take() {
            let _ = ticket.reply.send(TranslationReply::Cancel);
        }
    }
    fn job(&self, kind: Kind) -> Option<&Task> {
        self.jobs.iter().find(|j| j.kind == kind)
    }
    fn close_kind(&self, kind: Kind) {
        for task in self.jobs.iter().filter(|job| job.kind == kind) {
            task.close();
        }
    }

    fn launch(&mut self, ctx: &Context, req: Request) -> Vec<Effect> {
        if self.writes.closed() {
            return Vec::new();
        }
        match Task::launch(req, ctx.host, self.writes.clone()) {
            Ok(task) => {
                self.jobs.push(task);
                vec![Effect::Refresh]
            }
            Err(error) => vec![Effect::Toast(t(error).into())],
        }
    }

    fn start_rest(&mut self, ctx: &Context, now: Instant) -> Vec<Effect> {
        let (work, seconds) = EyeCare::settings(ctx);
        if self.job(Kind::Break).is_some() {
            return vec![];
        }
        self.eyes.reset(now, work);
        self.eyes.rest_until = Some(now + Duration::from_secs(seconds));
        let effects = self.launch(ctx, Request::Break(seconds as u32, ctx.on("system_focus_all")));
        if self.job(Kind::Break).is_none() {
            self.eyes.reset(now, work);
        }
        effects
    }

    fn collect(&mut self, ctx: &Context) -> Vec<Effect> {
        let mut messages = Vec::new();
        let late = self.writes.take_late();
        if let Some(movie) = late.movie {
            // Do not automatically open a new review window after a canceled quit.
            self.movie = Some(movie);
        }
        if let Some(output) = late.output {
            messages.push(Notice::Saved(output));
        }
        let mut removed = false;
        self.jobs.retain_mut(|task| {
            let finished = !task.running();
            let mut done = finished;
            while let Ok(msg) = task.events.try_recv() {
                if matches!(msg, Notice::Done) {
                    done = true;
                } else if !task.cancelled() {
                    messages.push(msg);
                }
            }
            if done {
                task.reap();
                removed = true;
            }
            !done
        });
        let mut effects = Vec::new();
        for msg in messages {
            match msg {
                Notice::Message(label) => effects.push(Effect::Toast(t(label).into())),
                Notice::Saved(output) => {
                    self.redirected = output.redirected;
                    self.latest = Some(output.path);
                    if self.redirected {
                        effects.push(Effect::Toast(t(files::REDIRECTED).into()));
                    }
                    effects.push(Effect::Refresh);
                }
                Notice::Recorded(movie) => {
                    let interrupted = movie.interrupted;
                    self.redirected = movie.redirected;
                    self.latest = Some(movie.path.clone());
                    self.movie = Some(movie.clone());
                    if self.job(Kind::Review).is_none() && !ctx.quiet {
                        effects.extend(self.launch(ctx, Request::Review(movie)));
                    }
                    effects.push(Effect::Toast(
                        t(if self.redirected {
                            files::REDIRECTED
                        } else if interrupted {
                            record::INTERRUPTED
                        } else {
                            "Recording saved"
                        })
                        .into(),
                    ));
                }
                Notice::Pin(image) => {
                    if self.jobs.iter().filter(|j| j.kind == Kind::Pin).count() >= 6 {
                        effects.push(Effect::Toast(t("Close a pinned image first").into()));
                    } else {
                        effects.extend(self.launch(ctx, Request::Pin(image)));
                    }
                }
                Notice::Translate(source, reply) => {
                    if ctx.on("translate") && !ctx.quiet {
                        self.translation = Some(Translation {
                            source: source.clone(),
                            reply,
                        });
                        effects.push(Effect::Translate(source));
                    } else {
                        let _ = reply.send(TranslationReply::Resume);
                        effects.push(Effect::Toast(
                            t(if ctx.on("translate") {
                                "Translation is paused in Do Not Disturb"
                            } else {
                                "Enable translation, then select the text again."
                            })
                            .into(),
                        ));
                    }
                }
                Notice::Return => self.translation = None,
                Notice::BreakFinished(completed) => {
                    self.eyes.reset(Instant::now(), EyeCare::settings(ctx).0);
                    if completed && !ctx.quiet {
                        effects.push(Effect::Toast(t("Break completed").into()));
                    }
                }
                Notice::Done => {}
            }
        }
        if removed {
            if self.job(Kind::Screenshot).is_none() {
                self.translation = None;
            }
            if self.eyes.rest_until.is_some() && self.job(Kind::Break).is_none() {
                self.eyes.reset(Instant::now(), EyeCare::settings(ctx).0);
            }
            effects.push(Effect::Refresh);
        }
        effects
    }

    fn capture_rows(&self, ctx: &Context) -> Vec<Row> {
        let mut rows = vec![Row::heading(t("Screen capture"))];
        let capture = self.job(Kind::Screenshot).is_some();
        if let Some(job) = self.job(Kind::Record) {
            let ms = job.recording.elapsed_ms.load(Ordering::Acquire);
            if ms == 0 {
                rows.push(Row::text(t("Select an area and start recording in the toolbar.")));
                rows.push(Row::buttons([(STOP, t("Cancel"))]));
            } else {
                let paused = job.recording.pause.load(Ordering::Acquire);
                rows.push(Row::text(format!(
                    "{}  {}",
                    t(if paused { "Paused" } else { "Recording" }),
                    remaining(ms / 1000)
                )));
                rows.push(Row::buttons([
                    (PAUSE, t(if paused { "Resume" } else { "Pause" })),
                    (STOP, t("Stop and save")),
                ]));
            }
        } else if capture {
            if self.translation.is_none() {
                rows.push(Row::text(t("Edit the image in the screenshot window.")));
            }
            rows.push(Row::buttons([
                (RETURN_EDITOR, t("Return to screenshot")),
                (CLOSE_TOOLS, t("Close editor")),
            ]));
        } else {
            rows.push(Row::buttons([
                (SCREENSHOT, t("Screenshot")),
                (RECORD, t("Screen recording")),
            ]));
            rows.push(Row::text(t(
                "Select an area to annotate, pin, read text or join scrolling frames.",
            )));
            rows.push(Row::heading(t("Recording options")));
            rows.push(Row::toggle(
                SOUND,
                t("Record system audio"),
                ctx.on("system_record_sound"),
            ));
            rows.push(Row::toggle(
                MIC,
                t("Record microphone"),
                ctx.on("system_record_mic"),
            ));
            rows.push(Row::toggle(
                CURSOR,
                t("Show mouse pointer"),
                ctx.on("system_record_cursor"),
            ));
            rows.push(Row::toggle(
                SMOOTH,
                t("30 fps instead of 15 fps"),
                ctx.on("system_record_smooth"),
            ));
            rows.push(Row::text(t(
                "MP4 · up to 1920 × 1080 · GIF clips up to 15 seconds",
            )));
        }
        if let Some(movie) = self.movie.as_ref() {
            if movie.interrupted {
                rows.push(Row::text(t(record::INTERRUPTED)));
            }
            rows.push(Row::item(
                REVIEW,
                t("Preview, trim or export GIF"),
                format!(
                    "{} × {}    {:.2} s",
                    movie.w,
                    movie.h,
                    movie.duration as f64 / media::CLOCK as f64
                ),
            ));
        }
        if let Some(path) = &self.latest {
            if self.redirected {
                rows.push(Row::text(format!("{}\n{}", t(files::REDIRECTED), path.display())));
            }
            rows.push(Row::item(
                REVEAL,
                t("Last saved file"),
                path.file_name().unwrap_or_default().to_string_lossy().to_string(),
            ));
            rows.push(Row::buttons([
                (COPY, t("Copy file")),
                (SHELF, t("To shelf")),
                (REVEAL, t("Show file")),
            ]));
        }
        if self.job(Kind::Pin).is_some() {
            rows.push(Row::buttons([(UNPIN, t("Close pinned images"))]));
        }
        rows
    }

    fn capture_act(&mut self, ctx: &Context, action: Action) -> Vec<Effect> {
        let id = match action {
            Action::Drag(REVEAL) => {
                if let Some(path) = &self.latest {
                    crate::island::tools::drag_files(ctx.window, &[path.to_string_lossy().to_string()]);
                }
                return vec![];
            }
            Action::Click(id) => id,
            _ => return vec![],
        };
        if matches!(id, SCREENSHOT | RECORD | SCREEN_READY | MOVIE_READY)
            && self
                .jobs
                .iter()
                .any(|t| matches!(t.kind, Kind::Record | Kind::Screenshot))
        {
            return vec![Effect::Toast(t("Finish the current capture first").into())];
        }
        match id {
            SCREENSHOT => vec![Effect::AfterClose(SCREEN_READY)],
            RECORD => vec![Effect::AfterClose(MOVIE_READY)],
            SCREEN_READY => self.launch(ctx, Request::Screenshot),
            MOVIE_READY => self.launch(
                ctx,
                Request::Record(record::Options {
                    system: ctx.on("system_record_sound"),
                    mic: ctx.on("system_record_mic"),
                    cursor: ctx.on("system_record_cursor"),
                    smooth: ctx.on("system_record_smooth"),
                }),
            ),
            SOUND => pref(ctx, "system_record_sound"),
            MIC => pref(ctx, "system_record_mic"),
            CURSOR => pref(ctx, "system_record_cursor"),
            SMOOTH => pref(ctx, "system_record_smooth"),
            PAUSE | STOP => {
                if let Some(job) = self.job(Kind::Record) {
                    if id == PAUSE {
                        job.recording.pause.fetch_xor(true, Ordering::AcqRel);
                    } else if job.recording.elapsed_ms.load(Ordering::Acquire) == 0 {
                        job.close();
                    } else {
                        job.recording.stop.store(true, Ordering::Release);
                    }
                }
                vec![Effect::Refresh]
            }
            REVIEW => {
                if self.job(Kind::Review).is_some() {
                    return vec![Effect::Toast(t("The clip editor is already open").into())];
                }
                if let Some(movie) = self.movie.clone() {
                    return self.launch(ctx, Request::Review(movie));
                }
                vec![]
            }
            UNPIN => {
                self.close_kind(Kind::Pin);
                vec![Effect::Refresh]
            }
            CLOSE_TOOLS => {
                self.close_kind(Kind::Screenshot);
                self.translation = None;
                vec![Effect::Refresh]
            }
            RETURN_EDITOR => {
                if let Some(pending) = self.translation.take() {
                    let _ = pending.reply.send(TranslationReply::Resume);
                } else if let Some(task) = self.job(Kind::Screenshot) {
                    task.show();
                }
                vec![Effect::Close]
            }
            REVEAL | COPY | SHELF => {
                let Some(path) = &self.latest else { return vec![] };
                let value = path.to_string_lossy().to_string();
                match id {
                    COPY => vec![Effect::Toast(
                        t(if crate::island::tools::copy_files(ctx.window, &[value]) {
                            "File copied"
                        } else {
                            "Could not update the clipboard"
                        })
                        .into(),
                    )],
                    SHELF => vec![Effect::Shelf(vec![value])],
                    _ => {
                        shell::show_in_explorer(&value);
                        vec![Effect::Close]
                    }
                }
            }
            _ => vec![],
        }
    }

    fn focus_act(&mut self, ctx: &Context, action: Action) -> Vec<Effect> {
        if matches!(action, Action::Click(1)) {
            return pref(ctx, "focus");
        }
        if !ctx.on("focus") {
            return vec![];
        }
        let now = Instant::now();
        let (period, rest) = EyeCare::settings(ctx);
        match action {
            Action::Click(2) => {
                if self.job(Kind::Break).is_some() {
                    self.close_kind(Kind::Break);
                    self.eyes.reset(now, period);
                } else {
                    return self.start_rest(ctx, now);
                }
            }
            Action::Click(3) => self.eyes.pause(now),
            Action::Click(4) => {
                self.eyes.reset(now, period);
                self.eyes.next = Some(now + Duration::from_secs(300));
            }
            Action::Click(5) => {
                return vec![Effect::Edit(
                    5,
                    t("Work interval (minutes)").into(),
                    (period / 60).to_string(),
                    InputKind::Line,
                )]
            }
            Action::Click(6) => {
                return vec![Effect::Edit(
                    6,
                    t("Break length (seconds)").into(),
                    rest.to_string(),
                    InputKind::Line,
                )]
            }
            Action::Click(7) => return pref(ctx, "system_focus_all"),
            Action::Edited(id @ (5 | 6), value) => {
                let (name, range) = if id == 5 {
                    ("system_focus_minutes", 1..=180)
                } else {
                    ("system_focus_seconds", 5..=600)
                };
                if let Ok(n) = value.trim().parse::<u32>() {
                    if range.contains(&n) {
                        return vec![Effect::Set(name.into(), json!(n))];
                    }
                }
                return vec![Effect::Toast(format!(
                    "{} {}–{}",
                    t("Enter a value between"),
                    range.start(),
                    range.end()
                ))];
            }
            _ => return vec![],
        }
        vec![Effect::Refresh]
    }

    fn stop_tasks(&mut self) {
        for task in &self.jobs {
            task.close();
        }
        self.devices.stop();
        self.storage.stop();
        self.translation = None;
        self.active = false;
    }

    fn stop(&mut self) {
        // A normal feature disable also invalidates the old admission tokens.
        let temporary = self.writes.close();
        self.stop_tasks();
        self.writes.discard_results();
        self.pins.restore(!temporary);
        self.movie = None;
        self.latest = None;
        self.eyes = EyeCare::default();
        if temporary {
            self.writes.reopen();
        }
    }
}

impl Module for System {
    fn poll(&mut self, ctx: &Context<'_>) -> Vec<Effect> {
        if self.writes.closed() || !ctx.enabled {
            if self.active {
                self.stop();
            }
            self.jobs.retain(|t| t.running());
            return Vec::new();
        }
        self.active = true;
        if !ctx.on("translate") {
            self.return_to_editor();
        }
        let mut out = self.collect(ctx);
        let epoch = DEVICE_EPOCH.load(Ordering::Relaxed);
        let changed = epoch != self.epoch;
        self.epoch = epoch;
        out.extend(self.devices.poll(ctx, changed));
        out.extend(self.storage.poll(ctx, changed));
        self.pins.poll(ctx);
        if ctx.on("focus") {
            let now = Instant::now();
            let blocked = ctx.quiet
                || ctx.typing
                || self
                    .jobs
                    .iter()
                    .any(|j| matches!(j.kind, Kind::Screenshot | Kind::Record));
            if self.eyes.due(now, EyeCare::settings(ctx).0, blocked) {
                out.extend(self.start_rest(ctx, now));
            }
        } else if self.eyes.interval != 0 {
            self.close_kind(Kind::Break);
            self.eyes = EyeCare::default();
        }
        out
    }

    fn activities(&self, ctx: &Context<'_>) -> Vec<Activity> {
        if self.writes.closed() || !ctx.enabled {
            return Vec::new();
        }
        let mut list = Vec::new();
        if let Some(job) = self.job(Kind::Record) {
            let ms = job.recording.elapsed_ms.load(Ordering::Acquire);
            if ms > 0 {
                let label = if job.recording.pause.load(Ordering::Acquire) {
                    "Paused"
                } else {
                    "Recording"
                };
                list.push(Activity::new(
                    Page::Capture,
                    80,
                    format!("{} {}", t(label), remaining(ms / 1000)),
                    1,
                ));
            }
        }
        if let Some(end) = self.eyes.rest_until {
            if ctx.on("focus") {
                list.push(Activity::new(
                    Page::Focus,
                    40,
                    format!(
                        "{} {}",
                        t("Eye break"),
                        remaining(end.saturating_duration_since(Instant::now()).as_secs())
                    ),
                    1,
                ));
            }
        }
        list
    }

    fn rows(&self, ctx: &Context<'_>, page: Page) -> Vec<Row> {
        if self.writes.closed() || !ctx.enabled {
            return vec![];
        }
        match page {
            Page::Capture => self.capture_rows(ctx),
            Page::Storage => self.storage.rows(ctx),
            Page::Devices => self.devices.rows(ctx),
            Page::Topmost => self.pins.rows(ctx),
            Page::Focus => self.eyes.rows(ctx),
            _ => vec![],
        }
    }

    fn act(&mut self, ctx: &Context<'_>, page: Page, action: Action) -> Vec<Effect> {
        if self.writes.closed() || !ctx.enabled {
            return vec![];
        }
        match page {
            Page::Capture => self.capture_act(ctx, action),
            Page::Devices => self.devices.act(ctx, action, &self.writes),
            Page::Storage => self.storage.act(ctx, action, &self.writes),
            Page::Topmost => self.pins.act(ctx, action),
            Page::Focus => self.focus_act(ctx, action),
            _ => vec![],
        }
    }

    fn back(&mut self, ctx: &Context<'_>, page: Page) -> Option<Vec<Effect>> {
        if !ctx.enabled || self.writes.closed() {
            return None;
        }
        match page {
            Page::Storage => self.storage.back(ctx, &self.writes),
            Page::Devices => self.devices.back(),
            _ => None,
        }
    }

    fn leaving(&mut self, page: Page) {
        if page == Page::Devices {
            self.devices.leaving();
        }
    }

    fn shutdown(&mut self) {
        self.begin_exit();
        // The host keeps pumping messages until the final permit is released.
        // Repeated shutdown calls must not lose an in-flight operation.
        if !self.exit_pending() {
            self.stop();
            self.jobs.clear();
        }
    }
}

impl Drop for System {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_quit_preserves_latest_item_without_resuming_old_tasks() {
        let mut system = System::default();
        system.latest = Some("previous.png".into());
        system.begin_exit();
        system.cancel_exit();
        assert_eq!(
            system.latest.as_deref(),
            Some(std::path::Path::new("previous.png"))
        );
        system.shutdown();
        assert!(system.latest.is_none());
    }

    #[test]
    fn shutting_down_twice_never_loses_an_active_recording_or_reopens_an_old_dialog() {
        let mut system = System::default();
        let old_dialog = system.writes.clone();
        let recording = old_dialog.acquire(0).unwrap();
        system.begin_exit();
        system.begin_exit();
        system.shutdown();
        assert!(system.exit_pending());
        assert!(system.writes.acquire(0).is_none());
        system.cancel_exit();
        assert!(old_dialog.acquire(0).is_none());
        assert!(system.writes.acquire(0).is_some());
        system.begin_exit();
        assert!(system.exit_pending());
        drop(recording);
        system.shutdown();
        assert!(!system.exit_pending());
    }

    #[test]
    fn translated_text_accepts_only_the_live_source_and_finite_display_content() {
        let (reply, _) = std::sync::mpsc::channel();
        let ticket = Translation {
            source: "from OCR".into(),
            reply,
        };
        assert!(ticket.accepts("from OCR", "识别结果"));
        assert!(!ticket.accepts("different", "识别结果"));
        assert!(!ticket.accepts("from OCR", "contains\0nul"));
        assert!(!ticket.accepts("from OCR", &"x".repeat(16_385)));
    }

    #[test]
    fn closing_translation_returns_at_most_once_and_never_injects_text() {
        let mut state = System::default();
        let (reply, rx) = std::sync::mpsc::channel();
        state.translation = Some(Translation {
            source: "source".into(),
            reply,
        });
        state.return_to_editor();
        state.return_to_editor();
        assert!(matches!(rx.try_recv(), Ok(TranslationReply::Cancel)));
        assert!(rx.try_recv().is_err());
        assert!(!state.annotate_translation("source", "replacement".into()));
    }

    #[test]
    fn eye_break_uses_elapsed_time_and_defers_once() {
        let mut eye = EyeCare::default();
        let now = Instant::now();
        assert!(!eye.due(now, 60, false));
        eye.pause(now + Duration::from_secs(15));
        assert!(!eye.due(now + Duration::from_secs(400), 60, false));
        eye.pause(now + Duration::from_secs(400));
        assert!(!eye.due(now + Duration::from_secs(444), 60, false));
        assert!(!eye.due(now + Duration::from_secs(445), 60, true));
        assert!(eye.deferred);
        assert!(eye.due(now + Duration::from_secs(800), 60, false));
        assert!(!eye.due(now + Duration::from_secs(801), 60, false));
    }
}
