use std::collections::HashSet;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::clipboard::Listener;
use super::history::{Body, Clip};
use super::organizer::{now_ms, stamp, TITLE_BYTES};
use super::*;

const RECORD: u8 = 1;
const RICH: u8 = 2;
const PAUSE: u8 = 3;
const BACK: u8 = 4;
const SEARCH: u8 = 5;
const STARRED: u8 = 6;
const MULTI: u8 = 7;
const PREVIEW: u8 = 8;
const STAR: u8 = 9;
const NOTE: u8 = 10;
const COPY: u8 = 11;
const DELETE: u8 = 12;
const CLEAR: u8 = 13;
const LIMIT: u8 = 14;
const SELECT_ALL: u8 = 15;
const RESET_QUERY: u8 = 16;
const CLEAN: u8 = 17;
const ADD_SHELF: u8 = 18;
const TRANSLATE: u8 = 19;
const MORE: u8 = 20;
const PREVIOUS: u8 = 21;
const SETTINGS: u8 = 22;
const RESTART: u8 = 23;
const SHOW: u8 = 24;
const PAGE_PREV: u8 = 25;
const PAGE_NEXT: u8 = 26;
const DETACHED: u8 = 27;
const ONLY_TEXT: u8 = 28;
const ONLY_IMAGES: u8 = 29;
const ONLY_FILES: u8 = 30;
const HOVER: u8 = 31;
const HOVER_TIMER: usize = 0x55b2;
const HOVER_DELAY: Duration = Duration::from_millis(350);
const PAGE_CHARS: usize = 1200;
const LIST_LENGTH: usize = 20;

#[derive(Default)]
pub(super) struct Clips {
    listener: Option<Listener>,
    restore: Option<recover::Restore>,
    failed: bool,
    kind: Option<u8>,
    query: String,
    starred: bool,
    multi: bool,
    selected: HashSet<u32>,
    results: HashSet<u32>,
    search: Option<mpsc::Receiver<HashSet<u32>>>,
    list_page: usize,
    show: bool,
    settings: bool,
    preview_page: usize,
    deleting: HashSet<u32>,
    hover: Option<(u32, Instant)>,
    hover_shown: Option<u32>,
    timer_owner: isize,
}

unsafe extern "system" fn timer(h: HWND, _: u32, id: usize, _: u32) {
    let _ = KillTimer(h, id);
    wake(h.0 as isize);
}

impl Drop for Clips {
    fn drop(&mut self) {
        self.end_hover();
    }
}

impl Clips {
    pub(super) fn leave(&mut self) {
        self.end_hover();
        self.restore = None;
    }

    pub(super) fn end_hover(&mut self) {
        let owner = std::mem::take(&mut self.timer_owner);
        if owner != 0 {
            unsafe {
                let _ = KillTimer(HWND(owner as _), HOVER_TIMER);
            }
        }
        self.hover = None;
        self.hover_shown = None;
    }

    fn hover(&mut self, id: Option<u32>, ctx: &Context<'_>) {
        let id = id
            .filter(|id| {
                op(*id) == PREVIEW
                    && ctx.on("tools_clip_hover")
                    && !ctx.typing
                    && !self.multi
                    && self.selected.is_empty()
            })
            .map(target);
        if id == self.hover.map(|(current, _)| current) {
            return;
        }
        self.end_hover();
        if let Some(id) = id {
            self.hover = Some((id, Instant::now()));
            if ctx.host != 0 {
                let armed = unsafe {
                    SetTimer(
                        HWND(ctx.host as _),
                        HOVER_TIMER,
                        HOVER_DELAY.as_millis() as u32,
                        Some(timer),
                    )
                };
                if armed != 0 {
                    self.timer_owner = ctx.host;
                }
            }
        }
    }

    pub(super) fn back(&mut self, ctx: &Context<'_>) -> Option<Vec<Effect>> {
        if self.restore.take().is_some() {
            return Some(vec![Effect::PopScroll]);
        } else if self.hover_shown.is_some() {
            self.end_hover();
        } else if self.multi {
            self.multi = false;
            self.selected.clear();
        } else if !self.selected.is_empty() {
            self.selected.clear();
            return Some(vec![Effect::PopScroll]);
        } else if self.settings {
            self.settings = false;
        } else if !self.query.is_empty() || self.kind.is_some() || self.starred {
            self.query.clear();
            self.kind = None;
            self.starred = false;
            self.search = None;
            self.list_page = 0;
        } else if !ctx.on("clipboard") && self.show {
            self.show = false;
        } else {
            return None;
        }
        Some(vec![Effect::Refresh])
    }

