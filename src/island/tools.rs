//! Native island utilities. All state transitions run on App's thread.
//! File IO, clipboard ownership changes and Markdown checks have independent
//! lifetimes so that closing a page cannot lose a timer or block the bar.
mod agenda;
mod clip_view;
mod clipboard;
mod history;
mod markdown;
mod organizer;
mod recover;
mod shelf;
mod store;
mod text;
mod transfer;

use super::api::{wake, Action, Activity, Context, Effect, InputKind, Module, Page, Row};
use crate::i18n::t;
use organizer::Book;
pub(crate) use organizer::Day;
use serde_json::json;
use std::collections::VecDeque;
pub(super) use store::{Record, Store};

pub(crate) use text::translation;
pub(crate) use transfer::{drop_zone, take_drop, DropEvent};

/// Data-only handoff from the validated, explicitly selected backup entries.
/// No server settings, file contents, credentials or executable actions.
#[derive(Clone, Default, Debug)]
pub(crate) struct Transfer {
    pub tasks: Vec<(Option<Day>, String, bool)>,
    pub notes: Vec<(Day, String)>,
    pub shelf: Vec<String>,
}
pub(super) use history::protect;

pub(crate) fn copy_files(window: isize, paths: &[String]) -> bool {
    transfer::file_bytes(paths)
        .is_some_and(|b| clipboard::write(window, windows::Win32::System::Ole::CF_HDROP.0, &b))
}

pub(crate) fn drag_files(window: isize, paths: &[String]) -> bool {
    use windows::Win32::System::Ole::{CF_HDROP, DROPEFFECT_NONE};
    transfer::file_bytes(paths).is_some_and(|b| {
        transfer::drag(window, CF_HDROP.0, b, false).is_ok_and(|effect| effect != DROPEFFECT_NONE)
    })
}

#[derive(Default)]
pub(crate) struct Tools {
    book: Store<Book>,
    history: Store<history::History>,
    clips: clip_view::Clips,
    shelf: shelf::Shelf,
    agenda: agenda::Agenda,
    pending: VecDeque<Vec<String>>,
    enabled: bool,
    disabled: [bool; 3],
}

const RETRY: u8 = 250;
const ENABLE: u8 = 251;
const RECOVERY: u8 = 252;

fn tool(page: Page) -> Option<(&'static str, &'static str)> {
    match page {
        Page::Shelf => Some(("tools_shelf_off", "Enable file shelf")),
        Page::Tasks => Some(("tools_tasks_off", "Enable tasks and timers")),
        Page::Notes => Some(("tools_notes_off", "Enable daily notes")),
        Page::Links => Some(("tools_links_off", "Enable quick links")),
        _ => None,
    }
}

fn key(id: u32, operation: u8) -> u32 {
    (id << 8) | u32::from(operation)
}
fn op(key: u32) -> u8 {
    key as u8
}
fn target(key: u32) -> u32 {
    key >> 8
}
fn button(op: u8) -> u32 {
    u32::from(op)
}

fn actions<const N: usize>(id: u32, entries: [(u8, &str); N]) -> Row {
    Row::buttons(entries.map(|(operation, title)| (key(id, operation), t(title))))
}

fn toast(label: &str) -> Vec<Effect> {
    vec![Effect::Toast(t(label).into())]
}
fn edit(id: u32, label: &str, initial: &str, kind: InputKind) -> Vec<Effect> {
    vec![Effect::Edit(id, t(label).into(), initial.into(), kind)]
}
fn confirm(id: u32, label: &str) -> Vec<Effect> {
    vec![Effect::Confirm(id, t(label).into())]
}
fn pref(key: &str, on: bool) -> Vec<Effect> {
    vec![Effect::Set(key.into(), json!(on))]
}
fn short(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let mut s: String = chars
        .by_ref()
        .take(limit)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if chars.next().is_some() {
        s.push('…');
    }
    s
}

fn copy(ctx: &Context<'_>, format: u16, bytes: &[u8]) -> Vec<Effect> {
    let owner = if ctx.window == 0 { ctx.host } else { ctx.window };
    if clipboard::write(owner, format, bytes) {
        toast("Copied")
    } else {
        toast("Clipboard busy. Try again.")
    }
}

fn copy_text(ctx: &Context<'_>, text: &str) -> Vec<Effect> {
    copy(
        ctx,
        windows::Win32::System::Ole::CF_UNICODETEXT.0,
        &transfer::unicode(text),
    )
}

