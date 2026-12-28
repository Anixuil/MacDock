//! One opt-in Markdown document per local day. Only files created with this
//! schema participate in automatic reverse sync. No directory scans.
use crate::island::exit::PendingWrite;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant};

use super::organizer::{now_ms, title, Book, Day, Task, MAX_TASKS, NOTE_BYTES};
use super::{store, transfer};

const LIMIT: usize = 2 * 1024 * 1024;
const ID_MARK: &str = " <!-- windock:";
const NOTES: &str = "\n## Notes\n";

fn document(book: &Book, day: Day) -> String {
    let mut text = format!("# {day}\n\n## Tasks\n");
    for task in book.tasks.iter().filter(|task| task.day == day) {
        let state = if task.done { 'x' } else { ' ' };
        text.push_str(&format!("- [{state}] {}{ID_MARK}{} -->\n", task.text, task.id));
    }
    text.push_str(NOTES);
    if let Some(note) = book.notes.get(&day) {
        text.push_str(&note.replace("\r\n", "\n"));
    }
    text
}

#[derive(Clone, PartialEq, Eq)]
struct Line {
    id: Option<u32>,
    text: String,
    done: bool,
}

fn parse_day(day: Day, raw: &str) -> Option<(Vec<Line>, &str)> {
    let header = format!("# {day}\n\n## Tasks\n");
    let (tasks, note) = raw.strip_prefix(&header)?.split_once(NOTES)?;
    if note.len() > NOTE_BYTES || note.contains('\0') {
        return None;
    }
    let mut ids = HashSet::new();
    let mut rows = Vec::new();
    for line in tasks.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if rows.len() >= MAX_TASKS {
            return None;
        }
        let body = line
            .strip_prefix(['-', '*', '+'])?
            .strip_prefix([' ', '\t'])?
            .trim_start();
        let (done, body) = if let Some(s) = body.strip_prefix("[ ]") {
            (false, s.trim_start())
        } else if let Some(s) = body.strip_prefix("[x]").or_else(|| body.strip_prefix("[X]")) {
            (true, s.trim_start())
        } else if body.starts_with('[') {
            return None;
        } else {
            (false, body)
        };
        let (text, id) = if let Some((text, suffix)) = body.rsplit_once(ID_MARK) {
            let id = suffix.strip_suffix(" -->")?.parse::<u32>().ok()?;
            if id == 0 || !ids.insert(id) {
                return None;
            }
            (title(text)?, Some(id))
        } else {
            (title(body)?, None)
        };
        rows.push(Line { id, text, done });
    }
    Some((rows, note))
}

fn field<'a, T: PartialEq + ?Sized>(base: &'a T, local: &'a T, remote: &'a T) -> Option<&'a T> {
    if local == base {
        Some(remote)
    } else if remote == base || local == remote {
        Some(local)
    } else {
        None
    }
}

