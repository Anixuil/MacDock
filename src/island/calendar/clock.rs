//! Windows dynamic time-zone rules, including historical DST and fractional
//! offsets. Registry enumeration is done off the UI thread and only on opt-in.
use super::{
    super::api::{wake, Action, Activity, Context, Effect, InputKind, Page, Row},
    dates,
};
use crate::{i18n::t, island::tools::Day};
use serde_json::{json, Value};
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::SYSTEMTIME,
    System::{
        SystemInformation::{GetLocalTime, GetSystemTime},
        Time::{
            EnumDynamicTimeZoneInformation, SystemTimeToTzSpecificLocalTimeEx, DYNAMIC_TIME_ZONE_INFORMATION,
        },
    },
};

const ZONES: &str = "calendar_world_zones";
const ID_CLOCK: u32 = 300;
const ID_SEARCH: u32 = 301;
const ID_PREV: u32 = 302;
const ID_NEXT: u32 = 303;
const ID_BACK: u32 = 304;
const ID_ADD: u32 = 305;
const ID_REMOVE: u32 = 306;
const ID_RETRY: u32 = 307;
const ID_SHOW: u32 = 308;
const ID_MOVE: u32 = 309;
const ID_SLOT: u32 = 320;
const ID_PICK: u32 = 400;
const BATCH: usize = 9;
const MAX: usize = 5;
const DEFAULT: [&str; 5] = [
    "China Standard Time",
    "Tokyo Standard Time",
    "GMT Standard Time",
    "Eastern Standard Time",
    "Pacific Standard Time",
];

pub(super) fn handles(a: &Action) -> bool {
    matches!(a, Action::Click(300..=1000) | Action::Edited(ID_SEARCH, _))
}
fn locations(name: &str) -> Option<&'static str> {
    Some(match name {
        "China Standard Time" => "Beijing",
        "Tokyo Standard Time" => "Tokyo",
        "GMT Standard Time" => "London",
        "Eastern Standard Time" => "New York",
        "Pacific Standard Time" => "Los Angeles",
        "W. Europe Standard Time" => "Berlin",
        "Romance Standard Time" => "Paris",
        "AUS Eastern Standard Time" => "Sydney",
        "New Zealand Standard Time" => "Auckland",
        "Singapore Standard Time" => "Singapore",
        "Korea Standard Time" => "Seoul",
        "Taipei Standard Time" => "Taipei",
        "India Standard Time" => "New Delhi",
        "Nepal Standard Time" => "Kathmandu",
        "FLE Standard Time" => "Helsinki",
        "SE Asia Standard Time" => "Jakarta",
        "Arabian Standard Time" => "Dubai",
        "Central Standard Time" => "Chicago",
        "Mountain Standard Time" => "Denver",
        "UTC" => "UTC",
        _ => return None,
    })
}

struct Zone {
    id: String,
    label: String,
    info: DYNAMIC_TIME_ZONE_INFORMATION,
}
fn decode(buf: &[u16]) -> String {
    String::from_utf16_lossy(&buf[..buf.iter().position(|&u| u == 0).unwrap_or(buf.len())])
}
fn catalog() -> Vec<Zone> {
    let mut items = Vec::new();
    for index in 0..512 {
        let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
        if unsafe { EnumDynamicTimeZoneInformation(index, &mut info) } != 0 {
            break;
        }
        let id = decode(&info.TimeZoneKeyName);
        let label = decode(&info.StandardName);
        if !id.is_empty() {
            items.push(Zone { id, label, info });
        }
    }
    items.sort_by_key(|z| z.info.Bias.saturating_neg());
    items
}
fn picks(v: &Value) -> Vec<String> {
    let Some(input) = v.as_array() else {
        return DEFAULT.into_iter().map(str::to_string).collect();
    };
    let mut out = Vec::new();
    for id in input.iter().filter_map(Value::as_str) {
        if !id.trim().is_empty()
            && id.len() <= 160
            && !id.chars().any(char::is_control)
            && !out.iter().any(|x| x == id)
        {
            out.push(id.to_string());
            if out.len() == MAX {
                break;
            }
        }
    }
    out
}
fn day(time: SYSTEMTIME) -> Day {
    Day(time.wYear as i32, time.wMonth as u32, time.wDay as u32)
}
fn day_delta(target: Day, local: Day) -> String {
    match dates::serial(target) - dates::serial(local) {
        -1 => t("Yesterday").into(),
        0 => t("Today").into(),
        1 => t("Tomorrow").into(),
        _ => target.to_string(),
    }
}

