//! Daily notebook, task calendar and independently resumable timers.
use std::sync::mpsc;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PATHMUSTEXIST,
    FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION;

use super::markdown::{Resolve, Status};
use super::organizer::{clock, duration, now_ms, reminder, stamp, title, Task, Timer, MAX_TASKS, NOTE_BYTES};
use super::*;

const DAY_BEFORE: u8 = 1;
const TODAY: u8 = 2;
const DAY_AFTER: u8 = 3;
const CALENDAR: u8 = 4;
const MONTH_BEFORE: u8 = 5;
const MONTH_AFTER: u8 = 6;
const DATE: u8 = 7;
const ADD: u8 = 8;
const EDIT: u8 = 9;
const COMPLETE: u8 = 10;
const SELECT: u8 = 11;
const UP: u8 = 12;
const DOWN: u8 = 13;
const DELETE: u8 = 14;
const TIMER: u8 = 15;
const PAUSE: u8 = 16;
const STOP: u8 = 17;
const REMIND: u8 = 18;
const CLEAR_REMINDER: u8 = 19;
const ACK_TIMER: u8 = 20;
const ACK_REMINDER: u8 = 21;
const ARCHIVE: u8 = 22;
const RESTORE: u8 = 23;
const ROTATE: u8 = 24;
const SOUND: u8 = 25;
const NOTES: u8 = 26;
const TASKS: u8 = 27;
const NOTE: u8 = 28;
const COPY_NOTE: u8 = 29;
const CHOOSE: u8 = 30;
const FOLDER: u8 = 31;
const ENABLE_SYNC: u8 = 32;
const REVERSE: u8 = 33;
const USE_FILE: u8 = 34;
const USE_LOCAL: u8 = 35;
const RECHECK: u8 = 36;
const MOVE_DAY: u8 = 37;
const PREV: u8 = 38;
const NEXT: u8 = 39;
const OPTIONS: u8 = 40;
const NOTE_PREV: u8 = 41;
const NOTE_NEXT: u8 = 42;
const START: u8 = 43;
const ANOTHER: u8 = 44;
const UPCOMING: u8 = 45;
const REBUILD: u8 = 46;
const TASK_PAGE: usize = 30;
const NOTE_PAGE: usize = 1600;

#[derive(Default)]
pub(super) struct Agenda {
    selected: Option<u32>,
    day: Option<Day>,
    calendar: bool,
    archive: bool,
    upcoming: bool,
    options: bool,
    page: usize,
    note_page: usize,
    sync: markdown::Sync,
    reverse: Option<bool>,
    picker: Option<mpsc::Receiver<Option<String>>>,
    now: u64,
}

fn day_id(day: Day) -> u32 {
    ((day.0 as u32 - 1970) << 9) | (day.1 << 5) | day.2
}

fn read_day(id: u32) -> Option<Day> {
    let day = Day((id >> 9) as i32 + 1970, (id >> 5) & 15, id & 31);
    Day::parse(&day.to_string())
}

fn choose_folder() -> Option<String> {
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        dlg.SetOptions(
            dlg.GetOptions().ok()?
                | FOS_PICKFOLDERS
                | FOS_FORCEFILESYSTEM
                | FOS_PATHMUSTEXIST
                | FOS_NOCHANGEDIR,
        )
        .ok()?;
        dlg.Show(HWND::default()).ok()?;
        let name = dlg.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let text = name.to_string().ok();
        CoTaskMemFree(Some(name.0.cast()));
        text.filter(|p| transfer::valid_path(p))
    }
}

impl Agenda {
    pub(super) fn back(&mut self, page: Page) -> bool {
        if self.calendar {
            self.calendar = false;
        } else if page != Page::Tasks {
            return false;
        } else if self.selected.take().is_some() {
        } else if self.options {
            self.options = false;
        } else if self.archive || self.upcoming {
            self.select_day(Day::today());
        } else {
            return false;
        }
        true
    }

    fn current(&self) -> Day {
        self.day.unwrap_or_else(Day::today)
    }

    pub(super) fn open_date(&mut self, date: Day) {
        self.select_day(date);
        self.calendar = false;
        self.options = false;
    }

    /// The same stable sequence drives drawing, pagination and reordering.
    /// Hidden completions in the upcoming view must never consume a move.
    fn visible_tasks(&self, tasks: &[Task], today: Day) -> Vec<usize> {
        let day = self.day.unwrap_or(today);
        let mut list = tasks
            .iter()
            .enumerate()
            .filter_map(|(i, task)| {
                let visible = if self.upcoming {
                    task.day > today && !task.done
                } else if self.archive {
                    task.archived
                } else {
                    task.day == day && !task.archived
                };
                visible.then_some(i)
            })
            .collect::<Vec<_>>();
        if self.archive {
            list.sort_by_key(|&i| std::cmp::Reverse(tasks[i].day));
        }
        if self.upcoming {
            list.sort_by_key(|&i| tasks[i].day);
        }
        list
    }