impl Tools {
    pub(crate) fn import(&mut self, data: &Transfer) -> Result<usize, &'static str> {
        use organizer::{Task, MAX_TASKS, NOTE_BYTES};
        use std::collections::HashSet;
        use std::path::{Component, Path, Prefix};
        const INVALID: &str = "Invalid task, note or file reference. No items imported.";
        if !self.enabled
            || self.disabled[0] && !data.tasks.is_empty()
            || self.disabled[1] && !data.notes.is_empty()
            || self.disabled[2] && !data.shelf.is_empty()
        {
            return Err("Enable the selected tools before importing.");
        }
        if !self.book.ready || self.book.failed {
            return Err("Local tools are not ready. Retry after checking storage.");
        }
        let today = Day::today();
        let mut next = self.book.data.clone();
        let mut added = 0;
        let mut seen: HashSet<_> = next
            .tasks
            .iter()
            .map(|task| (task.day, task.text.clone()))
            .collect();
        for (date, text, done) in &data.tasks {
            let text = organizer::title(text).ok_or(INVALID)?;
            let mut date = date.unwrap_or(today);
            if Day::parse(&date.to_string()) != Some(date) {
                return Err(INVALID);
            }
            if !done && date < today {
                date = today;
            }
            if !seen.insert((date, text.clone())) {
                continue;
            }
            if next.tasks.len() >= MAX_TASKS {
                return Err("The task list is full.");
            }
            let mut task = Task::new(next.id(), date, text);
            task.done = *done;
            task.archived = *done && date < today;
            next.tasks.push(task);
            added += 1;
        }
        for (date, note) in &data.notes {
            if Day::parse(&date.to_string()) != Some(*date) || note.len() > NOTE_BYTES || note.contains('\0')
            {
                return Err(INVALID);
            }
            if note.trim().is_empty() || next.notes.contains_key(date) {
                continue;
            }
            next.notes.insert(*date, note.clone());
            added += 1;
        }
        for path in &data.shelf {
            if !transfer::valid_path(path)
                || !matches!(Path::new(path).components().next(),
                Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
            {
                return Err(INVALID);
            }
            if next.files.iter().any(|f| f.path.eq_ignore_ascii_case(path)) {
                continue;
            }
            if next.files.len() == transfer::MAX_FILES {
                return Err("The file shelf is full.");
            }
            let id = next.id();
            next.files.push(organizer::FileRef {
                id,
                path: path.clone(),
                pinned: false,
                manual: true,
            });
            added += 1;
        }
        if added != 0 {
            self.book.data = next;
            self.book.changed();
        }
        Ok(added)
    }
}

impl Module for Tools {
    fn poll(&mut self, ctx: &Context<'_>) -> Vec<Effect> {
        if !ctx.enabled {
            if self.enabled {
                self.clips = Default::default();
                self.agenda = Default::default();
                self.shelf = Default::default();
                self.pending.clear();
                self.enabled = false;
            }
            return vec![];
        }
        self.enabled = true;
        self.disabled = [
            ctx.on("tools_tasks_off"),
            ctx.on("tools_notes_off"),
            ctx.on("tools_shelf_off"),
        ];
        self.book.start(ctx.host);
        let mut effects = self.poll_clips(ctx);
        if self.book.poll() {
            effects.push(Effect::Refresh);
        }
        if ctx.on("tools_shelf_off") {
            self.pending.clear();
        }
        if self.book.conflicted() {
            self.agenda = Default::default();
            self.shelf = Default::default();
            self.pending.clear();
        } else if self.book.ready {
            while let Some(paths) = self.pending.pop_front() {
                effects.extend(self.add_to_shelf(paths));
            }
            effects.extend(self.poll_shelf(ctx));
            effects.extend(self.poll_agenda(ctx));
        }
        effects
    }

    fn activities(&self, ctx: &Context<'_>) -> Vec<Activity> {
        if !ctx.enabled || !self.book.ready || ctx.on("tools_tasks_off") {
            return vec![];
        }
        self.agenda_activities(ctx)
    }

    fn rows(&self, ctx: &Context<'_>, page: Page) -> Vec<Row> {
        let mut rows = Vec::new();
        if !ctx.enabled {
            return rows;
        }
        let conflict = if page == Page::Clipboard {
            self.history.conflict_rows(button(RETRY), button(RECOVERY))
        } else {
            self.book.conflict_rows(button(RETRY), button(RECOVERY))
        };
        if let Some(rows) = conflict {
            return rows;
        }
        let off = tool(page);
        if let Some((setting, title)) = off {
            if ctx.on(setting) {
                return vec![Row::toggle(button(ENABLE), t(title), false)];
            }
        }
        let (ready, failed) = if page == Page::Clipboard {
            (self.history.ready, self.history.failed)
        } else {
            (self.book.ready, self.book.failed)
        };
        if failed {
            rows.push(Row::text(t(if ready {
                "Changes not saved. Check folder access."
            } else {
                "Cannot read saved data. Existing files were kept."
            })));
            rows.push(actions(0, [(RETRY, "Retry")]));
        }
        if page == Page::Clipboard {
            self.clip_rows(ctx, &mut rows);
        } else if !ready {
            if !failed {
                rows.push(Row::text(t("Loading…")));
            }
        } else {
            match page {
                Page::Shelf => self.shelf_rows(&mut rows),
                Page::Links => self.link_rows(&mut rows),
                Page::Tasks | Page::Notes => self.agenda_rows(ctx, page, &mut rows),
                _ => {}
            }
        }
        if let Some((_, title)) = off {
            rows.push(Row::toggle(button(ENABLE), t(title), true));
        }
        rows
    }

