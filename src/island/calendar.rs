//! Native calendar, weather and work reminders. All network access is guarded
//! by the weather permission and an explicit city or current-location choice.
mod clock;
mod dates;
mod schedule;
mod text;
mod weather;

use super::{
    api::{Action, Activity, Context, Effect, InputKind, Module, Page, Row, WeatherNow},
    tools::Day,
};
use crate::i18n::t;
use dates::{Dates, Kind};
use schedule::{Pattern, Payday, Schedule, State};
use serde_json::{json, Value};
use std::{cell::RefCell, rc::Rc};
use windows::Win32::System::SystemInformation::GetLocalTime;

pub(crate) use text::translation;
#[cfg(test)]
pub(crate) use weather::tests::sample_weather_rows;
#[cfg(test)]
pub(in crate::island) use weather::describe as describe_weather;

thread_local! {
    // Flyouts and agenda are rendered on the same UI thread. Keep a single
    // immutable snapshot; a date cell must never re-open the settings file.
    static SHARED:RefCell<Option<Rc<Dates>>> = const { RefCell::new(None) };
}

pub(crate) fn holiday(year: i32, month: u32, day: u32) -> Option<String> {
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || day == 0
        || day > Day(year, month, 1).days_in_month()
    {
        return None;
    }
    SHARED.with(|v| {
        v.borrow()
            .as_ref()
            .and_then(|cal| cal.label(Day(year, month, day)))
    })
}

fn toggle(ctx: &Context, key: &str) -> Vec<Effect> {
    vec![Effect::Set(key.into(), json!(!ctx.on(key)))]
}

fn local() -> (Day, u32) {
    let n = unsafe { GetLocalTime() };
    (
        Day(n.wYear as i32, n.wMonth as u32, n.wDay as u32),
        n.wHour as u32 * 3600 + n.wMinute as u32 * 60 + n.wSecond as u32,
    )
}

const MARKS: &str = "calendar_marks";
const MARK_ENABLED: &str = "calendar_marks_on";
const CN: &str = "calendar_mainland_holidays";
const WORK: &str = "calendar_offwork";
const SCHEDULE: &str = "calendar_schedule";

#[derive(Default)]
pub(crate) struct Calendar {
    dates: Rc<Dates>,
    marks: Value,
    focus: Option<Day>,
    editing: Option<Day>,
    clock: clock::Clock,
    forecast: weather::Weather,
    estimate: Option<f64>,
    last_work: Option<(Day, u32, u32)>,
    last_second: Option<(Day, u32)>,
}

impl Calendar {
    /// 顶栏直接读取天气模块的当前快照，不在绘制阶段另行定位或请求预报。
    pub(in crate::island) fn strip_weather(&self, ctx: &Context<'_>) -> Option<WeatherNow> {
        self.forecast.strip_weather(ctx)
    }

    /// 仅在已经选定地点、允许展示且还没有可用实况时预留温度位置。
    pub(in crate::island) fn strip_weather_pending(&self, ctx: &Context<'_>) -> bool {
        self.forecast.strip_weather_pending(ctx)
    }

    fn sync_dates(&mut self, ctx: &Context) -> bool {
        let enabled = ctx.on(MARK_ENABLED);
        let cn = enabled && ctx.on(CN);
        let raw = if enabled {
            &ctx.settings[MARKS]
        } else {
            &Value::Null
        };
        if self.dates.enabled == enabled && self.dates.china == cn && self.marks == *raw {
            return false;
        }
        self.dates = Rc::new(Dates::load(enabled, cn, raw));
        self.marks = raw.clone();
        SHARED.with(|d| *d.borrow_mut() = enabled.then(|| self.dates.clone()));
        true
    }