impl Zone {
    fn name(&self) -> &str {
        if let Some(city) = locations(&self.id) {
            t(city)
        } else if !self.label.is_empty() {
            &self.label
        } else {
            &self.id
        }
    }
    fn matches(&self, query: &str) -> bool {
        query.is_empty()
            || [
                self.name(),
                &self.id,
                &self.label,
                locations(&self.id).unwrap_or_default(),
            ]
            .iter()
            .any(|v| v.to_lowercase().contains(query))
    }
    fn time(&self, utc: SYSTEMTIME) -> Option<SYSTEMTIME> {
        let mut result = SYSTEMTIME::default();
        unsafe {
            SystemTimeToTzSpecificLocalTimeEx(Some(&self.info), &utc, &mut result).ok()?;
        }
        Some(result)
    }
}

#[derive(Default)]
pub(super) struct Clock {
    catalog: Vec<Zone>,
    rx: Option<Receiver<Vec<Zone>>>,
    checked: Option<Instant>,
    editing: Option<usize>,
    search: String,
    page: usize,
    stamp: Option<(u16, u16, u16, u16, u16)>,
    readings: Vec<(String, String, String)>,
    previous: Vec<String>,
}
impl Clock {
    pub fn back(&mut self) -> bool {
        if self.editing.is_none() {
            return false;
        }
        self.close_picker();
        true
    }

    pub fn close_picker(&mut self) {
        self.editing = None;
        self.search.clear();
        self.page = 0;
    }
    fn load(&mut self, host: isize) {
        if self.rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.checked = Some(Instant::now());
        if std::thread::Builder::new()
            .name("island-zones".into())
            .spawn(move || {
                if tx.send(catalog()).is_ok() {
                    wake(host);
                }
            })
            .is_ok()
        {
            self.rx = Some(rx);
        }
    }

