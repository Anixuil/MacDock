//! Persistent tools use stable IDs. A view can disappear, a file can go
//! offline and a machine can sleep without changing the underlying task.
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    TzSpecificLocalTimeToSystemTime,
};

use super::store::Record;
use super::transfer::{valid_path, MAX_FILES};

const FILETIME_EPOCH: u64 = 11_644_473_600_000;
const MAX_DATE_MS: u64 = 253_402_300_799_999;
const MAX_TIMER_MS: u64 = 7 * 86_400_000;
pub(super) const MAX_TASKS: usize = 10_000;
pub(super) const MAX_LINKS: usize = 200;
pub(super) const NOTE_BYTES: usize = 256 * 1024;
pub(super) const TITLE_BYTES: usize = 2_048;
pub(super) const MAX_ID: u32 = 0x00ff_ffff;

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Day(pub i32, pub u32, pub u32);

impl fmt::Display for Day {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.0, self.1, self.2)
    }
}

impl Day {
    fn parts(t: SYSTEMTIME) -> Self {
        Self(t.wYear as i32, t.wMonth as u32, t.wDay as u32)
    }

    pub fn today() -> Self {
        Self::parts(unsafe { GetLocalTime() })
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut fields = text.trim().split('-');
        let day = Self(
            fields.next()?.parse().ok()?,
            fields.next()?.parse().ok()?,
            fields.next()?.parse().ok()?,
        );
        (fields.next().is_none()
            && (1970..=9999).contains(&day.0)
            && (1..=12).contains(&day.1)
            && (1..=day.days_in_month()).contains(&day.2))
        .then_some(day)
    }

    pub fn days_in_month(self) -> u32 {
        let y = self.0;
        match self.1 {
            4 | 6 | 9 | 11 => 30,
            2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
            2 => 28,
            _ => 31,
        }
    }

    pub fn month(self, offset: i32) -> Self {
        let month = (self.0 * 12 + self.1 as i32 - 1 + offset).clamp(1970 * 12, 9999 * 12 + 11);
        let mut date = Self(month / 12, (month % 12 + 1) as u32, self.2);
        date.2 = date.2.min(date.days_in_month());
        date
    }

    pub fn step(self, forward: bool) -> Self {
        if forward {
            if self.2 < self.days_in_month() {
                return Self(self.0, self.1, self.2 + 1);
            }
            let mut next = self.month(1);
            if next != self {
                next.2 = 1;
            }
            next
        } else {
            if self.2 > 1 {
                return Self(self.0, self.1, self.2 - 1);
            }
            let mut prior = self.month(-1);
            if prior != self {
                prior.2 = prior.days_in_month();
            }
            prior
        }
    }

    /// Monday is zero. Used to draw seven-column calendar rows.
    pub fn first_weekday(self) -> usize {
        let y = self.0 - 1;
        let days = y * 365 + y / 4 - y / 100 + y / 400;
        (days
            + (1..self.1)
                .map(|m| Self(self.0, m, 1).days_in_month() as i32)
                .sum::<i32>())
        .rem_euclid(7) as usize
    }
}

fn local_time(ms: u64) -> Option<SYSTEMTIME> {
    let ticks = ms.checked_add(FILETIME_EPOCH)?.checked_mul(10_000)?;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(local)
}

pub(super) fn stamp(ms: u64) -> String {
    local_time(ms).map_or_else(String::new, |t| {
        format!("{} {:02}:{:02}", Day::parts(t), t.wHour, t.wMinute)
    })
}