/// Independent changes to titles, checkboxes, notes or ordering can merge.
/// Never guess which edit should win for overlapping changes or deletions.
fn three_way(day: Day, base: &str, local: &str, remote: &str) -> Option<String> {
    let (b, bn) = parse_day(day, base)?;
    let (l, ln) = parse_day(day, local)?;
    let (r, rn) = parse_day(day, remote)?;
    let note = field(bn, ln, rn)?;
    let order = |entries: &[Line]| entries.iter().map(|row| row.id).collect::<Vec<_>>();
    let base_order = order(&b);
    let local_order = order(&l);
    let remote_order = order(&r);
    if base_order.contains(&None) {
        return None;
    }
    let result_order = field(&base_order, &local_order, &remote_order)?;
    let index = |entries: Vec<Line>| {
        entries
            .into_iter()
            .filter_map(|row| row.id.map(|id| (id, row)))
            .collect::<HashMap<_, _>>()
    };
    let mut new_rows = r
        .iter()
        .filter(|row| row.id.is_none())
        .cloned()
        .collect::<Vec<_>>()
        .into_iter();
    let (base_rows, left, right) = (index(b), index(l), index(r));
    if base_rows
        .keys()
        .any(|id| !left.contains_key(id) || !right.contains_key(id))
    {
        return None;
    }
    let mut out = format!("# {day}\n\n## Tasks\n");
    for id in result_order {
        let (title, done, marker) = if let Some(id) = id {
            let (text, done) = if let Some(before) = base_rows.get(id) {
                let (a, b) = (left.get(id)?, right.get(id)?);
                (
                    field(&before.text, &a.text, &b.text)?.clone(),
                    *field(&before.done, &a.done, &b.done)?,
                )
            } else {
                let row = left.get(id)?;
                if right.get(id).is_some_and(|r| r != row) {
                    return None;
                }
                (row.text.clone(), row.done)
            };
            (text, done, format!("{ID_MARK}{id} -->"))
        } else {
            let row = new_rows.next()?;
            (row.text, row.done, String::new())
        };
        let check = if done { 'x' } else { ' ' };
        out.push_str(&format!("- [{check}] {title}{marker}\n"));
    }
    out.push_str(NOTES);
    out.push_str(note);
    Some(out)
}

fn merge(book: &Book, day: Day, raw: &str, confirmed: bool) -> Option<Book> {
    let (mut rows, note) = parse_day(day, raw)?;
    let mut current: HashMap<_, _> = book
        .tasks
        .iter()
        .filter(|task| task.day == day)
        .map(|task| (task.id, task.clone()))
        .collect();
    let assigned: HashSet<_> = rows.iter().filter_map(|r| r.id).collect();
    let mut names = HashMap::<&str, VecDeque<u32>>::new();
    for old in book
        .tasks
        .iter()
        .filter(|t| t.day == day && !assigned.contains(&t.id))
    {
        names.entry(&old.text).or_default().push_back(old.id);
    }
    // Preserve identities if an editor stripped the HTML comments.
    for row in &mut rows {
        if row.id.is_none() {
            row.id = names.get_mut(row.text.as_str()).and_then(VecDeque::pop_front);
        }
    }
    let assigned: HashSet<_> = rows.iter().filter_map(|r| r.id).collect();
    let mut unknown = book
        .tasks
        .iter()
        .filter(|t| t.day == day && !assigned.contains(&t.id));
    if unknown.clone().count() == rows.iter().filter(|r| r.id.is_none()).count() {
        for row in rows.iter_mut().filter(|r| r.id.is_none()) {
            row.id = unknown.next().map(|t| t.id);
        }
    }
    let mut next = book.clone();
    let mut sorted = Vec::new();
    let old_count = current.len();
    for Line { id, text, done } in rows {
        let mut task = if let Some(id) = id {
            let mut task = current.remove(&id)?;
            task.text = text;
            task
        } else {
            Task::new(next.id(), day, text)
        };
        if done != task.done {
            if !confirmed && done && (task.timer.is_some() || task.remind.is_some()) {
                return None;
            }
            task.complete(done);
        }
        sorted.push(task);
        if sorted.len() + book.tasks.len() - old_count > MAX_TASKS {
            return None;
        }
    }
    // A partially saved file, a removed ID or a blank note is never a silent
    // local delete. Explicit replacement first saves a recovery copy.
    if !confirmed
        && (!current.is_empty() || (note.is_empty() && book.notes.get(&day).is_some_and(|s| !s.is_empty())))
    {
        return None;
    }
    if current
        .values()
        .any(|task| task.timer.is_some() || task.remind.is_some() || task.started.is_some())
    {
        return None;
    }
    next.tasks.retain(|t| t.day != day);
    next.tasks.extend(sorted);
    if note.is_empty() {
        next.notes.remove(&day);
    } else {
        next.notes.insert(day, note.to_string());
    }
    Some(next)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Resolve {
    UseLocal,
    UseFile,
}

#[derive(Clone, PartialEq, Eq)]
enum Interrupted {
    Missing,
    Empty(String),
}

struct Work {
    dir: String,
    day: Day,
    base: Option<String>,
    local: String,
    reverse: bool,
    resolution: Option<(Resolve, String)>,
    rebuild: Option<Interrupted>,
}

enum Outcome {
    Ignored,
    Written,
    Import { text: String, remote: String },
    Conflict(String),
    Interrupted(Interrupted),
    Busy,
    Error,
}

fn read(path: &Path) -> io::Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => return Err(io::ErrorKind::InvalidData.into()),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let raw = String::from_utf8(store::read_limited(path, LIMIT)?).map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(Some(raw))
}