    pub fn poll(&mut self, ctx: &Context) -> Vec<Effect> {
        if !ctx.on("calendar_clock") {
            if self.checked.is_some() {
                *self = Self::default();
            }
            return Vec::new();
        }
        if ctx.page != Some(Page::Weather) && !ctx.on("calendar_clock_strip") {
            self.stamp = None;
            return vec![];
        }
        let mut refresh = false;
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok(catalog) => {
                    self.catalog = catalog;
                    self.rx = None;
                    refresh = true;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.rx = None;
                    refresh = true;
                }
            }
        }
        if self
            .checked
            .is_none_or(|v| v.elapsed() >= Duration::from_secs(3600))
        {
            self.load(ctx.host);
        }
        let utc = unsafe { GetSystemTime() };
        let local = unsafe { GetLocalTime() };
        let stamp = (utc.wYear, utc.wMonth, utc.wDay, utc.wHour, utc.wMinute);
        let ids = picks(&ctx.settings[ZONES]);
        if self.stamp != Some(stamp) || refresh || self.previous != ids {
            self.readings.clear();
            self.previous = ids;
            for id in &self.previous {
                let zone = self.catalog.iter().find(|z| z.id == *id);
                let name = zone.map(Zone::name).unwrap_or(id).to_string();
                let (hour, when) = if let Some(localized) = zone.and_then(|z| z.time(utc)) {
                    (
                        format!("{:02}:{:02}", localized.wHour, localized.wMinute),
                        format!(
                            "{}  {:02}-{:02}",
                            day_delta(day(localized), day(local)),
                            localized.wMonth,
                            localized.wDay
                        ),
                    )
                } else {
                    ("—".to_string(), t("Time zone unavailable").into())
                };
                self.readings.push((name, hour, when));
            }
            self.stamp = Some(stamp);
            refresh = true;
        }
        if refresh && ctx.page == Some(Page::Weather) {
            vec![Effect::Refresh]
        } else {
            vec![]
        }
    }

    pub fn activity(&self, ctx: &Context) -> Option<Activity> {
        if !ctx.on("calendar_clock") || !ctx.on("calendar_clock_strip") {
            return None;
        }
        let (city, time, _) = self.readings.iter().find(|(_, clock, _)| clock != "—")?;
        Some(Activity::new(Page::Weather, 6, format!("{city}  {time}"), 1))
    }

    pub fn rows(&self, ctx: &Context, rows: &mut Vec<Row>) -> bool {
        let on = ctx.on("calendar_clock");
        rows.push(Row::toggle(ID_CLOCK, t("World clocks"), on));
        if !on {
            return false;
        }
        if self.catalog.is_empty() {
            if self.rx.is_some() {
                rows.push(Row::text(t("Loading time zones…")));
            } else {
                rows.push(Row::item(ID_RETRY, t("Time zone unavailable"), t("Retry")));
            }
            return false;
        }
        if let Some(slot) = self.editing {
            rows.push(Row::heading(format!("{}  {}", t("World clock"), slot + 1)));
            rows.push(Row::item(
                ID_SEARCH,
                t("Find time zone"),
                if self.search.is_empty() {
                    t("City or Windows zone name")
                } else {
                    &self.search
                },
            ));
            rows.push(Row::buttons([
                (ID_BACK, t("Back")),
                (ID_PREV, t("Previous")),
                (ID_NEXT, t("Next")),
            ]));
            if slot < self.previous.len() {
                rows.push(Row::buttons([
                    (ID_MOVE, t("Move to first")),
                    (ID_REMOVE, t("Remove clock")),
                ]));
            }
            let mut visible = 0;
            for (idx, item) in self
                .catalog
                .iter()
                .enumerate()
                .filter(|(_, z)| z.matches(&self.search))
                .skip(self.page * BATCH)
                .take(BATCH)
            {
                visible += 1;
                rows.push(Row::item(ID_PICK + idx as u32, item.name(), &item.id));
            }
            if visible == 0 {
                rows.push(Row::text(t("No matching time zone")));
            }
            return true;
        }
        for (i, (zone, time, when)) in self.readings.iter().enumerate() {
            rows.push(Row::item(ID_SLOT + i as u32, format!("{time}   {zone}"), when));
        }
        if self.previous.len() < MAX {
            rows.push(Row::buttons([(ID_ADD, t("Add clock"))]));
        }
        rows.push(Row::toggle(
            ID_SHOW,
            t("Show first clock on the island"),
            ctx.on("calendar_clock_strip"),
        ));
        false
    }

    pub fn act(&mut self, ctx: &Context, action: Action) -> Vec<Effect> {
        if matches!(action, Action::Click(ID_CLOCK)) {
            self.close_picker();
            return super::toggle(ctx, "calendar_clock");
        }
        if !ctx.on("calendar_clock") {
            return vec![];
        }
        let mut ids = picks(&ctx.settings[ZONES]);
        match action {
            Action::Click(ID_SHOW) => return super::toggle(ctx, "calendar_clock_strip"),
            Action::Click(ID_RETRY) => self.load(ctx.host),
            Action::Click(ID_ADD) if ids.len() < MAX => {
                self.close_picker();
                self.editing = Some(ids.len());
                return vec![Effect::PushScroll];
            }
            Action::Click(id @ 320..=324) if ((id - ID_SLOT) as usize) < ids.len() => {
                self.close_picker();
                self.editing = Some((id - ID_SLOT) as usize);
                return vec![Effect::PushScroll];
            }
            Action::Click(ID_BACK) => {
                self.close_picker();
                return vec![Effect::PopScroll];
            }
            Action::Click(ID_PREV) => self.page = self.page.saturating_sub(1),
            Action::Click(ID_NEXT) => {
                let n = self.catalog.iter().filter(|z| z.matches(&self.search)).count();
                self.page = (self.page + 1).min(n.saturating_sub(1) / BATCH);
            }
            Action::Click(ID_SEARCH) => {
                return vec![Effect::Edit(
                    ID_SEARCH,
                    t("Find time zone").into(),
                    self.search.clone(),
                    InputKind::Line,
                )]
            }
            Action::Edited(ID_SEARCH, s) => {
                self.search = s.trim().to_lowercase().chars().take(80).collect();
                self.page = 0;
            }
            Action::Click(id) if id == ID_MOVE || id == ID_REMOVE || id >= ID_PICK => {
                let Some(slot) = self.editing.filter(|&s| s <= ids.len()) else {
                    return vec![];
                };
                if id == ID_MOVE && slot < ids.len() {
                    let first = ids.remove(slot);
                    ids.insert(0, first);
                } else if id == ID_REMOVE && slot < ids.len() {
                    ids.remove(slot);
                } else if let Some(item) = id.checked_sub(ID_PICK).and_then(|i| self.catalog.get(i as usize))
                {
                    if ids
                        .iter()
                        .enumerate()
                        .any(|(idx, name)| idx != slot && name == &item.id)
                    {
                        return vec![Effect::Toast(t("This time zone is already selected").into())];
                    }
                    if slot < ids.len() {
                        ids[slot] = item.id.clone();
                    } else if slot < MAX {
                        ids.push(item.id.clone());
                    }
                } else {
                    return vec![];
                }
                self.close_picker();
                return vec![Effect::Set(ZONES.into(), json!(ids)), Effect::PopScroll];
            }
            _ => return vec![],
        }
        vec![Effect::Refresh]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn five_zone_limit_removes_duplicates_and_handles_a_new_year() {
        let keys = json!(["UTC", "UTC", "Tokyo", "Paris", "Jakarta", "Berlin", "Sydney"]);
        assert_eq!(picks(&keys), ["UTC", "Tokyo", "Paris", "Jakarta", "Berlin"]);
        assert_eq!(day_delta(Day(2027, 1, 1), Day(2026, 12, 31)), t("Tomorrow"));
        assert_eq!(day_delta(Day(2026, 12, 31), Day(2027, 1, 1)), t("Yesterday"));
        assert_eq!(day_delta(Day(2026, 12, 30), Day(2027, 1, 1)), "2026-12-30");
    }
}