    fn month_rows(&self, ctx: &Context) -> Vec<Row> {
        let enabled = ctx.on(MARK_ENABLED);
        let mut rows = vec![Row::toggle(1, t("Calendar marks"), enabled)];
        if enabled {
            rows.push(Row::toggle(
                2,
                t("Mainland China holidays · 2025–2027"),
                ctx.on(CN),
            ));
        }
        let today = Day::today();
        let date = self.focus.unwrap_or(today);
        rows.push(Row::heading(format!("{:04}-{:02}", date.0, date.1)));
        rows.push(Row::buttons([
            (3, t("Previous month")),
            (4, t("Today")),
            (5, t("Next month")),
        ]));
        rows.push(Row::text(t(
            "Mon      Tue      Wed      Thu      Fri      Sat      Sun",
        )));
        let start = date.first_weekday();
        let count = date.days_in_month() as usize;
        for week in 0..(start + count).div_ceil(7) {
            rows.push(Row::buttons((0..7).map(|index| {
                let i = week * 7 + index;
                if i < start || i >= start + count {
                    return (0, String::new());
                }
                let d = Day(date.0, date.1, (i - start + 1) as u32);
                let selected = if date == d {
                    "✓ "
                } else if d == today {
                    "•"
                } else {
                    ""
                };
                let tag = if !enabled {
                    ""
                } else {
                    match self.dates.kind(d) {
                        Some(Kind::Work) => t("Wk"),
                        Some(Kind::Off) => t("Rest"),
                        _ if self.dates.marks.contains_key(&d) => "·",
                        _ => "",
                    }
                };
                (dates::encode(d), format!("{selected}{}{tag}", d.2))
            })));
        }
        let note = self
            .dates
            .label(date)
            .unwrap_or_else(|| t("No date mark").to_owned());
        rows.push(Row::heading(format!("{date}    {note}")));
        if enabled {
            rows.push(Row::buttons([
                (10, t("Day off")),
                (11, t("Working day")),
                (12, t("Date note")),
            ]));
            if self.dates.marks.contains_key(&date) {
                rows.push(Row::buttons([(13, t("Clear custom mark"))]));
            }
            rows.push(Row::text(t(
                "Manual workdays and days off override the regular schedule.",
            )));
        }
        rows.push(Row::buttons([
            (15, t("Go to date")),
            (16, t("Tasks")),
            (17, t("Work schedule")),
        ]));
        rows
    }

    fn mark(&self, date: Day, kind: Option<Kind>, note: String) -> Vec<Effect> {
        let mut raw = self.marks.as_object().cloned().unwrap_or_default();
        let key = date.to_string();
        if let Some(value) = kind {
            if !raw.contains_key(&key) && raw.len() >= 4096 {
                return vec![Effect::Toast(
                    t("Remove a date mark before adding another").into(),
                )];
            }
            raw.insert(key,json!({"kind":match value{Kind::Work=>"work",Kind::Off=>"off",Kind::Note=>"note"},"note":note}));
        } else {
            raw.remove(&key);
        }
        vec![Effect::Set(MARKS.into(), Value::Object(raw))]
    }

    fn month_action(&mut self, ctx: &Context, action: Action) -> Vec<Effect> {
        let date = self.focus.unwrap_or_else(Day::today);
        let existing = self.dates.marks.get(&date);
        match action {
            Action::Click(1) => return toggle(ctx, MARK_ENABLED),
            Action::Click(2) if ctx.on(MARK_ENABLED) => return toggle(ctx, CN),
            Action::Click(3) => self.focus = Some(date.month(-1)),
            Action::Click(4) => self.focus = None,
            Action::Click(5) => self.focus = Some(date.month(1)),
            Action::Click(15) => {
                return vec![Effect::Edit(
                    15,
                    t("Go to date").into(),
                    date.to_string(),
                    InputKind::Line,
                )]
            }
            Action::Edited(15, value) => {
                let Some(day) = Day::parse(&value) else {
                    return vec![Effect::Toast(t("Use a valid date in YYYY-MM-DD format").into())];
                };
                self.focus = Some(day);
            }
            Action::Click(16) => return vec![Effect::OpenTasksOn(date.to_string())],
            Action::Click(17) => return vec![Effect::Open(Page::Countdown)],
            Action::Click(id @ (10 | 11)) if ctx.on(MARK_ENABLED) => {
                let kind = if id == 10 { Kind::Off } else { Kind::Work };
                return self.mark(
                    date,
                    Some(kind),
                    existing.map(|m| m.note.clone()).unwrap_or_default(),
                );
            }
            Action::Click(12) if ctx.on(MARK_ENABLED) => {
                self.editing = Some(date);
                return vec![Effect::Edit(
                    12,
                    t("Date note").into(),
                    existing.map(|m| m.note.clone()).unwrap_or_default(),
                    InputKind::Line,
                )];
            }
            Action::Edited(12, value) if ctx.on(MARK_ENABLED) => {
                let Some(d) = self.editing.take() else {
                    return vec![];
                };
                let title = value.trim();
                if title.chars().count() > 80 || title.chars().any(char::is_control) {
                    return vec![Effect::Toast(t("Keep the note within 80 characters").into())];
                }
                let kind = self.dates.marks.get(&d).map(|m| m.kind).unwrap_or(Kind::Note);
                let saved = if kind == Kind::Note && title.is_empty() {
                    None
                } else {
                    Some(kind)
                };
                return self.mark(d, saved, title.to_owned());
            }
            Action::Click(13) if ctx.on(MARK_ENABLED) => return self.mark(date, None, String::new()),
            Action::Click(id) => {
                if let Some(day) = dates::decode(id) {
                    self.focus = Some(day);
                } else {
                    return vec![];
                }
            }
            _ => return vec![],
        }
        vec![Effect::Refresh]
    }