fn create(path: &Path, bytes: &[u8]) -> io::Result<()> {
    store::create_if(path, bytes, || true)
}

/// Flush the proposed replacement first. Check both the exact original
/// bytes and the edit/cancel gate again immediately before renaming it.
fn publish(path: &Path, before: &str, local: &str, active: &AtomicBool) -> io::Result<Outcome> {
    match store::replace_if(path, local.as_bytes(), || {
        Ok(active.load(Ordering::Acquire)
            && read(path)?.as_deref() == Some(before)
            && active.load(Ordering::Acquire))
    }) {
        Ok(()) => Ok(Outcome::Written),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(Outcome::Busy),
        Err(e) => Err(e),
    }
}

/// Explicit, one-shot repair. A file that reappears or is modified while
/// the user is reviewing the prompt never inherits the earlier decision.
fn rebuild(work: &Work, path: &Path, gap: Interrupted, active: &AtomicBool) -> io::Result<Outcome> {
    if work.rebuild.as_ref() != Some(&gap) {
        return Ok(Outcome::Interrupted(gap));
    }
    let expected = match &gap {
        Interrupted::Missing => None,
        Interrupted::Empty(raw) => Some(raw.as_str()),
    };
    if !active.load(Ordering::Acquire) || read(path)?.as_deref() != expected {
        return Ok(Outcome::Busy);
    }
    let prefix = format!("WinDock-{}.recovery-{}", work.day, now_ms());
    let backup = |role: &str, body: &str| -> io::Result<()> {
        create(
            &path.with_file_name(format!("{prefix}-{role}.md")),
            body.as_bytes(),
        )
    };
    if let Some(previous) = &work.base {
        backup("last-sync", previous)?;
    }
    backup("local", &work.local)?;
    if let Some(raw) = expected {
        backup("file", raw)?;
        return publish(path, raw, &work.local, active);
    }
    if !active.load(Ordering::Acquire) {
        return Ok(Outcome::Busy);
    }
    match store::create_if(path, work.local.as_bytes(), || active.load(Ordering::Acquire)) {
        Ok(()) => Ok(Outcome::Written),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(Outcome::Busy),
        Err(e) => Err(e),
    }
}

