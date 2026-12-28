//! Native translation. Import and selection only populate a local draft.
//! A submit action owns a private reply channel, dropped on edits, provider
//! switches, permission changes, cancellation and navigation away.
mod language;
mod provider;
mod selection;
mod text;
mod transport;

use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::api::{wake, Action, Activity, Context, Effect, InputKind, Module, Page, Row};
use super::tools::Store;
use crate::i18n::t;
use language::{name, LANGUAGES};
use provider::{Profiles, Provider, Result, Token, ALL};
pub(crate) use text::translation;
use transport::Output;

pub(crate) const READ_SELECTION: u32 = 1;
const EDIT: u32 = 2;
const SWAP: u32 = 3;
const SOURCE: u32 = 4;
const TARGET: u32 = 5;
const PROVIDERS: u32 = 6;
const OPTIONS: u32 = 7;
const MODEL: u32 = 8;
const BASE_URL: u32 = 9;
const KEY: u32 = 10;
const FORGET: u32 = 11;
const SUBMIT: u32 = 12;
const CANCEL: u32 = 13;
const BACK: u32 = 14;
const DETACHED: u32 = 15;
const COPY: u32 = 16;
const CLEAR: u32 = 17;
const RETRY: u32 = 18;
const ACCESS: u32 = 19;
const PREVIOUS: u32 = 20;
const NEXT: u32 = 21;
const REUSE: u32 = 22;
const ANNOTATE: u32 = 23;
const RECOVERY: u32 = 24;
const MANAGE_SAVED: u32 = 25;
const PROVIDER: u32 = 100;
const LANGUAGE: u32 = 200;
const REMOVE_SAVED: u32 = 300;
const OUTPUT_PAGE: usize = 1200;
const NO_SELECTION: &str = "No accessible selection. Select text in the source app or paste it here.";

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum View {
    #[default]
    Main,
    Source,
    Target,
    Services,
    Options,
}

enum Reply {
    Selection(String),
    Translation(Output),
    Secret(usize, Arc<Vec<u8>>),
}

struct Job {
    stop: Arc<AtomicBool>,
    rx: mpsc::Receiver<Result<Reply>>,
    started: Instant,
    source: Option<isize>,
    translation: bool,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[derive(Default)]
pub(crate) struct Translate {
    profiles: Store<Profiles>,
    view: View,
    enabled: bool,
    managing_saved: bool,
    input: String,
    capture: Option<String>,
    result: Option<(String, usize, usize)>,
    output_page: usize,
    job: Option<Job>,
    // Canceled requests may take a moment to unwind native network calls.
    // Bound the number still alive, independently of the visible UI state.
    workers: Arc<()>,
    error: Option<&'static str>,
    confirmation: Option<(u32, usize)>,
}

impl Translate {
    fn invalidate(&mut self) {
        self.job = None;
        self.result = None;
        self.output_page = 0;
        self.error = None;
        self.confirmation = None;
    }

    fn import(&mut self, text: String) {
        self.invalidate();
        self.capture = None;
        self.input = text;
        self.view = View::Main;
    }

    fn start(
        &mut self,
        host: isize,
        source: Option<isize>,
        translation: bool,
        work: impl FnOnce(&AtomicBool) -> Result<Reply> + Send + 'static,
    ) -> Result<()> {
        self.job = None;
        if Arc::strong_count(&self.workers) > 3 {
            return Err("Waiting for a previous request to finish.");
        }
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = stop.clone();
        let workers = self.workers.clone();
        std::thread::Builder::new()
            .name("island-translate".into())
            .spawn(move || {
                let _slot = workers;
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                let answer = work(&cancelled);
                if !cancelled.load(Ordering::Acquire) && tx.send(answer).is_ok() {
                    wake(host);
                }
            })
            .map_err(|_| "Cannot start translation. Try again.")?;
        self.job = Some(Job {
            stop,
            rx,
            started: Instant::now(),
            source,
            translation,
        });
        Ok(())
    }

    fn selection(&mut self, ctx: &Context<'_>) -> Result<()> {
        self.capture = None;
        let source = selection::Source::capture(ctx.foreground).ok_or(NO_SELECTION)?;
        self.start(ctx.host, Some(source.root), false, move |stop| {
            source.read(stop).map(Reply::Selection).ok_or(NO_SELECTION)
        })
    }