    fn work_rows(&self, ctx: &Context) -> Vec<Row> {
        let mut rows = vec![Row::toggle(1, t("Off-work countdown"), ctx.on(WORK))];
        if !ctx.on(WORK) {
            return rows;
        }
        let (date, now) = local();
        let schedule = Schedule::read(&ctx.settings[SCHEDULE]);
        let shift = schedule.shift(date, now, &self.dates);
        let title = if shift.to_event > 0 {
            format!("{}    {}", shift.label(), schedule::duration(shift.to_event))
        } else {
            shift.label().into()
        };
        rows.push(Row::Progress {
            title,
            fraction: schedule.progress(shift).clamp(0., 1.),
        });
        if shift.state == State::Lunch {
            rows.push(Row::text(format!(
                "{}    {}",
                t("Off work in"),
                schedule::duration(shift.stay)
            )));
        }
        if let Some(label) = self.dates.label(shift.day) {
            rows.push(Row::text(label));
        }
        if matches!(shift.state, State::Off | State::After) {
            if let Some(day) = schedule.next_shift(date, &self.dates) {
                rows.push(Row::text(format!(
                    "{}   {day}  {}",
                    t("Next shift"),
                    schedule::clock(schedule.start)
                )));
            }
        }
        if let Some(day) = schedule.next_payday(date, &self.dates) {
            let days = dates::serial(day) - dates::serial(date);
            let label = if days == 0 {
                t("Today").to_owned()
            } else {
                format!("{days} {}", t("days"))
            };
            rows.push(Row::text(format!("{}    {day} · {label}", t("Next payday"))));
        }
        rows.push(Row::toggle(
            2,
            t("Show remaining work time on the island"),
            ctx.on("calendar_work_strip"),
        ));
        rows.push(Row::toggle(
            3,
            t("Remind me at the end of the shift"),
            ctx.on("calendar_work_alert"),
        ));
        rows.push(Row::heading(t("Work schedule")));
        let days = match schedule.pattern {
            Pattern::Five => "Saturday and Sunday off",
            Pattern::Six => "Sunday off",
            Pattern::Alternating => "Alternate Saturdays",
        };
        rows.push(Row::item(10, t("Weekly pattern"), t(days)));
        if schedule.pattern == Pattern::Alternating {
            rows.push(Row::toggle(
                11,
                t("This week includes Saturday"),
                schedule.six_day_week(date),
            ));
        }
        rows.push(Row::item(12, t("Working hours"), schedule.hours()));
        let lunch = schedule
            .lunch
            .map(|(a, b)| format!("{}-{}", schedule::clock(a), schedule::clock(b)))
            .unwrap_or_else(|| t("Disabled").to_owned());
        rows.push(Row::item(13, t("Lunch break"), lunch));
        rows.push(Row::item(14, t("Payday of the month"), schedule.pay.to_string()));
        rows.push(Row::item(
            15,
            t("If payday falls on a day off"),
            t(match schedule.payday {
                Payday::Next => "Next working day",
                Payday::Earlier => "Previous working day",
                Payday::Exact => "Keep original date",
            }),
        ));
        rows.push(Row::buttons([
            (16, t("Calendar marks")),
            (17, t("Reset schedule")),
        ]));
        rows.push(Row::heading(t("Optional estimate")));
        rows.push(Row::item(
            21,
            t("Monthly amount"),
            t(if self.estimate.is_some() {
                "Change for this session"
            } else {
                "Enter for this session"
            }),
        ));
        if let Some(amount) = self.estimate {
            if let Some(value) = schedule.estimate(amount, shift, &self.dates) {
                rows.push(Row::text(format!(
                    "{}   {:.2}",
                    t("Estimated for this shift"),
                    value
                )));
                rows.push(Row::text(t(
                    "Based on scheduled workdays and elapsed working time, excluding lunch.",
                )));
            }
            rows.push(Row::buttons([(22, t("Forget amount"))]));
        }
        rows
    }