fn run(work: &Work, active: &AtomicBool) -> io::Result<Outcome> {
    if !transfer::valid_path(&work.dir) || work.local.len() > LIMIT {
        return Ok(Outcome::Error);
    }
    let dir = PathBuf::from(&work.dir);
    if !dir.is_dir() || !active.load(Ordering::Acquire) {
        return Ok(Outcome::Error);
    }
    let path = dir.join(format!("WinDock-{}.md", work.day));
    let Some(original) = read(&path)? else {
        if work.resolution.is_some() || !active.load(Ordering::Acquire) {
            return Ok(Outcome::Error);
        }
        if work.base.is_some() || work.rebuild.is_some() {
            return rebuild(work, &path, Interrupted::Missing, active);
        }
        if work.local == format!("# {}\n\n## Tasks\n{NOTES}", work.day) {
            return Ok(Outcome::Ignored);
        }
        store::create_if(&path, work.local.as_bytes(), || active.load(Ordering::Acquire))?;
        return Ok(Outcome::Written);
    };
    if !active.load(Ordering::Acquire) {
        return Ok(Outcome::Ignored);
    }
    let remote = original.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    if remote.trim().is_empty() {
        return rebuild(work, &path, Interrupted::Empty(original), active);
    }
    if remote == work.local {
        return Ok(Outcome::Written);
    }
    if work.rebuild.is_some() {
        return Ok(Outcome::Busy);
    }
    let resolution = match &work.resolution {
        Some((choice, expected)) if expected == &remote => Some(*choice),
        Some(_) => return Ok(Outcome::Conflict(remote)),
        None => None,
    };
    let local_changed = work.base.as_deref() != Some(&work.local);
    let remote_changed = work.base.as_deref() != Some(&remote);
    if resolution.is_none() && remote_changed && (work.base.is_none() || !work.reverse) {
        return Ok(Outcome::Conflict(remote));
    }
    let import =
        resolution == Some(Resolve::UseFile) || (resolution.is_none() && remote_changed && work.reverse);
    if remote_changed {
        // A second stable sample avoids importing an editor's temporary or
        // half-written buffer. This delay is confined to the sync worker.
        std::thread::sleep(Duration::from_millis(300));
        if !active.load(Ordering::Acquire) {
            return Ok(Outcome::Ignored);
        }
        if read(&path)?.as_deref() != Some(&original) {
            return Ok(Outcome::Busy);
        }
    }
    // Preserve both versions before applying an explicit conflict choice.
    if resolution.is_some() {
        let stem = format!("WinDock-{}.conflict-{}", work.day, now_ms());
        create(&dir.join(format!("{stem}-local.md")), work.local.as_bytes())?;
        create(&dir.join(format!("{stem}-file.md")), original.as_bytes())?;
    }
    if read(&path)?.as_deref() != Some(&original) || !active.load(Ordering::Acquire) {
        return Ok(Outcome::Busy);
    }
    if import {
        let text = if local_changed && resolution.is_none() {
            let Some(text) = work
                .base
                .as_deref()
                .and_then(|base| three_way(work.day, base, &work.local, &remote))
            else {
                return Ok(Outcome::Conflict(remote));
            };
            text
        } else {
            remote.clone()
        };
        return Ok(Outcome::Import { text, remote });
    }
    publish(&path, &original, &work.local, active)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Status {
    #[default]
    Idle,
    Synced,
    Conflict,
    Interrupted,
    Busy,
    Error,
}

#[derive(Default)]
pub(super) struct Sync {
    queue: VecDeque<Day>,
    flight: Option<mpsc::Receiver<(Work, Outcome)>>,
    active: Arc<AtomicBool>,
    last: Option<Instant>,
    conflict: Option<(Day, String)>,
    pub can_import: bool,
    resolution: Option<(Resolve, String)>,
    interrupted: Option<(Day, Interrupted)>,
    rebuild: Option<(Day, Interrupted)>,
    pub status: Status,
}

impl Drop for Sync {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
    }
}

impl Sync {
    pub fn queue(&mut self, day: Day) {
        if !self.queue.contains(&day) {
            self.queue.push_back(day);
        }
    }

    pub fn conflict(&self) -> Option<Day> {
        self.conflict.as_ref().map(|c| c.0)
    }

    pub fn interrupted(&self) -> Option<Day> {
        self.interrupted.as_ref().map(|c| c.0)
    }

    pub fn rebuild(&mut self, day: Day) {
        if self.interrupted() != Some(day) {
            return;
        }
        self.rebuild = self.interrupted.take();
        self.queue.retain(|d| *d != day);
        self.queue.push_front(day);
        self.status = Status::Idle;
    }

    pub fn pause_for_edit(&mut self) {
        self.active.store(false, Ordering::Release);
        // An old confirmation is scoped to the content that preceded this edit.
        self.rebuild = None;
        self.resolution = None;
    }