    fn move_task(&mut self, tasks: &mut [Task], index: usize, up: bool, today: Day) -> bool {
        let visible = self.visible_tasks(tasks, today);
        let Some(position) = visible.iter().position(|&i| i == index) else {
            return false;
        };
        let next = if up {
            position.saturating_sub(1)
        } else {
            position + 1
        };
        let Some(&other) = visible.get(next) else {
            return false;
        };
        if other == index || tasks[other].day != tasks[index].day {
            return false;
        }
        self.page = next / TASK_PAGE;
        self.selected = Some(tasks[index].id);
        tasks.swap(index, other);
        true
    }

    fn select_day(&mut self, date: Day) {
        self.day = (date != Day::today()).then_some(date);
        self.archive = false;
        self.upcoming = false;
        self.selected = None;
        self.page = 0;
        self.note_page = 0;
    }

    fn set_dir(&mut self, dir: String, book: &mut Store<Book>) {
        if book.data.sync_dir.as_ref() != Some(&dir) {
            self.sync = markdown::Sync::default();
            book.data.sync_dir = Some(dir);
            book.data.sync_allowed = false;
            book.data.reverse_allowed = false;
            book.data.sync_bases.clear();
            book.changed();
        }
    }

    fn sync_rows(&self, ctx: &Context<'_>, book: &Book, rows: &mut Vec<Row>) {
        rows.push(Row::heading(t("Markdown sync")));
        if self.picker.is_some() {
            rows.push(Row::text(t("Choose a folder in the open dialog.")));
            return;
        }
        if let Some(dir) = &book.sync_dir {
            rows.push(Row::text(dir));
        }
        rows.push(actions(0, [(CHOOSE, "Choose folder"), (FOLDER, "Enter path")]));
        if book.sync_dir.is_none() {
            return;
        }
        if ctx.on("tools_tasks_off") || ctx.on("tools_notes_off") {
            rows.push(Row::text(t("Enable tasks and notes to sync both.")));
            return;
        }
        let enabled = ctx.on("tools_markdown") && book.sync_allowed;
        rows.push(Row::toggle(
            button(ENABLE_SYNC),
            t("Export daily tasks and notes"),
            enabled,
        ));
        if !enabled {
            return;
        }
        let reverse = ctx.on("tools_reverse_sync") && book.reverse_allowed;
        rows.push(Row::toggle(
            button(REVERSE),
            t("Read edits from Markdown files"),
            reverse,
        ));
        if let Some(day) = self.sync.conflict() {
            rows.push(Row::text(format!(
                "{} · {day}",
                t("Changes conflict. Keep one version and save a recovery copy.")
            )));
            let mut choices = vec![(key(day_id(day), USE_LOCAL), t("Keep local"))];
            if reverse && self.sync.can_import {
                choices.push((key(day_id(day), USE_FILE), t("Use file")));
            } else if reverse {
                rows.push(Row::text(t(
                    "Check the Markdown structure and keep any tasks with active timers.",
                )));
            }
            choices.push((button(RECHECK), t("Recheck")));
            rows.push(Row::buttons(choices));
        } else if let Some(day) = self.sync.interrupted().filter(|&d| d == self.current()) {
            rows.push(Row::text(t("The Markdown file is missing or empty. Nothing was overwritten. Finish external edits before restoring.")));
            rows.push(actions(
                day_id(day),
                [(RECHECK, "Recheck"), (REBUILD, "Restore local day")],
            ));
        } else {
            rows.push(Row::item(
                button(RECHECK),
                t("Sync now"),
                t(match self.sync.status {
                    Status::Synced => "In sync",
                    Status::Busy => "File missing, empty or being edited. No changes applied.",
                    Status::Error => "Check folder access. Existing data was kept.",
                    _ => "One Markdown file per day",
                }),
            ));
        }
    }
}

fn calendar_rows(rows: &mut Vec<Row>, day: Day, book: &Book) {
    rows.push(actions(
        0,
        [(MONTH_BEFORE, "Previous month"), (MONTH_AFTER, "Next month")],
    ));
    rows.push(Row::text(t(
        "Mon      Tue      Wed      Thu      Fri      Sat      Sun",
    )));
    let start = day.first_weekday();
    let days = day.days_in_month() as usize;
    let mut marked = [false; 32];
    for t in &book.tasks {
        if t.day.0 == day.0 && t.day.1 == day.1 {
            marked[t.day.2 as usize] = true;
        }
    }
    for week in 0..(start + days).div_ceil(7) {
        rows.push(Row::buttons((0..7).map(|index| {
            let i = week * 7 + index;
            if i < start || i >= start + days {
                return (0, String::new());
            }
            let number = (i - start + 1) as u32;
            let date = Day(day.0, day.1, number);
            let mark = if marked[number as usize] || book.notes.contains_key(&date) {
                "·"
            } else {
                ""
            };
            let selected = if day == date { "✓ " } else { "" };
            (key(day_id(date), DATE), format!("{selected}{number}{mark}"))
        })));
    }
}