    fn work_action(&mut self, ctx: &Context, action: Action) -> Vec<Effect> {
        if matches!(action, Action::Click(1)) {
            return toggle(ctx, WORK);
        }
        if !ctx.on(WORK) {
            return Vec::new();
        }
        let mut s = Schedule::read(&ctx.settings[SCHEDULE]);
        let day = Day::today();
        let mut info = None;
        match action {
            Action::Click(2) => return toggle(ctx, "calendar_work_strip"),
            Action::Click(3) => return toggle(ctx, "calendar_work_alert"),
            Action::Click(10) => {
                s.pattern = match s.pattern {
                    Pattern::Five => Pattern::Six,
                    Pattern::Six => {
                        s.six_week = dates::week(day);
                        Pattern::Alternating
                    }
                    Pattern::Alternating => Pattern::Five,
                };
            }
            Action::Click(11) => s.six_week = dates::week(day) - if s.six_day_week(day) { 1 } else { 0 },
            Action::Click(12) => {
                return vec![Effect::Edit(
                    12,
                    t("Working hours · HH:MM-HH:MM").into(),
                    s.hours(),
                    InputKind::Line,
                )]
            }
            Action::Click(13) => {
                let hours = s
                    .lunch
                    .map(|(a, b)| format!("{}-{}", schedule::clock(a), schedule::clock(b)))
                    .unwrap_or_default();
                return vec![Effect::Edit(
                    13,
                    t("Lunch hours · leave blank to disable").into(),
                    hours,
                    InputKind::Line,
                )];
            }
            Action::Click(14) => {
                return vec![Effect::Edit(
                    14,
                    t("Payday of the month").into(),
                    s.pay.to_string(),
                    InputKind::Line,
                )]
            }
            Action::Click(15) => {
                s.payday = match s.payday {
                    Payday::Next => Payday::Earlier,
                    Payday::Earlier => Payday::Exact,
                    Payday::Exact => Payday::Next,
                }
            }
            Action::Click(16) => return vec![Effect::Open(Page::Calendar)],
            Action::Click(17) => {
                return vec![Effect::Confirm(
                    17,
                    t("Restore the default working hours and payday?").into(),
                )]
            }
            Action::Confirmed(17) => {
                s = Schedule::default();
                self.estimate = None;
            }
            Action::Edited(12, value) => {
                let Some((start, end)) = schedule::parse_range(&value) else {
                    return vec![Effect::Toast(t("Use a range such as 09:00-18:00").into())];
                };
                s.start = start;
                s.end = end;
                if let Some((a, b)) = s.lunch {
                    let lunch =
                        schedule::parse_range(&format!("{}-{}", schedule::clock(a), schedule::clock(b)))
                            .and_then(|r| s.valid_lunch(r));
                    if lunch.is_none() {
                        info = Some("Lunch disabled outside the new working hours");
                    }
                    s.lunch = lunch;
                }
            }
            Action::Edited(13, value) => {
                s.lunch = if value.trim().is_empty() {
                    None
                } else {
                    let Some(pair) = schedule::parse_range(&value).and_then(|r| s.valid_lunch(r)) else {
                        return vec![Effect::Toast(t("Lunch must fit inside working hours").into())];
                    };
                    Some(pair)
                };
            }
            Action::Edited(14, value) => {
                let Some(pay) = value.trim().parse::<u32>().ok().filter(|n| (1..=31).contains(n)) else {
                    return vec![Effect::Toast(t("Use a day from 1 to 31").into())];
                };
                s.pay = pay;
            }
            Action::Click(21) => {
                return vec![Effect::Edit(
                    21,
                    t("Monthly amount · not saved").into(),
                    String::new(),
                    InputKind::Secret,
                )]
            }
            Action::Edited(21, value) => {
                let amount = value
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite() && *n > 0. && *n <= 1e12);
                if amount.is_none() {
                    return vec![Effect::Toast(t("Enter a positive amount").into())];
                }
                self.estimate = amount;
                return vec![Effect::Refresh];
            }
            Action::Click(22) => {
                self.estimate = None;
                return vec![Effect::Refresh];
            }
            _ => return vec![],
        }
        let mut effects = vec![Effect::Set(SCHEDULE.into(), s.value())];
        if let Some(message) = info {
            effects.push(Effect::Toast(t(message).into()));
        }
        effects
    }
}