    pub fn resolve(&mut self, choice: Resolve) {
        if let Some((day, remote)) = self.conflict.take() {
            self.resolution = Some((choice, remote));
            self.queue.retain(|d| *d != day);
            self.queue.push_front(day);
            self.status = Status::Idle;
        }
    }

    pub fn retry(&mut self) {
        if let Some(day) = self.conflict() {
            self.queue(day);
        }
        if let Some(day) = self.interrupted() {
            self.queue(day);
        }
        self.conflict = None;
        self.last = None;
        self.status = Status::Idle;
    }

    /// Called by the main loop only outside text composition. A result is
    /// compared against the current local document before it can mutate it.
    pub fn poll(&mut self, book: &mut Book, day: Day, host: isize, reverse: bool) -> bool {
        let Some(dir) = book.sync_dir.clone() else {
            return false;
        };
        let mut changed = false;
        if let Some(rx) = &self.flight {
            let (work, result) = match rx.try_recv() {
                Ok(v) => v,
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.status = Status::Error;
                    self.flight = None;
                    return false;
                }
            };
            self.flight = None;
            if dir != work.dir || work.reverse != reverse {
                self.queue(work.day);
                return false;
            }
            let d = work.day;
            if !self.active.load(Ordering::Acquire) && !matches!(result, Outcome::Written) {
                self.queue(d);
                self.status = Status::Busy;
                return false;
            }
            if self.interrupted() == Some(d) {
                self.interrupted = None;
            }
            self.status = match result {
                Outcome::Written => {
                    if book.sync_bases.get(&d) != Some(&work.local) {
                        book.sync_bases.insert(d, work.local);
                        changed = true;
                    }
                    Status::Synced
                }
                Outcome::Import { text, remote } if reverse && document(book, d) == work.local => {
                    if let Some(mut merged) = merge(book, d, &text, work.resolution.is_some()) {
                        if document(&merged, d) != remote {
                            self.queue(d);
                        }
                        merged.sync_bases.insert(d, remote);
                        *book = merged;
                        changed = true;
                        Status::Synced
                    } else {
                        self.can_import = merge(book, d, &remote, true).is_some();
                        self.conflict = Some((d, remote));
                        Status::Conflict
                    }
                }
                Outcome::Import { .. } => {
                    self.queue(d);
                    Status::Busy
                }
                Outcome::Conflict(text) => {
                    self.can_import = reverse && merge(book, d, &text, true).is_some();
                    self.conflict = Some((d, text));
                    Status::Conflict
                }
                Outcome::Interrupted(reason) => {
                    // An existing blank file is not an empty slot. Remember
                    // that it was observed even if it vanishes on the next poll.
                    if let std::collections::btree_map::Entry::Vacant(entry) = book.sync_bases.entry(d) {
                        entry.insert(String::new());
                        changed = true;
                    }
                    self.interrupted = Some((d, reason));
                    Status::Interrupted
                }
                Outcome::Busy => Status::Busy,
                Outcome::Error => Status::Error,
                Outcome::Ignored => Status::Idle,
            };
        }
        if self.conflict.is_some() {
            return changed;
        }
        let interval = if reverse {
            Duration::from_millis(1500)
        } else {
            Duration::from_secs(5)
        };
        if self.queue.is_empty() && self.last.is_some_and(|t| t.elapsed() < interval) {
            return changed;
        }
        let day = self.queue.pop_front().unwrap_or(day);
        self.last = Some(Instant::now());
        let work = Work {
            dir,
            day,
            base: book.sync_bases.get(&day).cloned(),
            local: document(book, day),
            reverse,
            resolution: self.resolution.take(),
            rebuild: self
                .rebuild
                .take()
                .filter(|(d, _)| *d == day)
                .map(|(_, reason)| reason),
        };
        let (tx, rx) = mpsc::channel();
        self.active = Arc::new(AtomicBool::new(true));
        let active = self.active.clone();
        // Pure rereads must never hold up a quit. A local edit or explicit conflict decision can publish files.
        let changed_locally = work.base.as_ref().is_some_and(|base| base != &work.local)
            || work.base.is_none() && work.local != format!("# {}\n\n## Tasks\n{NOTES}", work.day);
        let permit =
            (changed_locally || work.rebuild.is_some() || work.resolution.is_some()).then(PendingWrite::new);
        let result = std::thread::Builder::new()
            .name("island-markdown".into())
            .spawn(move || {
                let _write = permit;
                let result = run(&work, &active).unwrap_or(Outcome::Error);
                if tx.send((work, result)).is_ok() {
                    super::wake(host);
                }
            });
        if result.is_ok() {
            self.flight = Some(rx);
        } else {
            self.status = Status::Error;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::super::organizer::Timer;
    use super::*;

    #[test]
    fn independent_changes_merge_and_same_field_conflicts_require_a_choice() {
        let day = Day(2026, 10, 2);
        let mut b = Book::default();
        b.tasks.push(Task::new(1, day, "First".into()));
        b.tasks.push(Task::new(2, day, "Second".into()));
        b.notes.insert(day, "Note".into());
        let base = document(&b, day);
        let local = base.replace("First", "Local");
        let remote = base.replace("Second", "Remote").replace("\nNote", "\nOther");
        let merged = three_way(day, &base, &local, &remote).unwrap();
        assert!(merged.contains("Local") && merged.contains("Remote") && merged.ends_with("Other"));
        assert!(three_way(day, &base, &local, &base.replace("First", "Other")).is_none());
        let list = base
            .replace("- [ ] First <!-- windock:1 -->", "  * [ ] First")
            .replace("- [ ] Second <!-- windock:2 -->", "+ Renamed");
        let restored = merge(&b, day, &list, false).unwrap();
        assert_eq!(restored.tasks[0].id, 1);
        assert_eq!(restored.tasks[1].id, 2);
        assert_eq!(restored.tasks[1].text, "Renamed");
    }

    #[test]
    fn reverse_sync_preserves_identity_and_refuses_partial_edits() {
        let day = Day(2026, 10, 2);
        let mut b = Book::default();
        b.tasks.push(Task::new(1, day, "One".into()));
        b.tasks[0].timer = Some(Timer::Paused(100));
        b.notes.insert(day, "Keep me".into());
        let text = document(&b, day);
        let updated = text
            .replace("One", "New title")
            .replace(NOTES, &format!("- [ ] Second\n{NOTES}"));
        let next = merge(&b, day, &updated, false).unwrap();
        assert_eq!(next.tasks.len(), 2);
        assert_eq!(next.tasks[0].id, 1);
        assert_eq!(next.tasks[0].text, "New title");
        assert_eq!(next.tasks[0].timer, Some(Timer::Paused(100)));
        assert!(merge(&b, day, "", false).is_none());
        assert!(merge(&b, day, &text.replace("Keep me", ""), false).is_none());
        assert!(merge(&b, day, &text.replace("[ ]", "[x]"), false).is_none());
        assert!(merge(&b, day, &text.replace("windock:1", "windock:2"), false).is_none());
    }

    #[test]
    fn overlapping_edits_and_empty_files_are_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("windock-notes-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let work = Work {
            dir: dir.to_string_lossy().into_owned(),
            day: Day(2026, 12, 1),
            base: Some("base".into()),
            local: "local".into(),
            reverse: true,
            resolution: None,
            rebuild: None,
        };
        let file = dir.join("WinDock-2026-12-01.md");
        let active = AtomicBool::new(true);
        fs::write(&file, "remote").unwrap();
        assert!(matches!(run(&work, &active), Ok(Outcome::Conflict(_))));
        assert_eq!(fs::read_to_string(&file).unwrap(), "remote");
        fs::write(&file, "").unwrap();
        assert!(matches!(
            run(&work, &active),
            Ok(Outcome::Interrupted(Interrupted::Empty(_)))
        ));
        assert_eq!(fs::read_to_string(&file).unwrap(), "");
        fs::remove_file(file).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn manual_repair_keeps_recovery_files_and_never_overwrites_reappearing_text() {
        for (suffix, content) in [("missing", None), ("empty", Some("\r\n"))] {
            let dir = std::env::temp_dir().join(format!("windock-repair-{suffix}-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            let file = dir.join("WinDock-2026-12-02.md");
            let mut work = Work {
                dir: dir.to_string_lossy().into_owned(),
                day: Day(2026, 12, 2),
                local: "local".into(),
                base: Some("previous".into()),
                reverse: true,
                resolution: None,
                rebuild: None,
            };
            if let Some(raw) = content {
                fs::write(&file, raw).unwrap();
            }
            let active = AtomicBool::new(true);
            let Ok(Outcome::Interrupted(gap)) = run(&work, &active) else {
                panic!()
            };
            assert_eq!(read(&file).unwrap().as_deref(), content);
            work.rebuild = Some(gap);
            fs::write(&file, "new external version").unwrap();
            assert!(matches!(run(&work, &active), Ok(Outcome::Busy)));
            assert_eq!(fs::read_to_string(&file).unwrap(), "new external version");
            if let Some(raw) = content {
                fs::write(&file, raw).unwrap();
            } else {
                fs::remove_file(&file).unwrap();
            }
            assert!(matches!(run(&work, &active), Ok(Outcome::Written)));
            assert_eq!(fs::read_to_string(&file).unwrap(), "local");
            fs::remove_file(&file).unwrap();
            let mut saved = Vec::new();
            for item in fs::read_dir(&dir).unwrap() {
                let item = item.unwrap();
                assert!(item
                    .file_name()
                    .to_string_lossy()
                    .starts_with("WinDock-2026-12-02.recovery-"));
                saved.push(fs::read_to_string(item.path()).unwrap());
                fs::remove_file(item.path()).unwrap();
            }
            assert!(saved.contains(&"previous".to_string()) && saved.contains(&"local".to_string()));
            if let Some(raw) = content {
                assert!(saved.contains(&raw.to_string()));
            }
            fs::remove_dir(dir).unwrap();
        }
    }

    #[test]
    fn publish_rechecks_content_and_cancellation_after_staging() {
        let dir = std::env::temp_dir().join(format!("windock-stage-check-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("fixture.md");
        fs::write(&file, "new").unwrap();
        let active = AtomicBool::new(true);
        assert!(matches!(
            publish(&file, "old", "replace", &active),
            Ok(Outcome::Busy)
        ));
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
        active.store(false, Ordering::Release);
        assert!(matches!(
            publish(&file, "new", "replace", &active),
            Ok(Outcome::Busy)
        ));
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_file(file).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn editing_cancels_outstanding_repair_and_late_import() {
        let day = Day(2026, 12, 3);
        let mut sync = Sync::default();
        let mut book = Book {
            sync_dir: Some("synthetic".into()),
            ..Book::default()
        };
        book.notes.insert(day, "old".into());
        let local = document(&book, day);
        let remote = local.replace("old", "uncommitted");
        let (tx, rx) = mpsc::channel();
        sync.flight = Some(rx);
        sync.active.store(true, Ordering::Release);
        sync.interrupted = Some((day, Interrupted::Missing));
        sync.rebuild(day);
        sync.pause_for_edit();
        assert!(sync.rebuild.is_none());
        let work = Work {
            dir: "synthetic".into(),
            day,
            base: Some(local.clone()),
            local,
            reverse: true,
            resolution: None,
            rebuild: None,
        };
        tx.send((
            work,
            Outcome::Import {
                text: remote.clone(),
                remote,
            },
        ))
        .unwrap();
        assert!(!sync.poll(&mut book, day, 0, true));
        assert_eq!(book.notes[&day], "old");
        assert!(sync.queue.contains(&day));
    }
}