    fn act(&mut self, ctx: &Context<'_>, page: Page, action: Action) -> Vec<Effect> {
        if !ctx.enabled {
            return vec![];
        }
        // Calendar navigation carries no file access or permission change.
        // Retain the date even while the organizer store is still opening.
        if let (Page::Tasks, Action::SelectDay(date)) = (page, &action) {
            let Some(day) = Day::parse(date).filter(|day| day.to_string() == *date) else {
                return toast("Enter a valid date.");
            };
            self.agenda.open_date(day);
            return vec![Effect::Refresh];
        }
        if page == Page::Clipboard && self.history.conflicted() {
            return match action {
                Action::Click(k) if k == button(RECOVERY) => self.history.locate(),
                Action::Click(k) if k == button(RETRY) => self.history.confirm_reload(k),
                Action::Confirmed(k) if k == button(RETRY) => {
                    self.clips = Default::default();
                    self.history.retry(ctx.host);
                    vec![Effect::Refresh]
                }
                _ => vec![],
            };
        }
        if page != Page::Clipboard && self.book.conflicted() {
            return match action {
                Action::Click(k) if k == button(RECOVERY) => self.book.locate(),
                Action::Click(k) if k == button(RETRY) => self.book.confirm_reload(k),
                Action::Confirmed(k) if k == button(RETRY) => {
                    self.book.retry(ctx.host);
                    vec![Effect::Refresh]
                }
                _ => vec![],
            };
        }
        if let Some((setting, _)) = tool(page) {
            if matches!(action, Action::Click(id) if id == button(ENABLE)) {
                return pref(setting, !ctx.on(setting));
            }
            if ctx.on(setting) {
                return toast("This tool is disabled.");
            }
        }
        if matches!(action, Action::Click(id) if id == button(RETRY)) {
            if page == Page::Clipboard {
                self.history.retry(ctx.host);
            } else {
                self.book.retry(ctx.host);
            }
            return vec![Effect::Refresh];
        }
        if page == Page::Clipboard {
            return self.clip_action(ctx, action);
        }
        if !self.book.ready {
            if let Action::Drop(paths) = action {
                if page == Page::Shelf && self.pending.len() < 8 && !self.book.failed {
                    self.pending.push_back(paths);
                }
            }
            return toast(if self.book.failed {
                "Cannot read saved data. Existing files were kept."
            } else {
                "Loading…"
            });
        }
        match page {
            Page::Shelf => self.shelf_action(ctx, action),
            Page::Links => self.link_action(ctx, action),
            Page::Tasks | Page::Notes => self.agenda_action(ctx, page, action),
            _ => vec![],
        }
    }

    fn back(&mut self, ctx: &Context<'_>, page: Page) -> Option<Vec<Effect>> {
        match page {
            Page::Clipboard => self.clips.back(ctx),
            Page::Links | Page::Shelf if self.shelf.back(page) => Some(vec![Effect::Refresh]),
            Page::Tasks | Page::Notes if self.agenda.back(page) => Some(vec![Effect::Refresh]),
            _ => None,
        }
    }

    fn leaving(&mut self, page: Page) {
        if page == Page::Shelf {
            self.shelf.leave();
        }
        if page == Page::Clipboard {
            self.clips.leave();
        }
    }

    fn shutdown(&mut self) {
        self.clips = Default::default();
        self.agenda = Default::default();
        self.shelf = Default::default();
        self.pending.clear();
        self.history.shutdown();
        self.book.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_is_opt_in_atomic_and_does_not_overwrite_or_execute() {
        let date = Day::today();
        let mut tools = Tools::default();
        tools.book.ready = true;
        let mut transfer = Transfer {
            tasks: vec![(None, "Keep this task".into(), false)],
            notes: vec![(date, "This must not replace the current note".into())],
            shelf: vec![r"C:\Fixtures\example.txt".into()],
        };
        tools.book.data.notes.insert(date, "Current note".into());
        assert!(tools.import(&transfer).is_err());
        tools.enabled = true;
        tools.disabled[0] = true;
        assert!(tools.import(&transfer).is_err());
        tools.disabled[0] = false;
        transfer.shelf.push(r"\\remote.example\share\x".into());
        assert!(tools.import(&transfer).is_err());
        assert!(tools.book.data.tasks.is_empty() && tools.book.data.files.is_empty());
        transfer.shelf.pop();
        assert_eq!(tools.import(&transfer), Ok(2));
        assert_eq!(tools.import(&transfer), Ok(0));
        assert_eq!(tools.book.data.notes[&date], "Current note");
        assert!(tools.book.data.files[0].manual);
        assert!(tools.history.data.entries.is_empty());
    }
}