fn due_rows(tasks: &[Task], rows: &mut Vec<Row>) {
    let mut due = Vec::new();
    for task in tasks {
        if let Some(Timer::Due(at)) = task.timer {
            due.push((at, ACK_TIMER, task));
        }
        if task.notified {
            if let Some(at) = task.remind {
                due.push((at, ACK_REMINDER, task));
            }
        }
    }
    due.sort_by_key(|(at, _, _)| *at);
    if let Some((at, operation, task)) = due.first() {
        rows.push(Row::heading(format!(
            "{} · {}",
            t("Awaiting confirmation"),
            due.len()
        )));
        let kind = if *operation == ACK_TIMER {
            "Timer finished"
        } else {
            "Reminder"
        };
        rows.push(Row::item(
            key(task.id, *operation),
            short(&task.text, 80),
            format!("{} · {} · {}", stamp(*at), t(kind), t("Acknowledge")),
        ));
        if *operation == ACK_TIMER {
            rows.push(actions(
                task.id,
                [(ANOTHER, "Another round"), (COMPLETE, "Complete")],
            ));
        }
    }
}

fn task_detail(task: &Task, now: u64) -> String {
    let mut detail = vec![task.day.to_string()];
    if task.started.is_some() && task.timer.is_none() {
        detail.push(t("In progress").to_string());
    }
    if let Some(timer) = task.timer {
        detail.push(match timer {
            Timer::Running(at) => clock(at.saturating_sub(now)),
            Timer::Paused(ms) => format!("{} {}", t("Paused"), clock(ms)),
            Timer::Due(_) => t("Timer finished").to_string(),
        });
    }
    if let Some(at) = task.remind {
        detail.push(format!("{} {}", t("Reminder"), stamp(at)));
    }
    detail.join("  ·  ")
}

fn task_actions(task: &Task, rows: &mut Vec<Row>) {
    if task.archived {
        rows.push(actions(
            task.id,
            [(RESTORE, "Restore to today"), (DELETE, "Delete")],
        ));
        return;
    }
    rows.push(actions(
        task.id,
        [
            (COMPLETE, if task.done { "Reopen" } else { "Complete" }),
            (EDIT, "Edit"),
            (MOVE_DAY, "Reschedule"),
            (DELETE, "Delete"),
        ],
    ));
    if !task.done {
        match task.timer {
            Some(Timer::Due(_)) => rows.push(actions(task.id, [(ACK_TIMER, "Acknowledge timer")])),
            Some(timer) => rows.push(actions(
                task.id,
                [
                    (
                        PAUSE,
                        if matches!(timer, Timer::Paused(_)) {
                            "Resume"
                        } else {
                            "Pause"
                        },
                    ),
                    (TIMER, "Restart timer"),
                    (STOP, "Stop timer"),
                ],
            )),
            None => rows.push(actions(
                task.id,
                [
                    (
                        START,
                        if task.started.is_some() {
                            "Stop task"
                        } else {
                            "Start task"
                        },
                    ),
                    (TIMER, "Start timer"),
                ],
            )),
        }
        if task.remind.is_some() {
            rows.push(actions(
                task.id,
                [(REMIND, "Edit reminder"), (CLEAR_REMINDER, "Remove reminder")],
            ));
        } else {
            rows.push(actions(task.id, [(REMIND, "Set reminder")]));
        }
    }
    rows.push(actions(task.id, [(UP, "Move up"), (DOWN, "Move down")]));
}