pub(super) fn reminder(text: &str, day: Day) -> Option<(Day, u64)> {
    let parts: Vec<_> = text.split_whitespace().collect();
    let (day, clock) = match parts.as_slice() {
        [time] => (day, *time),
        [date, time] => (Day::parse(date)?, *time),
        _ => return None,
    };
    let (h, m) = clock.split_once(':')?;
    let local = SYSTEMTIME {
        wYear: day.0 as u16,
        wMonth: day.1 as u16,
        wDay: day.2 as u16,
        wHour: h.parse().ok()?,
        wMinute: m.parse().ok()?,
        ..Default::default()
    };
    if local.wHour > 23 || local.wMinute > 59 {
        return None;
    }
    let mut utc = SYSTEMTIME::default();
    let mut ft = FILETIME::default();
    unsafe {
        TzSpecificLocalTimeToSystemTime(None, &local, &mut utc).ok()?;
        SystemTimeToFileTime(&utc, &mut ft).ok()?;
    }
    let time = ((u64::from(ft.dwHighDateTime) << 32 | u64::from(ft.dwLowDateTime)) / 10_000)
        .checked_sub(FILETIME_EPOCH)?;
    // Reject a nonexistent wall-clock time during a DST jump.
    let check = local_time(time)?;
    (Day::parts(check) == day && check.wHour == local.wHour && check.wMinute == local.wMinute)
        .then_some((day, time))
}