    fn submit(&mut self, ctx: &Context<'_>) -> Result<()> {
        let p = &self.profiles.data;
        let (provider, profile) = p.current();
        let profile = profile.clone();
        let (source, target) = (p.source, p.target);
        if self.input.trim().is_empty() {
            return Err("Enter text to translate.");
        }
        if self.input.len() > transport::INPUT_LIMIT {
            return Err(transport::TOO_LONG);
        }
        if source != 0 && source == target {
            return Err("Choose two different languages.");
        }
        if provider.chat() {
            provider.endpoint(&profile.custom)?;
            profile.model(provider)?;
            if profile.sealed.is_none() && provider != Provider::Custom {
                return Err(provider::INVALID_KEY);
            }
        }
        self.invalidate();
        let text = self.input.clone();
        self.start(ctx.host, None, true, move |stop| {
            transport::translate(provider, &profile, source, target, &text, stop).map(Reply::Translation)
        })
    }

    fn receive(&mut self, ctx: &Context<'_>) -> Result<bool> {
        let Some(job) = &self.job else { return Ok(false) };
        if job.source.is_some_and(|root| ctx.foreground != root) {
            self.job = None;
            return Err(NO_SELECTION);
        }
        let limit = if job.source.is_some() { 2 } else { 50 };
        if job.started.elapsed() > Duration::from_secs(limit) {
            self.job = None;
            return Err(if limit == 2 {
                NO_SELECTION
            } else {
                "Translation timed out. Try again."
            });
        }
        let result = match job.rx.try_recv() {
            Ok(reply) => reply,
            Err(mpsc::TryRecvError::Empty) => return Ok(false),
            Err(mpsc::TryRecvError::Disconnected) => Err("Cannot start translation. Try again."),
        };
        self.job = None;
        match result? {
            Reply::Selection(text) => self.import(text),
            Reply::Secret(index, sealed) if index == self.profiles.data.index => {
                self.profiles.data.items[index].sealed = Some(sealed);
                self.profiles.changed();
            }
            Reply::Translation(Output::Text { value, from, to }) => self.result = Some((value, from, to)),
            Reply::Translation(Output::GoogleWeb(link)) => {
                if ctx.page != Some(Page::Translate) || link.host_str() != Some("translate.google.com") {
                    return Ok(false);
                }
                let result = unsafe {
                    ShellExecuteW(
                        HWND::default(),
                        w!("open"),
                        &HSTRING::from(link.as_str()),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        SW_SHOWNORMAL,
                    )
                };
                if result.0 as isize <= 32 {
                    return Err("Could not open Google Translate.");
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn choose(&mut self, view: View) -> Vec<Effect> {
        if self.job.is_some() {
            self.capture = None;
        }
        self.job = None;
        self.view = view;
        vec![if view == View::Main {
            Effect::PopScroll
        } else {
            Effect::PushScroll
        }]
    }

    /// This route can only remove an existing protected value. No service
    /// selection, token decryption or translation is needed to revoke access.
    fn remove_saved(&mut self, action: Action) -> Vec<Effect> {
        let id = match action {
            Action::Click(id) | Action::Confirmed(id) => id,
            _ => return vec![],
        };
        let Some(index) = id.checked_sub(REMOVE_SAVED).map(|n| n as usize) else {
            return vec![];
        };
        let Some(profile) = self.profiles.data.items.get_mut(index) else {
            return vec![];
        };
        if !self.profiles.ready || profile.sealed.is_none() {
            return vec![];
        }
        if matches!(action, Action::Click(_)) {
            self.confirmation = Some((id, index));
            let message = format!(
                "{}\n\n{}",
                ALL[index].label(),
                t("Remove this service's saved API key?")
            );
            return vec![Effect::Confirm(id, message)];
        }
        if self.confirmation.take() != Some((id, index)) {
            return vec![];
        }
        profile.sealed = None;
        self.profiles.changed();
        vec![Effect::Refresh]
    }

    fn handle(&mut self, ctx: &Context<'_>, action: Action) -> Result<Vec<Effect>> {
        if !ctx.on("translate") && matches!(action, Action::ImportText(_) | Action::ImportCapture(_)) {
            self.import(String::new());
            return Ok(vec![Effect::Toast(
                t("Enable translation, then select the text again.").to_owned(),
            )]);
        }
        if !ctx.enabled {
            return Ok(vec![]);
        }
        if let Action::ImportText(text) = action {
            self.import(text);
            return Ok(vec![Effect::Refresh]);
        }
        if let Action::ImportCapture(text) = action {
            self.import(text);
            self.capture = Some(self.input.clone());
            return Ok(vec![Effect::Refresh]);
        }
        if matches!(action, Action::Click(ACCESS)) {
            return Ok(vec![Effect::Open(Page::Permissions)]);
        }
        let offline = !ctx.on("translate");
        if offline {
            if ctx.page != Some(Page::Translate) {
                return Ok(vec![]);
            }
            if matches!(action, Action::Click(MANAGE_SAVED)) {
                self.import(String::new());
                self.enabled = false;
                self.managing_saved = true;
                return Ok(vec![Effect::PushScroll]);
            }
            if !self.managing_saved {
                return Ok(vec![]);
            }
            if matches!(action, Action::Click(BACK)) {
                return Ok(self.back(ctx, Page::Translate).unwrap_or_default());
            }
        }
        if self.profiles.conflicted() {
            return Ok(match action {
                Action::Click(RECOVERY) => self.profiles.locate(),
                Action::Click(RETRY) => self.profiles.confirm_reload(RETRY),
                Action::Confirmed(RETRY) => {
                    self.profiles.retry(ctx.host);
                    vec![Effect::Refresh]
                }
                _ => vec![],
            });
        }
        if offline {
            if matches!(action, Action::Click(RETRY)) {
                self.profiles.retry(ctx.host);
                return Ok(vec![Effect::Refresh]);
            }
            return Ok(self.remove_saved(action));
        }
        self.error = None;
        let state = &self.profiles.data;
        let index = state.index;
        let (provider, profile) = state.current();
        match action {
            Action::Click(RETRY) => self.profiles.retry(ctx.host),
            Action::Click(READ_SELECTION) => self.selection(ctx)?,
            Action::Click(CANCEL) => {
                self.job = None;
                self.capture = None;
            }
            Action::Click(DETACHED) => {
                return Ok(vec![Effect::Set(
                    "translate_detached".into(),
                    serde_json::json!(!ctx.on("translate_detached")),
                )])
            }
            Action::Click(CLEAR) => self.import(String::new()),
            Action::Click(EDIT) => {
                self.job = None;
                self.capture = None;
                return Ok(vec![Effect::Edit(
                    EDIT,
                    t("Text to translate").into(),
                    self.input.clone(),
                    InputKind::Multiline,
                )]);
            }
            Action::Edited(EDIT, value) => self.import(value),
            _ if !self.profiles.ready => return Ok(vec![]),
            Action::Click(PROVIDERS) => return Ok(self.choose(View::Services)),
            Action::Click(SOURCE) => return Ok(self.choose(View::Source)),
            Action::Click(TARGET) => return Ok(self.choose(View::Target)),
            Action::Click(OPTIONS) => return Ok(self.choose(View::Options)),
            Action::Click(BACK) => return Ok(self.choose(View::Main)),
            Action::Click(id)
                if self.view == View::Services && (PROVIDER..PROVIDER + ALL.len() as u32).contains(&id) =>
            {
                self.invalidate();
                self.profiles.data.index = (id - PROVIDER) as usize;
                self.profiles.changed();
                return Ok(self.choose(View::Main));
            }
            Action::Click(id)
                if matches!(self.view, View::Source | View::Target)
                    && (LANGUAGE..LANGUAGE + LANGUAGES.len() as u32).contains(&id) =>
            {
                self.invalidate();
                let choice = (id - LANGUAGE) as usize;
                if self.view == View::Source {
                    self.profiles.data.source = choice;
                } else {
                    self.profiles.data.target = choice;
                }
                self.profiles.changed();
                return Ok(self.choose(View::Main));
            }
            Action::Click(SWAP) => {
                let (from, to) = self
                    .result
                    .as_ref()
                    .map_or((state.source, state.target), |(_, from, to)| (*from, *to));
                self.invalidate();
                self.profiles.data.source = to;
                self.profiles.data.target = from;
                self.profiles.changed();
            }
            Action::Click(MODEL) if provider.chat() => {
                return Ok(vec![Effect::Edit(
                    MODEL,
                    t("Model or endpoint ID").into(),
                    profile.model.clone(),
                    InputKind::Line,
                )])
            }
            Action::Edited(MODEL, model) if provider.chat() && self.view == View::Options => {
                if model.len() > 256 || model.chars().any(char::is_control) {
                    return Err(provider::INVALID_MODEL);
                }
                self.invalidate();
                self.profiles.data.items[index].model = model.trim().to_string();
                self.profiles.changed();
            }
            Action::Click(BASE_URL) if provider == Provider::Custom => {
                let mut effects = vec![Effect::Edit(
                    BASE_URL,
                    t("Custom API base URL").into(),
                    profile.custom.clone(),
                    InputKind::Line,
                )];
                if profile.sealed.is_some() {
                    effects.insert(
                        0,
                        Effect::Toast(t("Changing the endpoint removes its saved key.").into()),
                    );
                }
                return Ok(effects);
            }
            Action::Edited(BASE_URL, value) if provider == Provider::Custom && self.view == View::Options => {
                self.invalidate();
                self.profiles.data.items[index].set_url(&value)?;
                self.profiles.changed();
            }
            Action::Click(KEY) if provider != Provider::MyMemory && self.view == View::Options => {
                let endpoint = provider.endpoint(&profile.custom)?;
                if endpoint.scheme() != "https" {
                    return Err(provider::INVALID_URL);
                }
                self.confirmation = Some((KEY, index));
                let label = format!("{} · {}", provider.label(), t("API key"));
                return Ok(vec![Effect::Edit(KEY, label, String::new(), InputKind::Secret)]);
            }
            Action::Edited(KEY, value) if self.view == View::Options => {
                let token = Token(value.into_bytes());
                if self.confirmation.take() != Some((KEY, index)) {
                    return Ok(vec![]);
                }
                token.validate()?;
                self.invalidate();
                self.start(ctx.host, None, false, move |_| {
                    token.seal().map(|v| Reply::Secret(index, v))
                })?;
            }
            Action::Click(FORGET) => {
                self.confirmation = Some((FORGET, index));
                return Ok(vec![Effect::Confirm(
                    FORGET,
                    t("Remove this service's saved API key?").into(),
                )]);
            }
            Action::Confirmed(FORGET) if self.confirmation.take() == Some((FORGET, index)) => {
                self.invalidate();
                self.profiles.data.items[index].sealed = None;
                self.profiles.changed();
            }
            Action::Click(SUBMIT) if provider == Provider::Google && profile.sealed.is_none() => {
                self.confirmation = Some((SUBMIT, index));
                return Ok(vec![Effect::Confirm(
                    SUBMIT,
                    t("Open Google Translate with this text? It may appear in browser history.").into(),
                )]);
            }
            Action::Click(SUBMIT) => self.submit(ctx)?,
            Action::Confirmed(SUBMIT) if self.confirmation.take() == Some((SUBMIT, index)) => {
                self.submit(ctx)?
            }
            Action::Click(PREVIOUS) => self.output_page = self.output_page.saturating_sub(1),
            Action::Click(NEXT) => self.output_page = (self.output_page + 1).min(256 * 1024 / OUTPUT_PAGE),
            Action::Click(COPY) => {
                if let Some((text, _, _)) = &self.result {
                    let ok = crate::shell::copy_text_owned(HWND(ctx.window as _), text);
                    return Ok(vec![Effect::Toast(
                        t(if ok {
                            "Copied"
                        } else {
                            "Clipboard busy. Try again."
                        })
                        .into(),
                    )]);
                }
            }
            Action::Click(ANNOTATE) if self.job.is_none() => {
                if let (Some(source), Some((translated, _, _))) = (self.capture.take(), self.result.as_ref())
                {
                    if source == self.input && !translated.trim().is_empty() {
                        return Ok(vec![Effect::AnnotateTranslation {
                            source,
                            text: translated.clone(),
                        }]);
                    }
                }
            }
            Action::Click(REUSE) => {
                if let Some((text, from, to)) = self.result.take() {
                    self.import(text);
                    self.profiles.data.source = to;
                    self.profiles.data.target = from;
                    self.profiles.changed();
                }
            }
            _ => {}
        }
        Ok(vec![Effect::Refresh])
    }

    fn main_rows(&self, rows: &mut Vec<Row>) {
        let p = &self.profiles.data;
        let (provider, profile) = p.current();
        let web = provider == Provider::Google && profile.sealed.is_none();
        rows.push(Row::buttons([
            (SOURCE, name(p.source)),
            (SWAP, "⇄"),
            (TARGET, name(p.target)),
        ]));
        rows.push(Row::item(
            EDIT,
            t("Text to translate"),
            if self.input.is_empty() {
                t("Type or paste text").to_string()
            } else {
                self.input
                    .chars()
                    .take(120)
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect()
            },
        ));
        rows.push(Row::buttons([
            (READ_SELECTION, t("Get selection")),
            (CLEAR, t("Clear")),
        ]));
        rows.push(Row::buttons([
            (PROVIDERS, provider.label()),
            (OPTIONS, t("Service settings")),
        ]));
        let destination = if web {
            "translate.google.com".to_string()
        } else {
            provider
                .endpoint(&profile.custom)
                .ok()
                .and_then(|url| url.host_str().map(str::to_owned))
                .unwrap_or_default()
        };
        if !destination.is_empty() {
            rows.push(Row::text(format!("{}  {destination}", t("Sent only on submit"))));
        }
        if self.job.is_some() {
            rows.push(Row::buttons([(CANCEL, t("Cancel"))]));
        } else {
            rows.push(Row::buttons([(
                SUBMIT,
                t(if web { "Open Google Translate" } else { "Translate" }),
            )]));
        }
        if let Some((text, from, to)) = &self.result {
            rows.push(Row::heading(format!("{} → {}", name(*from), name(*to))));
            let mut actions = vec![(COPY, t("Copy translation")), (REUSE, t("Use as input"))];
            if self.capture.as_ref() == Some(&self.input) && self.job.is_none() {
                actions.push((ANNOTATE, t("Apply to screenshot")));
            }
            rows.push(Row::buttons(actions));
            let mut chars = text.chars().skip(self.output_page * OUTPUT_PAGE);
            rows.push(Row::text(chars.by_ref().take(OUTPUT_PAGE).collect::<String>()));
            let mut nav = Vec::new();
            if self.output_page > 0 {
                nav.push((PREVIOUS, t("Previous")));
            }
            if chars.next().is_some() {
                nav.push((NEXT, t("Next")));
            }
            if !nav.is_empty() {
                rows.push(Row::buttons(nav));
            }
        }
    }

    fn options(&self, rows: &mut Vec<Row>) {
        let (provider, profile) = self.profiles.data.current();
        rows.push(Row::heading(provider.label()));
        if provider == Provider::MyMemory {
            rows.push(Row::text(t(
                "MyMemory sends short segments in an HTTPS query. Avoid confidential text.",
            )));
            return;
        }
        if provider == Provider::Custom {
            rows.push(Row::item(
                BASE_URL,
                t("Custom API base URL"),
                if profile.custom.is_empty() {
                    "https://api.example.org/v1"
                } else {
                    &profile.custom
                },
            ));
            rows.push(Row::text(t(
                "OpenAI-compatible HTTPS endpoint. Local HTTP requires a loopback address and no key.",
            )));
        }
        if provider == Provider::Google {
            rows.push(Row::text(t("Without a Google Cloud key, open Google Translate in your browser. Add a key for results in the island.")));
        }
        if provider.chat() {
            rows.push(Row::item(
                MODEL,
                t("Model or endpoint ID"),
                profile.model(provider).unwrap_or_else(|_| t("Not configured")),
            ));
        }
        let endpoint = provider.endpoint(&profile.custom);
        if let Ok(url) = endpoint {
            rows.push(Row::text(url.as_str()));
            if url.scheme() == "https" {
                rows.push(Row::item(
                    KEY,
                    t("API key"),
                    t(if profile.sealed.is_some() {
                        "Saved for this Windows account. Click to replace."
                    } else {
                        "Not configured"
                    }),
                ));
                if profile.sealed.is_some() {
                    rows.push(Row::buttons([(FORGET, t("Remove API key"))]));
                }
            }
        }
        if self.job.is_some() {
            rows.push(Row::text(t("Saving…")));
        }
    }
}

impl Module for Translate {
    fn poll(&mut self, ctx: &Context<'_>) -> Vec<Effect> {
        if !ctx.on("translate") {
            if self.enabled {
                self.import(String::new());
                self.enabled = false;
            }
            if self.managing_saved && ctx.enabled && ctx.page == Some(Page::Translate) {
                self.profiles.start(ctx.host);
                if self.profiles.poll() {
                    return vec![Effect::Refresh];
                }
            }
            return vec![];
        }
        if self.managing_saved {
            self.managing_saved = false;
            self.confirmation = None;
        }
        self.enabled = true;
        if ctx.page == Some(Page::Translate) {
            self.profiles.start(ctx.host);
        }
        let mut changed = self.profiles.poll();
        if self.profiles.conflicted() {
            self.job = None;
            self.confirmation = None;
            self.capture = None;
            return if changed { vec![Effect::Refresh] } else { vec![] };
        }
        match self.receive(ctx) {
            Ok(update) => changed |= update,
            Err(e) => {
                self.error = Some(e);
                changed = true;
            }
        }
        if changed {
            vec![Effect::Refresh]
        } else {
            vec![]
        }
    }

    fn activities(&self, ctx: &Context<'_>) -> Vec<Activity> {
        if ctx.on("translate") && self.job.as_ref().is_some_and(|j| j.translation) {
            vec![Activity::new(Page::Translate, 50, t("Translating…"), 1)]
        } else {
            vec![]
        }
    }

    fn rows(&self, ctx: &Context<'_>, _: Page) -> Vec<Row> {
        let offline = !ctx.on("translate");
        if offline && !self.managing_saved {
            return vec![
                Row::text(t(
                    "Enable online translation to use a service. Text is sent only when you submit.",
                )),
                Row::buttons([(ACCESS, t("Features and access"))]),
                Row::buttons([(MANAGE_SAVED, t("Manage saved translation keys offline"))]),
            ];
        }
        let mut rows = Vec::new();
        if offline {
            rows.push(Row::buttons([(BACK, t("Back"))]));
        }
        if let Some(rows) = self.profiles.conflict_rows(RETRY, RECOVERY) {
            return rows;
        }
        if self.profiles.failed {
            rows.push(Row::text(t(provider::SAVE_FAILED)));
            rows.push(Row::buttons([(RETRY, t("Retry"))]));
        }
        if !self.profiles.ready {
            if !self.profiles.failed {
                rows.push(Row::text(t("Loading…")));
            }
            return rows;
        }
        if offline {
            rows.push(Row::text(t(
                "Translation is off. Removing a key affects only this computer.",
            )));
            if self.profiles.saving() {
                rows.push(Row::text(t("Saving…")));
            }
            let mut found = false;
            for (i, profile) in self.profiles.data.items.iter().enumerate() {
                if profile.sealed.is_some() {
                    rows.push(Row::item(
                        REMOVE_SAVED + i as u32,
                        ALL[i].label(),
                        t("Remove API key"),
                    ));
                    found = true;
                }
            }
            if !found && !self.profiles.saving() && !self.profiles.failed {
                rows.push(Row::text(t("No translation keys saved.")));
            }
            return rows;
        }
        if let Some(error) = self.error {
            rows.push(Row::text(t(error)));
        }
        if self.view != View::Main {
            rows.push(Row::buttons([(BACK, t("Back to translation"))]));
        }
        let p = &self.profiles.data;
        match self.view {
            View::Main => self.main_rows(&mut rows),
            View::Options => {
                rows.push(Row::toggle(
                    DETACHED,
                    t("Open translation in a separate window"),
                    ctx.on("translate_detached"),
                ));
                self.options(&mut rows);
            }
            View::Services => {
                for (index, provider) in ALL.iter().enumerate() {
                    let profile = &p.items[index];
                    let description = match provider {
                        Provider::MyMemory => t("No API key needed"),
                        Provider::Google if profile.sealed.is_none() => t("Opens in the browser"),
                        Provider::Google => "Google Cloud Translation",
                        _ => profile
                            .model(*provider)
                            .unwrap_or_else(|_| t("Configure model and API key")),
                    };
                    let mark = if index == p.index { "✓ " } else { "" };
                    rows.push(Row::item(
                        PROVIDER + index as u32,
                        format!("{mark}{}", provider.label()),
                        description,
                    ));
                }
            }
            View::Source | View::Target => {
                let from = self.view == View::Source;
                let selected = if from { p.source } else { p.target };
                rows.push(Row::heading(t(if from {
                    "Source language"
                } else {
                    "Target language"
                })));
                if !from {
                    rows.push(Row::text(t("Automatic target translates Chinese into English and other languages into Simplified Chinese.")));
                }
                for start in (0..LANGUAGES.len()).step_by(2) {
                    rows.push(Row::buttons((start..(start + 2).min(LANGUAGES.len())).map(|i| {
                        let check = if i == selected { "✓ " } else { "" };
                        (LANGUAGE + i as u32, format!("{check}{}", name(i)))
                    })));
                }
            }
        }
        rows
    }

    fn act(&mut self, ctx: &Context<'_>, _: Page, action: Action) -> Vec<Effect> {
        self.handle(ctx, action).unwrap_or_else(|e| {
            self.error = Some(e);
            vec![Effect::Refresh]
        })
    }

    fn back(&mut self, _: &Context<'_>, _: Page) -> Option<Vec<Effect>> {
        self.confirmation = None;
        if self.managing_saved {
            self.managing_saved = false;
            return Some(vec![Effect::PopScroll]);
        }
        if self.job.is_some() {
            self.job = None;
            self.capture = None;
            return Some(vec![Effect::Refresh]);
        }
        (self.view != View::Main).then(|| self.choose(View::Main))
    }

    fn leaving(&mut self, page: Page) {
        if page == Page::Translate {
            self.managing_saved = false;
            self.job = None;
            self.capture = None;
            self.confirmation = None;
        }
    }

    fn shutdown(&mut self) {
        self.invalidate();
        self.input.clear();
        self.profiles.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> (Job, mpsc::Sender<Result<Reply>>, Arc<AtomicBool>) {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        (
            Job {
                stop: stop.clone(),
                rx,
                started: Instant::now(),
                source: None,
                translation: true,
            },
            tx,
            stop,
        )
    }

    #[test]
    fn importing_and_swapping_never_submit_and_cancel_old_results() {
        let settings = serde_json::json!({"translate":true});
        let ctx = Context {
            host: 0,
            window: 0,
            page: Some(Page::Translate),
            settings: &settings,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        };
        let mut t = Translate::default();
        t.profiles.ready = true;
        let (pending, tx, stop) = request();
        t.job = Some(pending);
        t.act(&ctx, Page::Translate, Action::ImportText("synthetic".into()));
        assert!(stop.load(Ordering::Acquire));
        assert!(tx.send(Ok(Reply::Selection("late".into()))).is_err());
        assert_eq!(t.input, "synthetic");
        assert!(t.job.is_none());
        let (pending, tx, stop) = request();
        t.job = Some(pending);
        t.act(&ctx, Page::Translate, Action::Click(SWAP));
        assert!(stop.load(Ordering::Acquire));
        assert!(tx.send(Ok(Reply::Selection("late".into()))).is_err());
        assert!(t.job.is_none() && t.result.is_none());
    }

    #[test]
    fn disabled_translation_does_not_read_the_selection_or_unlock_any_token() {
        let settings = serde_json::json!({});
        let ctx = Context {
            host: 0,
            window: 0,
            page: Some(Page::Translate),
            settings: &settings,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        };
        let mut t = Translate::default();
        t.act(&ctx, Page::Translate, Action::Click(READ_SELECTION));
        t.act(&ctx, Page::Translate, Action::Click(SUBMIT));
        assert!(t.job.is_none() && !t.profiles.ready);
        for action in [
            Action::ImportText("sensitive".into()),
            Action::ImportCapture("sensitive".into()),
        ] {
            assert!(matches!(
                t.act(&ctx, Page::Translate, action).as_slice(),
                [Effect::Toast(_)]
            ));
            assert!(t.input.is_empty() && t.capture.is_none() && t.result.is_none());
        }
        let (pending, _, stopped) = request();
        t.enabled = true;
        t.job = Some(pending);
        t.poll(&ctx);
        assert!(stopped.load(Ordering::Acquire) && t.job.is_none());
    }

    #[test]
    fn offline_removal_needs_the_matching_service_and_never_starts_a_translation() {
        let settings = serde_json::json!({});
        let ctx = Context {
            host: 0,
            window: 0,
            page: Some(Page::Translate),
            settings: &settings,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        };
        let mut tr = Translate::default();
        assert!(tr.poll(&ctx).is_empty() && !tr.profiles.ready);
        // In-memory placeholders, no installed provider or storage worker.
        tr.profiles.ready = true;
        tr.profiles.data.items[1].sealed = Some(Arc::new(vec![1]));
        tr.profiles.data.items[2].sealed = Some(Arc::new(vec![2]));
        let id = REMOVE_SAVED + 1;
        assert!(tr.handle(&ctx, Action::Confirmed(id)).unwrap().is_empty());
        tr.handle(&ctx, Action::Click(MANAGE_SAVED)).unwrap();
        for button in [SUBMIT, READ_SELECTION, KEY, PROVIDERS] {
            assert!(tr.handle(&ctx, Action::Click(button)).unwrap().is_empty());
        }
        assert!(matches!(tr.handle(&ctx, Action::Click(id)).unwrap().as_slice(),
            [Effect::Confirm(token, _)] if *token == id));
        tr.handle(&ctx, Action::Confirmed(id + 1)).unwrap();
        assert!(tr.profiles.data.items[2].sealed.is_some());
        tr.handle(&ctx, Action::Click(id)).unwrap();
        tr.leaving(Page::Translate);
        tr.handle(&ctx, Action::Confirmed(id)).unwrap();
        assert!(tr.profiles.data.items[1].sealed.is_some());
        tr.handle(&ctx, Action::Click(MANAGE_SAVED)).unwrap();
        tr.handle(&ctx, Action::Click(id)).unwrap();
        tr.handle(&ctx, Action::Confirmed(id)).unwrap();
        assert!(tr.profiles.data.items[1].sealed.is_none());
        assert!(tr.profiles.data.items[2].sealed.is_some());
        assert!(tr.profiles.saving() && tr.job.is_none() && !tr.enabled);
        assert!(matches!(
            tr.back(&ctx, Page::Translate).as_deref(),
            Some([Effect::PopScroll])
        ));
    }

    #[test]
    fn capture_result_requires_an_explicit_single_use_action() {
        let settings = serde_json::json!({"translate":true});
        let ctx = Context {
            host: 0,
            window: 0,
            page: Some(Page::Translate),
            settings: &settings,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        };
        let mut tr = Translate::default();
        tr.profiles.ready = true;
        let original = "synthetic".to_owned();
        let result = Some(("示例".to_owned(), 3, 1));
        let attached = |out: &[Effect]| {
            out.iter().any(|e| {
                matches!(e,
            Effect::AnnotateTranslation { source, text } if source == "synthetic" && text == "示例")
            })
        };
        let submitted = tr.act(&ctx, Page::Translate, Action::ImportCapture(original.clone()));
        assert!(!attached(&submitted) && tr.job.is_none());
        tr.result = result.clone();
        assert!(attached(&tr.act(&ctx, Page::Translate, Action::Click(ANNOTATE))));
        assert!(!attached(&tr.act(&ctx, Page::Translate, Action::Click(ANNOTATE))));
        for change in [
            Action::ImportText(original.clone()),
            Action::Edited(EDIT, original.clone()),
            Action::Click(CANCEL),
        ] {
            tr.act(&ctx, Page::Translate, Action::ImportCapture(original.clone()));
            tr.act(&ctx, Page::Translate, change);
            tr.result = result.clone();
            assert!(!attached(&tr.act(&ctx, Page::Translate, Action::Click(ANNOTATE))));
        }
    }
}