impl Tools {
    pub(super) fn poll_agenda(&mut self, ctx: &Context<'_>) -> Vec<Effect> {
        let a = &mut self.agenda;
        let mut effects = Vec::new();
        let now = now_ms();
        let today = Day::today();
        if let Some(rx) = &a.picker {
            match rx.try_recv() {
                Ok(path) => {
                    a.picker = None;
                    if let Some(dir) = path.filter(|_| !ctx.on("tools_notes_off")) {
                        a.set_dir(dir, &mut self.book);
                        effects.extend(pref("tools_reverse_sync", false));
                        effects.extend(pref("tools_markdown", false));
                        if !ctx.typing && !ctx.quiet && matches!(ctx.page, None | Some(Page::Notes)) {
                            effects.push(Effect::Open(Page::Notes));
                        }
                        return effects;
                    }
                    effects.push(Effect::Refresh);
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    a.picker = None;
                    effects.extend(toast("Cannot select this folder."));
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let mut save = false;
        let book = &mut self.book.data;
        let task_enabled = !ctx.on("tools_tasks_off");
        let sync_enabled = task_enabled
            && !ctx.on("tools_notes_off")
            && ctx.on("tools_markdown")
            && book.sync_allowed
            && book.sync_dir.is_some();
        let reverse = sync_enabled.then(|| ctx.on("tools_reverse_sync") && book.reverse_allowed);
        if reverse != a.reverse {
            a.sync = markdown::Sync::default();
            a.reverse = reverse;
        }
        if task_enabled && now / 1000 != a.now / 1000 {
            let prior = book.today;
            let (changed, due) = book.advance(now, today);
            save = changed;
            if prior.is_some_and(|d| d != today) && sync_enabled {
                a.sync.queue(prior.unwrap());
                a.sync.queue(today);
            }
            if due && ctx.on("tools_timer_sound") && !ctx.quiet && ctx.visible {
                unsafe {
                    let _ = MessageBeep(MB_ICONINFORMATION);
                }
            }
            if due
                || prior != book.today
                || (ctx.page == Some(Page::Tasks)
                    && book
                        .tasks
                        .iter()
                        .any(|task| matches!(task.timer, Some(Timer::Running(_)))))
            {
                effects.push(Effect::Refresh);
            }
        }
        a.now = now;
        if ctx.typing || a.picker.is_some() {
            a.sync.pause_for_edit();
        } else if let Some(reverse) = reverse {
            let old = a.sync.status;
            let date = if matches!(ctx.page, Some(Page::Tasks | Page::Notes)) {
                a.current()
            } else {
                today
            };
            let interrupted = a.sync.interrupted();
            let changed = a.sync.poll(book, date, ctx.host, reverse);
            save |= changed;
            if changed || old != a.sync.status || interrupted != a.sync.interrupted() {
                effects.push(Effect::Refresh);
            }
        }
        if save {
            self.book.changed();
        }
        effects
    }

    pub(super) fn agenda_activities(&self, ctx: &Context<'_>) -> Vec<Activity> {
        let tasks = &self.book.data.tasks;
        let pending = tasks.iter().filter(|task| task.pending()).count();
        if pending > 0 {
            return vec![Activity::new(Page::Tasks, 65, t("Task reminder"), pending as u32)];
        }
        let now = self.agenda.now;
        let active = tasks
            .iter()
            .filter(|t| !t.done && !t.archived && (t.started.is_some() || t.timer.is_some()))
            .collect::<Vec<_>>();
        if active.is_empty() {
            return vec![];
        }
        let task = if ctx.on("tools_rotate") {
            active[(now / 8000) as usize % active.len()]
        } else {
            *active.iter().max_by_key(|t| t.started).unwrap()
        };
        let label = match task.timer {
            Some(Timer::Running(at)) => {
                format!("{}  {}", clock(at.saturating_sub(now)), short(&task.text, 48))
            }
            Some(Timer::Paused(ms)) => format!("Ⅱ {}  {}", clock(ms), short(&task.text, 48)),
            _ => short(&task.text, 48),
        };
        vec![Activity::new(Page::Tasks, 40, label, active.len() as u32)]
    }

    pub(super) fn agenda_rows(&self, ctx: &Context<'_>, page: Page, rows: &mut Vec<Row>) {
        let a = &self.agenda;
        let day = a.current();
        let book = &self.book.data;
        if page == Page::Tasks {
            due_rows(&book.tasks, rows);
        }
        let holiday = super::super::holiday(day.0, day.1, day.2).unwrap_or_default();
        rows.push(Row::heading(format!("{day}  {holiday}")));
        rows.push(actions(
            0,
            [
                (DAY_BEFORE, "‹"),
                (TODAY, "Today"),
                (CALENDAR, if a.calendar { "Hide month" } else { "Calendar" }),
                (DAY_AFTER, "›"),
            ],
        ));
        if a.calendar {
            calendar_rows(rows, day, book);
        }
        if page == Page::Notes {
            rows.push(actions(
                day_id(day),
                [(NOTE, "Edit note"), (COPY_NOTE, "Copy"), (TASKS, "Tasks")],
            ));
            if let Some(note) = book.notes.get(&day) {
                let mut chars = note.chars().skip(a.note_page * NOTE_PAGE);
                rows.push(Row::text(chars.by_ref().take(NOTE_PAGE).collect::<String>()));
                let mut nav = Vec::new();
                if a.note_page > 0 {
                    nav.push((button(NOTE_PREV), t("Previous")));
                }
                if chars.next().is_some() {
                    nav.push((button(NOTE_NEXT), t("Next")));
                }
                if !nav.is_empty() {
                    rows.push(Row::buttons(nav));
                }
            } else {
                rows.push(Row::text(t("No note for this date.")));
            }
            a.sync_rows(ctx, book, rows);
            return;
        }
        rows.push(actions(
            day_id(day),
            [
                (ADD, "New task"),
                (NOTES, "Notes"),
                (ARCHIVE, if a.archive { "Daily list" } else { "Archive" }),
                (OPTIONS, "Options"),
            ],
        ));
        if a.options {
            rows.push(Row::toggle(
                button(ROTATE),
                t("Rotate active tasks in the island"),
                ctx.on("tools_rotate"),
            ));
            rows.push(Row::toggle(
                button(SOUND),
                t("Play a reminder sound"),
                ctx.on("tools_timer_sound"),
            ));
        }
        let today = Day::today();
        let upcoming = book.tasks.iter().filter(|t| t.day > today && !t.done).count();
        if upcoming > 0 || a.upcoming {
            rows.push(Row::item(
                button(UPCOMING),
                t(if a.upcoming { "Daily list" } else { "Upcoming" }),
                upcoming.to_string(),
            ));
        }
        let list = a.visible_tasks(&book.tasks, today);
        let completed = list.iter().filter(|&&i| book.tasks[i].done).count();
        if list.is_empty() {
            rows.push(Row::text(t(if a.archive {
                "Completed tasks appear here the next day."
            } else {
                "No tasks for this date."
            })));
            return;
        }
        if a.archive {
            rows.push(Row::heading(format!("{} · {}", t("Archive"), list.len())));
        } else if !a.upcoming {
            rows.push(Row::progress(
                format!("{}  {completed}/{}", t("Completed"), list.len()),
                completed as f32 / list.len() as f32,
            ));
        }
        let page = a.page.min((list.len() - 1) / TASK_PAGE);
        let mut group = None;
        for &index in list.iter().skip(page * TASK_PAGE).take(TASK_PAGE) {
            let task = &book.tasks[index];
            if (a.archive || a.upcoming) && group != Some(task.day) {
                rows.push(Row::heading(task.day.to_string()));
                group = Some(task.day);
            }
            let selected = a.selected == Some(task.id);
            let status = if task.done {
                "✓"
            } else if selected {
                "●"
            } else {
                "○"
            };
            rows.push(Row::item(
                key(task.id, SELECT),
                format!("{status}  {}", short(&task.text, 80)),
                task_detail(task, a.now),
            ));
            if selected {
                task_actions(task, rows);
            }
        }
        if list.len() > TASK_PAGE {
            rows.push(actions(0, [(PREV, "Previous"), (NEXT, "Next")]));
        }
    }

    pub(super) fn agenda_action(&mut self, ctx: &Context<'_>, page: Page, action: Action) -> Vec<Effect> {
        let a = &mut self.agenda;
        if matches!(action, Action::Click(k) if matches!(op(k), NOTE | ADD | CHOOSE | FOLDER | EDIT | MOVE_DAY | TIMER | REMIND))
            || matches!(action, Action::ImportText(_))
        {
            a.sync.pause_for_edit();
        }
        let day = a.current();
        let book = &mut self.book.data;
        let mut save = false;
        let mut dirty_day = None;
        match action {
            Action::ImportText(text) if page == Page::Notes => {
                let mut draft = book.notes.get(&day).cloned().unwrap_or_default();
                if !draft.is_empty() {
                    draft.push_str("\r\n");
                }
                draft.push_str(&text);
                return edit(key(day_id(day), NOTE), "Daily note", &draft, InputKind::Multiline);
            }
            Action::ImportText(text) => {
                return edit(key(day_id(day), ADD), "New task", &text, InputKind::Line)
            }
            Action::Click(k) => {
                let id = target(k);
                let now = now_ms();
                match op(k) {
                    DAY_BEFORE | DAY_AFTER => a.select_day(day.step(op(k) == DAY_AFTER)),
                    TODAY => a.select_day(Day::today()),
                    CALENDAR => a.calendar = !a.calendar,
                    MONTH_BEFORE | MONTH_AFTER => {
                        a.select_day(day.month(if op(k) == MONTH_BEFORE { -1 } else { 1 }))
                    }
                    DATE => {
                        if let Some(d) = read_day(id) {
                            a.select_day(d);
                            a.calendar = false;
                        }
                    }
                    PREV | NEXT => {
                        let last =
                            a.visible_tasks(&book.tasks, Day::today()).len().saturating_sub(1) / TASK_PAGE;
                        let page = a.page.min(last);
                        a.page = if op(k) == PREV {
                            page.saturating_sub(1)
                        } else {
                            (page + 1).min(last)
                        };
                    }
                    NOTE_PREV => a.note_page = a.note_page.saturating_sub(1),
                    NOTE_NEXT => a.note_page = (a.note_page + 1).min(NOTE_BYTES / NOTE_PAGE),
                    TASKS => return vec![Effect::Open(Page::Tasks)],
                    NOTES => return vec![Effect::Open(Page::Notes)],
                    ROTATE => return pref("tools_rotate", !ctx.on("tools_rotate")),
                    SOUND => return pref("tools_timer_sound", !ctx.on("tools_timer_sound")),
                    ARCHIVE => {
                        a.selected = None;
                        a.page = 0;
                        a.archive = !a.archive;
                        a.upcoming = false;
                    }
                    UPCOMING => {
                        a.selected = None;
                        a.page = 0;
                        a.upcoming = !a.upcoming;
                        a.archive = false;
                    }
                    OPTIONS => a.options = !a.options,
                    NOTE | COPY_NOTE => {
                        let Some(d) = read_day(id) else { return vec![] };
                        let note = book.notes.get(&d).map(String::as_str).unwrap_or_default();
                        if op(k) == NOTE {
                            return edit(k, "Daily note", note, InputKind::Multiline);
                        }
                        if note.is_empty() {
                            return toast("No note for this date.");
                        }
                        return copy_text(ctx, note);
                    }
                    ADD => return edit(k, "New task", "", InputKind::Line),
                    CHOOSE if a.picker.is_none() => {
                        let host = ctx.host;
                        let (tx, rx) = mpsc::channel();
                        let ok = std::thread::Builder::new()
                            .name("island-note-folder".into())
                            .spawn(move || {
                                let folder = unsafe {
                                    if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() {
                                        let folder = choose_folder();
                                        CoUninitialize();
                                        folder
                                    } else {
                                        None
                                    }
                                };
                                if tx.send(folder).is_ok() {
                                    wake(host);
                                }
                            });
                        if ok.is_err() {
                            return toast("Cannot select this folder.");
                        }
                        a.picker = Some(rx);
                    }
                    FOLDER => {
                        return edit(
                            k,
                            "Absolute path to an existing Markdown folder",
                            book.sync_dir.as_deref().unwrap_or(""),
                            InputKind::Line,
                        )
                    }
                    ENABLE_SYNC => {
                        let enabled = !(book.sync_allowed && ctx.on("tools_markdown"));
                        book.sync_allowed = enabled;
                        book.reverse_allowed = false;
                        self.book.changed();
                        let mut effects = pref("tools_markdown", enabled);
                        effects.extend(pref("tools_reverse_sync", false));
                        return effects;
                    }
                    REVERSE if !book.reverse_allowed || !ctx.on("tools_reverse_sync") => {
                        return confirm(
                            k,
                            "Apply edits from WinDock Markdown files to local tasks and notes?",
                        )
                    }
                    REVERSE => {
                        book.reverse_allowed = false;
                        self.book.changed();
                        return pref("tools_reverse_sync", false);
                    }
                    USE_FILE => {
                        return confirm(
                            k,
                            "Replace the local day with this file? Save a recovery copy first.",
                        )
                    }
                    USE_LOCAL => {
                        return confirm(
                            k,
                            "Replace this file with the local day? Save a recovery copy first.",
                        )
                    }
                    REBUILD if a.sync.interrupted() == Some(day) && read_day(id) == Some(day) => {
                        let question = format!("{}\n\nWinDock-{day}.md\n{}", t("Restore this day from WinDock?"),
                            t("Keep recovery copies first. A file that reappears or changes will not be replaced."));
                        return vec![Effect::Confirm(k, question)];
                    }
                    RECHECK => {
                        a.sync.retry();
                        a.sync.queue(day);
                    }
                    _ => {
                        let Some(index) = book.tasks.iter().position(|task| task.id == id) else {
                            return vec![];
                        };
                        let task = &mut book.tasks[index];
                        let original = task.day;
                        match op(k) {
                            SELECT => {
                                a.selected = (a.selected != Some(id)).then_some(id);
                                return vec![Effect::Refresh];
                            }
                            EDIT => return edit(k, "Edit task", &task.text, InputKind::Line),
                            DELETE => return confirm(k, "Remove this task and its reminders?"),
                            COMPLETE if !task.done && (task.timer.is_some() || task.remind.is_some()) => {
                                return confirm(k, "Complete this task and cancel its timers and reminders?")
                            }
                            COMPLETE => task.complete(!task.done),
                            RESTORE => {
                                task.complete(false);
                                task.day = Day::today();
                                a.select_day(task.day);
                            }
                            MOVE_DAY => {
                                return edit(
                                    k,
                                    "Task date (YYYY-MM-DD)",
                                    &task.day.to_string(),
                                    InputKind::Line,
                                )
                            }
                            START if !task.done && task.timer.is_none() => {
                                task.started = task.started.is_none().then_some(now);
                            }
                            TIMER if !task.done => {
                                return edit(
                                    k,
                                    "Minutes, MM:SS or HH:MM:SS",
                                    &clock(task.duration_ms),
                                    InputKind::Line,
                                )
                            }
                            REMIND if !task.done => {
                                return edit(
                                    k,
                                    "Reminder (YYYY-MM-DD HH:MM or HH:MM)",
                                    &task
                                        .remind
                                        .map(stamp)
                                        .unwrap_or_else(|| format!("{} 09:00", task.day)),
                                    InputKind::Line,
                                )
                            }
                            CLEAR_REMINDER | ACK_REMINDER => {
                                task.notified = false;
                                task.remind = None;
                            }
                            STOP => {
                                task.timer = None;
                                task.started = None;
                            }
                            ACK_TIMER if matches!(task.timer, Some(Timer::Due(_))) => {
                                task.timer = None;
                                task.started = None;
                            }
                            ANOTHER if matches!(task.timer, Some(Timer::Due(_))) => {
                                task.start_timer(now, task.duration_ms)
                            }
                            PAUSE => task.timer = task.timer.map(|v| v.pause_or_resume(now)),
                            UP | DOWN => {
                                if !a.move_task(&mut book.tasks, index, op(k) == UP, Day::today()) {
                                    return vec![];
                                }
                            }
                            _ => return vec![],
                        }
                        dirty_day = Some(original);
                        save = true;
                    }
                }
            }
            Action::Edited(k, text) => {
                let id = target(k);
                match op(k) {
                    NOTE => {
                        let Some(date) = read_day(id) else { return vec![] };
                        if text.len() > NOTE_BYTES || text.contains('\0') {
                            return toast("Note exceeds 256 KiB.");
                        }
                        if text.is_empty() && book.notes.contains_key(&date) {
                            return confirm(k, "Clear this daily note?");
                        }
                        book.notes.insert(date, text);
                        a.note_page = 0;
                        dirty_day = Some(date);
                    }
                    ADD => {
                        if book.tasks.len() >= MAX_TASKS {
                            return toast("The task list is full.");
                        }
                        let Some(date) = read_day(id) else { return vec![] };
                        let Some(text) = title(&text) else {
                            return toast("Enter a short task title.");
                        };
                        let id = book.id();
                        a.select_day(date);
                        a.selected = Some(id);
                        book.tasks.insert(0, Task::new(id, date, text));
                        dirty_day = Some(date);
                    }
                    FOLDER => {
                        let dir = text.trim().trim_matches('"');
                        if !transfer::valid_path(dir) {
                            return toast("Check the address or file path.");
                        }
                        a.set_dir(dir.to_owned(), &mut self.book);
                        let mut effects = pref("tools_reverse_sync", false);
                        effects.extend(pref("tools_markdown", false));
                        effects.push(Effect::Refresh);
                        return effects;
                    }
                    EDIT | MOVE_DAY | TIMER | REMIND => {
                        let Some(task) = book.tasks.iter_mut().find(|task| task.id == id) else {
                            return vec![];
                        };
                        let prior = task.day;
                        let now = now_ms();
                        match op(k) {
                            EDIT => {
                                let Some(text) = title(&text) else {
                                    return toast("Enter a short task title.");
                                };
                                task.text = text;
                            }
                            MOVE_DAY => {
                                let Some(day) = Day::parse(&text) else {
                                    return toast("Enter a valid date.");
                                };
                                if task.remind.is_some() && task.day != day {
                                    return toast("Change or remove the scheduled reminder first.");
                                }
                                task.day = day;
                                a.select_day(day);
                            }
                            TIMER if !task.done => {
                                let Some(ms) = duration(&text) else {
                                    return toast("Choose a duration from one second to seven days.");
                                };
                                task.start_timer(now, ms);
                            }
                            REMIND if !task.done => {
                                let Some((date, at)) = reminder(&text, task.day).filter(|(_, at)| *at > now)
                                else {
                                    return toast("Choose a future date and time.");
                                };
                                task.day = date;
                                task.remind = Some(at);
                                task.notified = false;
                                a.select_day(date);
                            }
                            _ => return vec![],
                        }
                        if prior != task.day {
                            a.sync.queue(prior);
                        }
                        dirty_day = Some(task.day);
                    }
                    _ => return vec![],
                }
                save = true;
            }
            Action::Confirmed(k) => {
                let id = target(k);
                match op(k) {
                    REBUILD
                        if !ctx.typing
                            && ctx.on("tools_markdown")
                            && book.sync_allowed
                            && read_day(id) == Some(day)
                            && a.sync.interrupted() == Some(day) =>
                    {
                        a.sync.rebuild(day);
                    }
                    REVERSE if ctx.on("tools_markdown") && book.sync_allowed => {
                        book.reverse_allowed = true;
                        self.book.changed();
                        return pref("tools_reverse_sync", true);
                    }
                    USE_FILE | USE_LOCAL if a.sync.conflict() == read_day(id) => {
                        if op(k) == USE_LOCAL {
                            a.sync.resolve(Resolve::UseLocal);
                        } else if ctx.on("tools_reverse_sync") {
                            a.sync.resolve(Resolve::UseFile);
                        }
                    }
                    NOTE => {
                        let Some(day) = read_day(id) else { return vec![] };
                        book.notes.remove(&day);
                        dirty_day = Some(day);
                        save = true;
                    }
                    DELETE | COMPLETE => {
                        if let Some(index) = book.tasks.iter().position(|t| t.id == id) {
                            dirty_day = Some(book.tasks[index].day);
                            if op(k) == DELETE {
                                book.tasks.remove(index);
                                a.selected = None;
                            } else {
                                book.tasks[index].complete(true);
                            }
                            save = true;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        if save {
            if a.reverse.is_some() {
                if let Some(d) = dirty_day {
                    a.sync.queue(d);
                }
                if day != a.current() {
                    a.sync.queue(a.current());
                }
            }
            self.book.changed();
        }
        vec![Effect::Refresh]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selecting_from_calendar_before_storage_load_sets_the_day_for_new_tasks() {
        let config = json!({});
        let ctx = Context {
            host: 0,
            window: 0,
            page: Some(Page::Calendar),
            settings: &config,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        };
        let mut tools = Tools::default();
        tools.agenda.upcoming = true;
        tools.agenda.calendar = true;
        tools.agenda.page = 3;
        tools.act(&ctx, Page::Tasks, Action::SelectDay("2028-02-29".into()));
        assert_eq!(tools.agenda.current(), Day(2028, 2, 29));
        assert!(!tools.agenda.upcoming && !tools.agenda.calendar && tools.agenda.page == 0);
        tools.act(&ctx, Page::Tasks, Action::SelectDay("2027-02-29".into()));
        assert_eq!(tools.agenda.current(), Day(2028, 2, 29));
        tools.book.ready = true;
        let add = tools
            .rows(&ctx, Page::Tasks)
            .into_iter()
            .find_map(|r| match r {
                Row::Buttons(v) => v.into_iter().find(|(id, _)| op(*id) == ADD).map(|(id, _)| id),
                _ => None,
            })
            .unwrap();
        tools.act(&ctx, Page::Tasks, Action::Edited(add, "From calendar".into()));
        assert_eq!(tools.book.data.tasks[0].day, Day(2028, 2, 29));
    }

    #[test]
    fn upcoming_moves_ignore_hidden_completions_and_follow_page_boundaries() {
        let today = Day(2026, 12, 30);
        let tomorrow = today.step(true);
        let mut agenda = Agenda {
            upcoming: true,
            ..Default::default()
        };
        let mut tasks = (1..=34)
            .map(|id| Task::new(id, tomorrow, id.to_string()))
            .collect::<Vec<_>>();
        tasks[1].complete(true);
        tasks[33].day = tomorrow.step(true);
        assert!(agenda.move_task(&mut tasks, 2, true, today));
        assert_eq!((tasks[0].id, tasks[1].id, tasks[2].id), (3, 2, 1));
        assert!(agenda.move_task(&mut tasks, 30, false, today));
        assert_eq!((agenda.page, agenda.selected), (1, Some(31)));
        assert!(agenda.move_task(&mut tasks, 31, true, today));
        assert_eq!((agenda.page, agenda.selected), (0, Some(31)));
        assert!(!agenda.move_task(&mut tasks, 32, false, today));
        assert!(!agenda.move_task(&mut tasks, 1, false, today));
    }

    #[test]
    fn a_date_survives_a_midnight_edit_and_calendar_navigation() {
        for day in [Day(1970, 1, 1), Day(2028, 2, 29), Day(9999, 12, 31)] {
            assert_eq!(read_day(target(key(day_id(day), NOTE))), Some(day));
        }
        assert!(read_day(0).is_none());
    }

    #[test]
    fn pending_items_are_ordered_and_separately_addressable() {
        let mut a = Task::new(8, Day(2026, 1, 1), "A".into());
        a.timer = Some(Timer::Due(5));
        a.notified = true;
        a.remind = Some(3);
        let mut rows = vec![];
        due_rows(&[a.clone()], &mut rows);
        assert!(matches!(&rows[1], Row::Item {id, ..} if *id == key(a.id, ACK_REMINDER)));
        a.notified = false;
        rows.clear();
        due_rows(&[a.clone()], &mut rows);
        assert!(matches!(&rows[1], Row::Item {id, ..} if *id == key(a.id, ACK_TIMER)));
    }
}