pub(super) fn duration(text: &str) -> Option<u64> {
    let nums = text
        .trim()
        .split(':')
        .map(|n| n.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    let seconds = match nums.as_slice() {
        [m] => m.checked_mul(60)?,
        [m, s] if *s < 60 => m.checked_mul(60)?.checked_add(*s)?,
        [h, m, s] if *s < 60 && *m < 60 => h.checked_mul(3600)?.checked_add(m * 60 + s)?,
        _ => return None,
    };
    let ms = seconds.checked_mul(1000)?;
    (1..=MAX_TIMER_MS).contains(&ms).then_some(ms)
}

pub(super) fn clock(ms: u64) -> String {
    let s = ms.div_ceil(1000);
    if s >= 3600 {
        format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Timer {
    Running(u64),
    Paused(u64),
    Due(u64),
}

impl Timer {
    pub fn pause_or_resume(self, now: u64) -> Self {
        match self {
            Self::Running(until) if until > now => Self::Paused((until - now).min(MAX_TIMER_MS)),
            Self::Running(until) => Self::Due(until),
            Self::Paused(left) => Self::Running(now.saturating_add(left)),
            Self::Due(_) => self,
        }
    }

    fn json(self) -> Value {
        match self {
            Self::Running(at) => json!({"deadline":at}),
            Self::Paused(ms) => json!({"remaining":ms}),
            Self::Due(at) => json!({"pending":at}),
        }
    }

    fn read(v: &Value) -> Option<Self> {
        if v.as_object()?.len() != 1 {
            return None;
        }
        if let Some(ms) = v["remaining"].as_u64() {
            return (1..=MAX_TIMER_MS).contains(&ms).then_some(Self::Paused(ms));
        }
        if let Some(at) = v["deadline"].as_u64() {
            return (at <= MAX_DATE_MS).then_some(Self::Running(at));
        }
        v["pending"]
            .as_u64()
            .filter(|&at| at <= MAX_DATE_MS)
            .map(Self::Due)
    }
}

#[derive(Clone, Debug)]
pub(super) struct Task {
    pub id: u32,
    pub day: Day,
    pub text: String,
    pub done: bool,
    pub archived: bool,
    pub started: Option<u64>,
    pub duration_ms: u64,
    pub timer: Option<Timer>,
    pub remind: Option<u64>,
    pub notified: bool,
}

impl Task {
    pub fn new(id: u32, day: Day, text: String) -> Self {
        Self {
            id,
            day,
            text,
            done: false,
            archived: false,
            started: None,
            duration_ms: 900_000,
            timer: None,
            remind: None,
            notified: false,
        }
    }

    pub fn pending(&self) -> bool {
        self.notified || matches!(self.timer, Some(Timer::Due(_)))
    }

    pub fn complete(&mut self, done: bool) {
        self.done = done;
        self.archived = false;
        if done {
            self.started = None;
            self.timer = None;
            self.remind = None;
            self.notified = false;
        }
    }

    pub fn start_timer(&mut self, now: u64, duration: u64) {
        self.started = Some(now);
        self.duration_ms = duration.clamp(1000, MAX_TIMER_MS);
        self.timer = Some(Timer::Running(now.saturating_add(self.duration_ms)));
    }

    fn json(&self) -> Value {
        json!({"id":self.id, "date":self.day.to_string(), "text":self.text,
            "done":self.done, "archived":self.archived, "timer":self.timer.map(Timer::json),
            "started":self.started,"duration":self.duration_ms,
            "reminder":self.remind, "notified":self.notified})
    }

    fn read(id: u32, v: &Value) -> Option<Self> {
        let mut t = Self::new(id, Day::parse(v["date"].as_str()?)?, title(v["text"].as_str()?)?);
        t.done = v["done"].as_bool()?;
        t.archived = v["archived"].as_bool()?;
        t.started = v["started"].as_u64().filter(|&n| n <= MAX_DATE_MS && !t.done);
        t.duration_ms = v["duration"]
            .as_u64()
            .filter(|n| (1000..=MAX_TIMER_MS).contains(n))
            .unwrap_or(900_000);
        if !v["timer"].is_null() {
            t.timer = Some(Timer::read(&v["timer"])?);
        }
        if !v["reminder"].is_null() {
            t.remind = Some(v["reminder"].as_u64().filter(|&at| at <= MAX_DATE_MS)?);
        }
        t.notified = v["notified"].as_bool()?;
        if t.done && (t.timer.is_some() || t.remind.is_some())
            || t.archived && !t.done
            || t.notified && t.remind.is_none()
        {
            return None;
        }
        Some(t)
    }
}

pub(super) fn title(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty() && s.len() <= TITLE_BYTES && !s.chars().any(char::is_control)).then(|| s.to_string())
}

#[derive(Debug, Clone)]
pub(super) struct FileRef {
    pub id: u32,
    pub path: String,
    pub pinned: bool,
    /// Imported paths are not probed until the user asks to check paths.
    pub manual: bool,
}

#[derive(Debug, Clone)]
pub(super) struct Link {
    pub id: u32,
    pub label: String,
    pub url: String,
    pub icon: String,
}

/// Only real http(s) destinations are handed to the default browser. The
/// authority must not contain credentials, escapes or another URI scheme.
pub(super) fn web_url(input: &str) -> Option<String> {
    let input = input.trim();
    if input.len() > 4096
        || input.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '\\' | '"' | '<' | '>' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return None;
    }
    let (scheme, rest) = match input.split_once("://") {
        Some((s, rest)) if s.eq_ignore_ascii_case("http") => ("http", rest),
        Some((s, rest)) if s.eq_ignore_ascii_case("https") => ("https", rest),
        Some(_) => return None,
        None => ("https", input),
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains(['@', '%']) {
        return None;
    }
    if let Some(ip) = authority.strip_prefix('[') {
        let (address, port) = ip.split_once(']')?;
        address.parse::<std::net::Ipv6Addr>().ok()?;
        if !port.is_empty() && port.strip_prefix(':')?.parse::<u16>().ok()? == 0 {
            return None;
        }
    } else {
        let host = if let Some((name, port)) = authority.rsplit_once(':') {
            if port.parse::<u16>().ok()? == 0 {
                return None;
            }
            name
        } else {
            authority
        };
        if host.len() > 253 || !host.contains('.') && !host.eq_ignore_ascii_case("localhost") {
            return None;
        }
        for part in host.split('.') {
            if part.is_empty()
                || part.len() > 63
                || part.starts_with('-')
                || part.ends_with('-')
                || part.chars().any(|c| !c.is_alphanumeric() && c != '-')
            {
                return None;
            }
        }
        if host.chars().all(|c| c.is_ascii_digit() || c == '.') {
            host.parse::<std::net::Ipv4Addr>().ok()?;
        }
    }
    Some(format!("{scheme}://{rest}"))
}

#[derive(Clone, Default)]
pub(super) struct Book {
    pub tasks: Vec<Task>,
    pub notes: BTreeMap<Day, String>,
    pub files: Vec<FileRef>,
    pub links: Vec<Link>,
    pub today: Option<Day>,
    pub next: u32,
    pub sync_dir: Option<String>,
    pub sync_allowed: bool,
    pub reverse_allowed: bool,
    pub sync_bases: BTreeMap<Day, String>,
}

impl Book {
    pub fn id(&mut self) -> u32 {
        loop {
            self.next = self.next % MAX_ID + 1;
            if !self.files.iter().any(|f| f.id == self.next)
                && !self.tasks.iter().any(|t| t.id == self.next)
                && !self.links.iter().any(|l| l.id == self.next)
            {
                return self.next;
            }
        }
    }

    pub fn add_files(&mut self, paths: Vec<String>) -> usize {
        let before = self.files.len();
        for path in paths {
            if self.files.len() >= MAX_FILES {
                break;
            }
            if !valid_path(&path) || self.files.iter().any(|f| f.path.eq_ignore_ascii_case(&path)) {
                continue;
            }
            let id = self.id();
            self.files.push(FileRef {
                id,
                path,
                pinned: false,
                manual: false,
            });
        }
        self.files.len() - before
    }

    /// Returns (model changed, newly due). Repeated polls never re-announce
    /// a pending task, even after a process restart or the wall clock moving.
    pub fn advance(&mut self, now: u64, day: Day) -> (bool, bool) {
        let rollover = self.today.is_none_or(|d| d < day);
        let mut changed = false;
        let mut due = false;
        if rollover {
            changed = !self.tasks.is_empty();
            self.today = Some(day);
        }
        for task in &mut self.tasks {
            if rollover && task.day < day {
                if task.done {
                    task.archived = true;
                } else {
                    task.day = day;
                }
            }
            if task.done {
                continue;
            }
            if let Some(Timer::Running(at)) = task.timer {
                if now >= at {
                    task.timer = Some(Timer::Due(at));
                    due = true;
                }
            }
            if !task.notified && task.remind.is_some_and(|t| now >= t) {
                task.notified = true;
                due = true;
            }
        }
        (changed || due, due)
    }
}

impl Record for Book {
    const NAME: &'static str = "organizer.json";
    const LIMIT: usize = 32 * 1024 * 1024;

    fn encode(&self) -> Option<Vec<u8>> {
        fn entries(map: &BTreeMap<Day, String>) -> BTreeMap<String, &String> {
            map.iter().map(|(day, text)| (day.to_string(), text)).collect()
        }
        serde_json::to_vec(&json!({
            "version": 1, "next":self.next, "today":self.today.map(|d|d.to_string()),
            "tasks": self.tasks.iter().map(Task::json).collect::<Vec<_>>(),
            "notes": entries(&self.notes),
            "files": self.files.iter().map(|f| json!({"id":f.id,"path":f.path,"pinned":f.pinned,"manual":f.manual})).collect::<Vec<_>>(),
            "links": self.links.iter().map(|l| json!({"id":l.id,"label":l.label,"url":l.url,"icon":l.icon})).collect::<Vec<_>>(),
            "sync_dir": self.sync_dir, "sync_bases": entries(&self.sync_bases),
            "sync_allowed": self.sync_allowed, "reverse_allowed": self.reverse_allowed
        })).ok()
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let v: Value = serde_json::from_slice(bytes).ok()?;
        if v["version"].as_u64()? != 1 {
            return None;
        }
        let mut book = Self::default();
        book.next = u32::try_from(v["next"].as_u64()?).ok()?.min(MAX_ID);
        if !v["today"].is_null() {
            book.today = Some(Day::parse(v["today"].as_str()?)?);
        }
        let mut seen = HashSet::new();
        let mut read_id = |item: &Value| {
            let id = u32::try_from(item["id"].as_u64()?).ok()?;
            (id > 0 && id <= MAX_ID && seen.insert(id)).then_some(id)
        };
        for task in v["tasks"].as_array()? {
            if book.tasks.len() >= MAX_TASKS {
                return None;
            }
            book.tasks.push(Task::read(read_id(task)?, task)?);
        }
        for (key, text) in v["notes"].as_object()? {
            let note = text.as_str()?;
            if note.len() > NOTE_BYTES || note.contains('\0') {
                return None;
            }
            book.notes.insert(Day::parse(key)?, note.to_owned());
        }
        for f in v["files"].as_array()? {
            let path = f["path"].as_str()?;
            if book.files.len() >= MAX_FILES || !valid_path(path) {
                return None;
            }
            book.files.push(FileRef {
                id: read_id(f)?,
                path: path.to_owned(),
                pinned: f["pinned"].as_bool()?,
                manual: f["manual"].as_bool().unwrap_or(false),
            });
        }
        for link in v["links"].as_array()? {
            let icon = link["icon"].as_str()?;
            if book.links.len() >= MAX_LINKS || icon.chars().count() > 8 || icon.chars().any(char::is_control)
            {
                return None;
            }
            book.links.push(Link {
                id: read_id(link)?,
                label: title(link["label"].as_str()?)?,
                url: web_url(link["url"].as_str()?)?,
                icon: icon.to_owned(),
            });
        }
        if let Some(dir) = v["sync_dir"].as_str() {
            if !valid_path(dir) {
                return None;
            }
            book.sync_dir = Some(dir.to_owned());
            book.sync_allowed = v["sync_allowed"].as_bool() == Some(true);
            book.reverse_allowed = book.sync_allowed && v["reverse_allowed"].as_bool() == Some(true);
        }
        for (key, text) in v["sync_bases"].as_object()? {
            book.sync_bases
                .insert(Day::parse(key)?, text.as_str()?.to_owned());
        }
        Some(book)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_timers_resume_cross_midnight_and_notify_once() {
        let day = Day(2026, 12, 31);
        let next = day.step(true);
        let mut book = Book {
            today: Some(day),
            ..Book::default()
        };
        for id in 1..=3 {
            let mut task = Task::new(id, day, format!("task {id}"));
            task.timer = Some(Timer::Running(20_000 + 1000 * id as u64));
            book.tasks.push(task);
        }
        book.tasks[1].timer = book.tasks[1].timer.map(|t| t.pause_or_resume(2000));
        book.tasks[2].complete(true);
        book.tasks[0].remind = Some(21_000);
        assert_eq!(book.advance(100_000, next), (true, true));
        assert_eq!(book.tasks[0].day, next);
        assert!(book.tasks[0].pending() && book.tasks[2].archived);
        let mut restored = Book::decode(&book.encode().unwrap()).unwrap();
        assert_eq!(restored.advance(22_000, next), (false, false));
        assert_eq!(restored.tasks[1].timer, Some(Timer::Paused(20_000)));
        restored.tasks[1].timer = restored.tasks[1].timer.map(|t| t.pause_or_resume(22_000));
        assert_eq!(restored.advance(42_000, next), (true, true));
        assert_eq!(restored.advance(42_000, next), (false, false));
        assert_eq!(restored.tasks.iter().filter(|t| t.pending()).count(), 2);
    }

    #[test]
    fn dates_duration_and_urls_are_checked() {
        assert_eq!(Day::parse("2024-02-29").unwrap().step(true), Day(2024, 3, 1));
        assert_eq!(Day(2026, 12, 31).month(2), Day(2027, 2, 28));
        assert_eq!(Day(2026, 12, 1).first_weekday(), 1);
        assert!(Day::parse("2026-02-29").is_none());
        assert_eq!(duration("25"), Some(1_500_000));
        assert_eq!(duration("1:02:03"), Some(3_723_000));
        for bad in ["0", "3:60", "1:60:06", "18446744073709551615"] {
            assert!(duration(bad).is_none());
        }
        assert_eq!(
            web_url("example.org/docs").as_deref(),
            Some("https://example.org/docs")
        );
        for bad in [
            "file:///X:/app",
            "javascript:alert(1)",
            "https://user@example.org",
            "https://bad..host",
            "https://good.org\\bad",
            "http://127.0.0.1:0",
            "https://bad site",
        ] {
            assert!(web_url(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn shelf_only_stores_distinct_references() {
        let mut book = Book::default();
        assert_eq!(
            book.add_files(vec![
                r"C:\fake\A.txt".into(),
                r"C:\fake\a.txt".into(),
                "..".into()
            ]),
            1
        );
        let added = book.add_files((0..120).map(|i| format!(r"\\offline\share\{i}.bin")).collect());
        assert_eq!(added, 99);
        assert_eq!(Book::decode(&book.encode().unwrap()).unwrap().files.len(), 100);
        assert!(Book::decode(br#"{"version":50}"#).is_none());
    }
}