impl Module for Calendar {
    fn poll(&mut self, ctx: &Context<'_>) -> Vec<Effect> {
        if !ctx.enabled {
            if self.last_second.is_some() {
                self.shutdown();
            }
            return vec![];
        }
        let mut effects = Vec::new();
        let marks_changed = self.sync_dates(ctx);
        effects.extend(self.clock.poll(ctx));
        effects.extend(self.forecast.poll(ctx));
        let now = local();
        if marks_changed || self.last_second != Some(now) {
            let prior = self.last_second.replace(now);
            if ctx.page == Some(Page::Countdown) && ctx.on(WORK)
                || marks_changed && ctx.page == Some(Page::Calendar)
                || prior.map(|p| p.0) != Some(now.0) && matches!(ctx.page, Some(Page::Calendar | Page::Tasks))
            {
                effects.push(Effect::Refresh);
            }
            if ctx.on(WORK) {
                let rules = Schedule::read(&ctx.settings[SCHEDULE]);
                let shift = rules.shift(now.0, now.1, &self.dates);
                if let Some((d, sec, left)) = self.last_work.take() {
                    let elapsed =
                        (dates::serial(now.0) - dates::serial(d)) as i64 * 86400 + now.1 as i64 - sec as i64;
                    if left > 0
                        && (left as i64..=left as i64 + 120).contains(&elapsed)
                        && !matches!(shift.state, State::Working | State::Lunch)
                        && ctx.on("calendar_work_alert")
                        && !ctx.quiet
                        && !marks_changed
                    {
                        effects.push(Effect::Toast(t("Your shift has ended").into()));
                    }
                }
                if shift.stay > 0 {
                    self.last_work = Some((now.0, now.1, shift.stay));
                }
            }
        }
        if !ctx.on(WORK) {
            self.last_work = None;
            self.estimate = None;
        }
        effects
    }
    fn activities(&self, ctx: &Context<'_>) -> Vec<Activity> {
        if !ctx.enabled {
            return Vec::new();
        }
        let mut out = Vec::new();
        if ctx.on(WORK) && ctx.on("calendar_work_strip") {
            let (day, sec) = local();
            let shift = Schedule::read(&ctx.settings[SCHEDULE]).shift(day, sec, &self.dates);
            if matches!(shift.state, State::Working | State::Lunch) {
                out.push(Activity::new(
                    Page::Countdown,
                    15,
                    format!("{} {}", shift.label(), schedule::duration(shift.to_event)),
                    1,
                ));
            }
        }
        if let Some(a) = self.forecast.activity(ctx) {
            out.push(a);
        }
        if let Some(a) = self.clock.activity(ctx) {
            out.push(a);
        }
        out
    }
    fn rows(&self, ctx: &Context<'_>, page: Page) -> Vec<Row> {
        if !ctx.enabled {
            return Vec::new();
        }
        match page {
            Page::CurrentWeather | Page::Weather => {
                // 灵动岛只展示实况。完整工具中的时区选择器仍独占子页。
                let mut clocks = Vec::new();
                if page == Page::Weather && self.clock.rows(ctx, &mut clocks) {
                    return clocks;
                }
                let mut rows = Vec::new();
                self.forecast.rows(ctx, page, &mut rows);
                rows.extend(clocks);
                rows
            }
            Page::Calendar => self.month_rows(ctx),
            Page::Countdown => self.work_rows(ctx),
            _ => vec![],
        }
    }
    fn act(&mut self, ctx: &Context<'_>, page: Page, action: Action) -> Vec<Effect> {
        if !ctx.enabled {
            return Vec::new();
        }
        match page {
            Page::Weather if clock::handles(&action) => self.clock.act(ctx, action),
            Page::CurrentWeather | Page::Weather => self.forecast.act(ctx, action),
            Page::Calendar => self.month_action(ctx, action),
            Page::Countdown => self.work_action(ctx, action),
            _ => vec![],
        }
    }
    fn back(&mut self, _ctx: &Context<'_>, page: Page) -> Option<Vec<Effect>> {
        (page == Page::Weather && self.clock.back()).then(|| vec![Effect::PopScroll])
    }

    fn leaving(&mut self, page: Page) {
        if page == Page::Weather {
            self.clock.close_picker();
        }
    }
    fn shutdown(&mut self) {
        SHARED.with(|v| *v.borrow_mut() = None);
        self.forecast.clear();
        *self = Self::default();
    }
}

#[cfg(test)]
mod navigation_tests {
    use super::*;

    #[test]
    fn calendar_tasks_carry_the_selected_day_even_after_month_navigation() {
        let settings = json!({});
        let ctx = Context {
            host: 0,
            window: 0,
            page: Some(Page::Calendar),
            settings: &settings,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        };
        let mut cal = Calendar::default();
        cal.month_action(&ctx, Action::Click(dates::encode(Day(2028, 1, 31))));
        cal.month_action(&ctx, Action::Click(5));
        let result = cal.month_action(&ctx, Action::Click(16));
        assert!(matches!(result.as_slice(), [Effect::OpenTasksOn(date)] if date == "2028-02-29"));
    }
}