    fn filter(&mut self, entries: &[Clip], host: isize) {
        self.search = None;
        self.results.clear();
        if self.query.is_empty() {
            return;
        }
        let q = self.query.to_lowercase();
        // Bodies and thumbnails are immutable and shared. A replaced query
        // drops the receiver before dispatching the next search.
        let entries = entries.to_vec();
        let (tx, rx) = mpsc::channel();
        let start = std::thread::Builder::new()
            .name("island-clip-find".into())
            .spawn(move || {
                let found = entries
                    .iter()
                    .filter(|c| visible(c, false, &q))
                    .map(|c| c.id)
                    .collect();
                if tx.send(found).is_ok() {
                    wake(host);
                }
            });
        if start.is_ok() {
            self.search = Some(rx);
        }
    }

    fn matches(&self, entry: &Clip) -> bool {
        let kind = match &entry.body {
            Body::Text(_) => ONLY_TEXT,
            Body::Image { .. } => ONLY_IMAGES,
            Body::Files(_) => ONLY_FILES,
        };
        self.kind.is_none_or(|k| k == kind)
            && (!self.starred || entry.star)
            && (self.query.is_empty() || self.results.contains(&entry.id))
    }
}

fn capacity(ctx: &Context<'_>) -> usize {
    ctx.settings
        .get("tools_clip_limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(75)
        .clamp(5, 500) as usize
}

fn visible(c: &Clip, favorites: bool, query: &str) -> bool {
    (!favorites || c.star)
        && (query.is_empty() || c.note.to_lowercase().contains(query) || c.body.contains(query))
}

fn title(c: &Clip) -> String {
    match &c.body {
        Body::Text(t) => short(t.trim(), 80),
        Body::Image { width, height, .. } => format!("{} · {width} × {height}", t("Image")),
        Body::Files(paths) => format!("{} · {}", t("Files"), shelf::filename(&paths[0])),
    }
}

fn combine(items: &[&Clip]) -> Option<(u16, Vec<u8>)> {
    if items.len() == 1 {
        return items[0].body.payload();
    }
    match &items.first()?.body {
        Body::Text(_) => {
            let mut out = String::new();
            for c in items {
                let Body::Text(text) = &c.body else { return None };
                if !out.is_empty() {
                    out.push_str("\r\n");
                }
                out.push_str(text);
                if out.len() > 4 * 1024 * 1024 {
                    return None;
                }
            }
            Some((CF_UNICODETEXT.0, transfer::unicode(&out)))
        }
        Body::Files(_) => {
            let mut paths = Vec::new();
            for c in items {
                let Body::Files(f) = &c.body else { return None };
                paths.extend(f.iter().cloned());
                if paths.len() > transfer::MAX_FILES {
                    return None;
                }
            }
            Some((CF_HDROP.0, transfer::file_bytes(&paths)?))
        }
        _ => None,
    }
}

impl Tools {
    pub(super) fn poll_clips(&mut self, ctx: &Context<'_>) -> Vec<Effect> {
        let record = ctx.on("clipboard");
        let rich = ctx.on("clipboard_rich");
        let mut effects = Vec::new();
        let clips = &mut self.clips;
        if record || clips.show {
            self.history.start(ctx.host);
        }
        if self.history.poll() {
            effects.push(Effect::Refresh);
        }
        if self.history.conflicted() {
            clips.listener = None;
            clips.leave();
            return effects;
        }
        if let Some(restore) = &mut clips.restore {
            if !restore.valid(ctx, capacity(ctx)) {
                clips.leave();
                effects.push(Effect::Refresh);
            } else {
                if restore.poll(&self.history) {
                    effects.push(Effect::Refresh);
                }
                if restore.reviewing() {
                    clips.listener = None;
                    return effects;
                }
            }
        }
        if self.history.staging() {
            clips.listener = None;
            return effects;
        }
        if let Some((id, start)) = clips.hover {
            if !ctx.on("tools_clip_hover") || ctx.typing || clips.multi || !clips.selected.is_empty() {
                clips.end_hover();
            } else if clips.hover_shown.is_none() && start.elapsed() >= HOVER_DELAY {
                if unsafe { GetKeyState(VK_LBUTTON.0 as i32) } < 0 {
                    clips.end_hover();
                } else {
                    clips.hover_shown = Some(id);
                    effects.push(Effect::Refresh);
                }
            }
        }
        if let Some(rx) = &clips.search {
            match rx.try_recv() {
                Ok(found) => {
                    clips.results = found;
                    clips.search = None;
                    effects.push(Effect::Refresh);
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    clips.search = None;
                    effects.extend(toast("Search failed. Try again."));
                }
            }
        }
        let active = record && !ctx.on("tools_clip_paused") && self.history.ready;
        if !active || clips.listener.as_ref().is_some_and(|l| l.rich != rich) {
            clips.listener = None;
            clips.failed = false;
        }
        if !active {
            return effects;
        }
        if clips.listener.is_none() && !clips.failed {
            clips.listener = Listener::start(ctx.host, rich);
            clips.failed = clips.listener.is_none();
            effects.push(Effect::Refresh);
        }
        let mut changed = false;
        if let Some(l) = &clips.listener {
            loop {
                match l.events.try_recv() {
                    Ok(body) => {
                        if self.history.data.insert(body, now_ms(), capacity(ctx)) {
                            changed = true;
                        } else {
                            effects
                                .extend(toast("History is full. Remove a favorite or increase the limit."));
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        clips.failed = true;
                        effects.push(Effect::Refresh);
                        break;
                    }
                }
            }
        }
        if clips.failed {
            clips.listener = None;
        }
        if changed {
            clips.end_hover();
            clips
                .selected
                .retain(|id| self.history.data.entries.iter().any(|c| c.id == *id));
            clips.filter(&self.history.data.entries, ctx.host);
            self.history.changed();
            effects.push(Effect::Refresh);
        }
        effects
    }

    pub(super) fn clip_rows(&self, ctx: &Context<'_>, out: &mut Vec<Row>) {
        let c = &self.clips;
        if let Some(restore) = &c.restore {
            if restore.valid(ctx, capacity(ctx)) {
                restore.rows(out);
            }
            return;
        }
        if self.history.staging() {
            out.push(Row::text(t("Saving protected history…")));
            return;
        }
        let enabled = ctx.on("clipboard");
        if !enabled || c.settings {
            out.push(Row::toggle(
                button(RECORD),
                t("Record clipboard history"),
                enabled,
            ));
            out.push(Row::toggle(
                button(DETACHED),
                t("Open clipboard in a separate window"),
                ctx.on("tools_clip_detached"),
            ));
            out.push(Row::toggle(
                button(HOVER),
                t("Preview saved items on hover"),
                ctx.on("tools_clip_hover"),
            ));
            out.push(Row::text(t("New copies are encrypted for this Windows account. Turning off recording keeps saved items until you clear them.")));
            if enabled {
                out.push(Row::toggle(
                    button(RICH),
                    t("Include images and files"),
                    ctx.on("clipboard_rich"),
                ));
            }
        }
        if !enabled && !c.show {
            out.push(actions(0, [(SHOW, "View saved items")]));
            return;
        }
        if !self.history.ready {
            if !self.history.failed {
                out.push(Row::text(t("Loading…")));
            }
            return;
        }
        let h = &self.history.data;
        if c.failed {
            out.push(Row::text(t("Clipboard listener unavailable.")));
            out.push(actions(0, [(RESTART, "Retry")]));
        }
        if let Some(clip) = h.entries.iter().find(|e| !c.multi && c.selected.contains(&e.id)) {
            out.push(actions(0, [(BACK, "Back to history")]));
            out.push(Row::item(
                key(clip.id, COPY),
                title(clip),
                format!("{} · {}", stamp(clip.at), t("Click to copy or drag out")),
            ));
            out.push(actions(
                clip.id,
                [
                    (COPY, "Copy"),
                    (STAR, if clip.star { "Unfavorite" } else { "Favorite" }),
                    (NOTE, "Remark"),
                    (DELETE, "Delete"),
                ],
            ));
            if !clip.note.is_empty() {
                out.push(Row::text(&clip.note));
            }
            match &clip.body {
                Body::Image {
                    preview,
                    width,
                    height,
                    ..
                } => {
                    out.push(Row::Image {
                        id: key(clip.id, COPY),
                        image: preview.clone(),
                        height: (*height as f32 * 360. / *width as f32).clamp(48., 196.),
                    });
                }
                Body::Text(text) => {
                    let mut chars = text.chars().skip(c.preview_page * PAGE_CHARS);
                    let part: String = chars.by_ref().take(PAGE_CHARS).collect();
                    out.push(Row::text(part));
                    let mut nav = Vec::new();
                    if c.preview_page > 0 {
                        nav.push((key(clip.id, PREVIOUS), t("Previous")));
                    }
                    if chars.next().is_some() {
                        nav.push((key(clip.id, MORE), t("Next")));
                    }
                    nav.push((key(clip.id, TRANSLATE), t("Translate")));
                    out.push(Row::buttons(nav));
                }
                Body::Files(files) => {
                    out.push(actions(clip.id, [(ADD_SHELF, "Send to shelf")]));
                    for path in files.iter().skip(c.preview_page * LIST_LENGTH).take(LIST_LENGTH) {
                        out.push(Row::text(short(path, 512)));
                    }
                    let mut nav = Vec::new();
                    if c.preview_page > 0 {
                        nav.push((key(clip.id, PREVIOUS), t("Previous")));
                    }
                    if files.len() > (c.preview_page + 1) * LIST_LENGTH {
                        nav.push((key(clip.id, MORE), t("Next")));
                    }
                    if !nav.is_empty() {
                        out.push(Row::buttons(nav));
                    }
                }
            }
            return;
        }
        out.push(actions(
            0,
            [
                (SEARCH, "Search"),
                (STARRED, if c.starred { "All items" } else { "Favorites" }),
                (MULTI, if c.multi { "Done" } else { "Select" }),
            ],
        ));
        out.push(Row::buttons(
            [
                (ONLY_TEXT, "Text"),
                (ONLY_IMAGES, "Images"),
                (ONLY_FILES, "Files"),
            ]
            .map(|(k, title)| {
                (
                    button(k),
                    format!("{}{}", if c.kind == Some(k) { "✓ " } else { "" }, t(title)),
                )
            }),
        ));
        if !c.query.is_empty() {
            out.push(Row::item(button(RESET_QUERY), &c.query, t("Clear search")));
        }
        if enabled {
            out.push(actions(
                0,
                [
                    (
                        PAUSE,
                        if ctx.on("tools_clip_paused") {
                            "Resume recording"
                        } else {
                            "Pause recording"
                        },
                    ),
                    (SETTINGS, if c.settings { "Hide options" } else { "Options" }),
                ],
            ));
        }
        if c.settings || !enabled {
            out.push(Row::text(format!(
                "{} / {} · {:.1} / 48 MiB",
                h.entries.len(),
                capacity(ctx),
                h.size() as f64 / 1_048_576.0
            )));
            out.push(actions(
                0,
                [
                    (LIMIT, "Capacity"),
                    (CLEAN, "Keep favorites"),
                    (CLEAR, "Clear history"),
                ],
            ));
            out.push(Row::item(
                button(recover::RESTORE),
                t("Restore Fly Island history"),
                t("One-time import from a local backup"),
            ));
        }
        if c.search.is_some() {
            out.push(Row::text(t("Searching…")));
            return;
        }
        if c.multi {
            out.push(Row::heading(format!("{} · {}", t("Selected"), c.selected.len())));
            out.push(actions(
                0,
                [(SELECT_ALL, "Select all"), (COPY, "Copy"), (DELETE, "Delete")],
            ));
        }
        let matches = h.entries.iter().filter(|v| c.matches(v)).collect::<Vec<_>>();
        let page = c.list_page.min(matches.len().saturating_sub(1) / LIST_LENGTH);
        if matches.len() > LIST_LENGTH {
            out.push(Row::heading(format!(
                "{} / {}",
                page + 1,
                matches.len().div_ceil(LIST_LENGTH)
            )));
            out.push(actions(0, [(PAGE_PREV, "Previous"), (PAGE_NEXT, "Next")]));
        }
        for entry in matches.iter().skip(page * LIST_LENGTH).take(LIST_LENGTH) {
            let selected = if c.selected.contains(&entry.id) {
                "✓ "
            } else {
                ""
            };
            let favorite = if entry.star { "★ " } else { "" };
            let mut detail = stamp(entry.at);
            if !entry.note.is_empty() {
                detail.push_str(&format!(" · {}", short(&entry.note, 60)));
            }
            if let Body::Files(paths) = &entry.body {
                detail.push_str(&format!(" · ×{}", paths.len()));
            }
            out.push(Row::item(
                key(entry.id, PREVIEW),
                format!("{selected}{favorite}{}", title(entry)),
                detail,
            ));
            // Expand below the same row. Its click target and the rows above
            // it do not move while the pointer is resting on it.
            if c.hover_shown == Some(entry.id) && !c.multi && !ctx.typing {
                match &entry.body {
                    Body::Image { preview, .. } => out.push(Row::Image {
                        id: key(entry.id, PREVIEW),
                        image: preview.clone(),
                        height: 156.,
                    }),
                    Body::Text(text) => {
                        let mut preview: String = text.chars().take(800).collect();
                        if preview.len() < text.len() {
                            preview.push('…');
                        }
                        out.push(Row::text(preview));
                    }
                    Body::Files(paths) => out.push(Row::text(short(&paths.join(" · "), 500))),
                }
            }
        }
        if matches.is_empty() {
            out.push(Row::text(t(if h.entries.is_empty() {
                "No saved copies yet."
            } else {
                "No matching items."
            })));
        }
    }

    pub(super) fn clip_action(&mut self, ctx: &Context<'_>, action: Action) -> Vec<Effect> {
        let c = &mut self.clips;
        if self.history.staging() {
            return vec![];
        }
        if let Some(restore) = &mut c.restore {
            if restore.valid(ctx, capacity(ctx)) {
                if let Some(response) = restore.act(ctx, action, &mut self.history) {
                    return response;
                }
            }
            c.leave();
            return vec![Effect::PopScroll];
        }
        if matches!(action, Action::Click(id) if id == button(recover::RESTORE)) {
            if !self.history.ready || self.history.failed || self.history.saving() {
                return toast("Wait for local history to finish saving, then retry.");
            }
            c.end_hover();
            c.listener = None;
            c.multi = false;
            c.selected.clear();
            c.query.clear();
            c.starred = false;
            c.kind = None;
            c.search = None;
            c.list_page = 0;
            c.restore = Some(recover::Restore::new(ctx, capacity(ctx)));
            return vec![Effect::PushScroll];
        }
        if let Action::Hover(id) = action {
            let shown = c.hover_shown;
            c.hover(id, ctx);
            return if shown == c.hover_shown {
                vec![]
            } else {
                vec![Effect::Refresh]
            };
        }
        c.end_hover();
        match action {
            Action::Click(id) if op(id) == RECORD && !ctx.on("clipboard") => {
                return confirm(id, "Record new text copies in encrypted local history?")
            }
            Action::Click(id) if op(id) == RICH && ctx.on("clipboard") && !ctx.on("clipboard_rich") => {
                return confirm(
                    id,
                    "Include future copied images and file paths in local history?",
                )
            }
            Action::Confirmed(id) if op(id) == RECORD && !ctx.on("clipboard") => {
                return pref("clipboard", true)
            }
            Action::Confirmed(id) if op(id) == RICH && ctx.on("clipboard") => {
                return pref("clipboard_rich", true)
            }
            Action::Click(id) if op(id) == RECORD => {
                c.listener = None;
                c.show = false;
                return pref("clipboard", false);
            }
            Action::Click(id) if op(id) == DETACHED => {
                return pref("tools_clip_detached", !ctx.on("tools_clip_detached"))
            }
            Action::Click(id) if op(id) == HOVER => {
                return pref("tools_clip_hover", !ctx.on("tools_clip_hover"))
            }
            Action::Click(id) if op(id) == RICH => {
                c.listener = None;
                return pref("clipboard_rich", false);
            }
            Action::Click(id) if op(id) == SHOW => {
                c.show = true;
                self.history.start(ctx.host);
                return vec![Effect::Refresh];
            }
            Action::ImportText(text) => return copy_text(ctx, &text),
            _ if !self.history.ready => return vec![],
            Action::Click(id) | Action::Drag(id)
                if op(id) == COPY || (op(id) == PREVIEW && matches!(action, Action::Drag(_))) =>
            {
                let chosen: Vec<_> = self
                    .history
                    .data
                    .entries
                    .iter()
                    .filter(|clip| {
                        if target(id) != 0 && !c.selected.contains(&target(id)) {
                            clip.id == target(id)
                        } else {
                            c.selected.contains(&clip.id)
                        }
                    })
                    .collect();
                let Some((format, bytes)) = combine(&chosen) else {
                    return toast("Select text, files, or a single image.");
                };
                if matches!(action, Action::Drag(_)) {
                    if transfer::drag(ctx.window, format, bytes, false).is_err() {
                        return toast("Drag failed. Try copying instead.");
                    }
                } else {
                    return copy(ctx, format, &bytes);
                }
            }
            Action::Click(id) => {
                let history = &mut self.history.data;
                let clip = history.entries.iter_mut().find(|clip| clip.id == target(id));
                match op(id) {
                    PAUSE => {
                        c.listener = None;
                        return pref("tools_clip_paused", !ctx.on("tools_clip_paused"));
                    }
                    RESTART => {
                        c.failed = false;
                    }
                    SETTINGS => c.settings = !c.settings,
                    BACK => {
                        c.selected.clear();
                        return vec![Effect::PopScroll];
                    }
                    PREVIEW if clip.is_some() => {
                        let selected = c.selected.contains(&target(id));
                        if !c.multi {
                            c.selected.clear();
                        }
                        if selected {
                            c.selected.remove(&target(id));
                        } else {
                            c.selected.insert(target(id));
                        }
                        c.preview_page = 0;
                        if !c.multi {
                            return vec![Effect::PushScroll];
                        }
                    }
                    SEARCH => return edit(id, "Search text, paths and remarks", &c.query, InputKind::Line),
                    RESET_QUERY => {
                        c.query.clear();
                        c.list_page = 0;
                        c.filter(&[], ctx.host);
                    }
                    STARRED => {
                        c.starred = !c.starred;
                        c.list_page = 0;
                    }
                    kind @ (ONLY_TEXT | ONLY_IMAGES | ONLY_FILES) => {
                        c.kind = (c.kind != Some(kind)).then_some(kind);
                        c.list_page = 0;
                    }
                    MULTI => {
                        c.multi = !c.multi;
                        c.selected.clear();
                    }
                    PAGE_PREV | PAGE_NEXT => {
                        let last = history
                            .entries
                            .iter()
                            .filter(|v| c.matches(v))
                            .count()
                            .saturating_sub(1)
                            / LIST_LENGTH;
                        let page = c.list_page.min(last);
                        c.list_page = if op(id) == PAGE_PREV {
                            page.saturating_sub(1)
                        } else {
                            (page + 1).min(last)
                        };
                    }
                    SELECT_ALL => {
                        let shown: Vec<_> = history
                            .entries
                            .iter()
                            .filter(|v| c.matches(v))
                            .map(|e| e.id)
                            .collect();
                        if shown.iter().all(|id| c.selected.contains(id)) {
                            for id in shown {
                                c.selected.remove(&id);
                            }
                        } else {
                            c.selected.extend(shown);
                        }
                    }
                    MORE if clip.is_some() => c.preview_page = (c.preview_page + 1).min(MAX_PAGES),
                    PREVIOUS => c.preview_page = c.preview_page.saturating_sub(1),
                    STAR => {
                        if let Some(clip) = clip {
                            clip.star = !clip.star;
                            self.history.changed();
                        }
                    }
                    NOTE => {
                        if let Some(clip) = clip {
                            return edit(id, "Remark", &clip.note, InputKind::Line);
                        }
                    }
                    ADD_SHELF => {
                        if let Some(Clip {
                            body: Body::Files(paths),
                            ..
                        }) = clip
                        {
                            return vec![Effect::Shelf(paths.as_ref().clone())];
                        }
                    }
                    TRANSLATE => {
                        if let Some(Clip {
                            body: Body::Text(text),
                            ..
                        }) = clip
                        {
                            return vec![Effect::Translate(text.as_ref().clone())];
                        }
                    }
                    LIMIT => {
                        return edit(
                            id,
                            "History capacity (5–500 items)",
                            &capacity(ctx).to_string(),
                            InputKind::Line,
                        )
                    }
                    DELETE | CLEAR | CLEAN => {
                        c.deleting = history
                            .entries
                            .iter()
                            .filter(|e| match op(id) {
                                DELETE => c.selected.contains(&e.id),
                                CLEAN => !e.star,
                                _ => true,
                            })
                            .map(|e| e.id)
                            .collect();
                        if c.deleting.is_empty() {
                            return toast("No items selected.");
                        }
                        return confirm(
                            id,
                            match op(id) {
                                CLEAR => "Clear all saved copies, including favorites?",
                                CLEAN => "Remove all copies except favorites?",
                                _ => "Remove the selected copies from history?",
                            },
                        );
                    }
                    _ => {}
                }
            }
            Action::Edited(id, text) => match op(id) {
                SEARCH => {
                    c.query = short(text.trim(), 128);
                    c.list_page = 0;
                    c.filter(&self.history.data.entries, ctx.host);
                }
                LIMIT => {
                    let Some(n) = text.trim().parse::<u32>().ok().filter(|n| (5..=500).contains(n)) else {
                        return toast("Enter a number from 5 to 500.");
                    };
                    if self.history.data.entries.iter().filter(|c| c.star).count() > n as usize {
                        return toast("The limit cannot be smaller than the number of favorites.");
                    }
                    if self.history.data.entries.len() > n as usize {
                        return confirm(
                            key(n, LIMIT),
                            "Remove the oldest nonfavorite copies to fit this limit?",
                        );
                    }
                    return vec![Effect::Set("tools_clip_limit".into(), json!(n))];
                }
                NOTE => {
                    if text.len() > TITLE_BYTES || text.contains('\0') {
                        return toast("Remark is too long.");
                    }
                    if let Some(clip) = self.history.data.entries.iter_mut().find(|v| v.id == target(id)) {
                        clip.note = text.trim().to_string();
                        self.history.changed();
                        c.filter(&self.history.data.entries, ctx.host);
                    }
                }
                _ => {}
            },
            Action::Confirmed(id) if op(id) == LIMIT && (5..=500).contains(&target(id)) => {
                self.history.data.trim(target(id) as usize);
                c.selected.clear();
                self.history.changed();
                return vec![Effect::Set("tools_clip_limit".into(), json!(target(id)))];
            }
            Action::Confirmed(id) if matches!(op(id), DELETE | CLEAR | CLEAN) => {
                self.history
                    .data
                    .entries
                    .retain(|clip| !c.deleting.contains(&clip.id));
                c.deleting.clear();
                c.selected.clear();
                let single = !c.multi && op(id) == DELETE;
                c.multi = false;
                self.history.changed();
                if single {
                    return vec![Effect::PopScroll];
                }
            }
            _ => {}
        }
        vec![Effect::Refresh]
    }
}

const MAX_PAGES: usize = super::history::MAX_TEXT / PAGE_CHARS;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filtering_and_multiselect_use_original_ids() {
        let make = |id, s: &str| Clip {
            id,
            at: 0,
            body: Body::text(s.into()).unwrap(),
            note: "样例".into(),
            star: id == 6,
        };
        let a = make(6, "one");
        let b = make(2, "two");
        assert!(visible(&a, true, "样例"));
        assert!(!visible(&b, true, ""));
        assert_eq!(combine(&[&a, &b]).unwrap().1, transfer::unicode("one\r\ntwo"));
        assert!(combine(&[]).is_none());
        assert_eq!(target(key(6, PREVIEW)), a.id);
    }
}
