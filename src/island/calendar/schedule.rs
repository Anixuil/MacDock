//! Work intervals are local wall-clock times. An overnight shift belongs to
//! its start day. Lunch is excluded from paid time, not from time until home.
use super::dates::{self, Dates, Kind};
use crate::{i18n::t, island::tools::Day};
use serde_json::{json, Value};

const DAY: u32 = 86400;
const HOUR: u32 = 3600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pattern {
    Five,
    Six,
    Alternating,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Payday {
    Next,
    Earlier,
    Exact,
}

#[derive(Clone, Debug)]
pub(super) struct Schedule {
    pub start: u32,
    pub end: u32,
    pub lunch: Option<(u32, u32)>,
    pub pattern: Pattern,
    pub six_week: i32,
    pub pay: u32,
    pub payday: Payday,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Before,
    Working,
    Lunch,
    After,
    Off,
}
#[derive(Debug, Clone, Copy)]
pub(super) struct Shift {
    pub day: Day,
    pub state: State,
    pub elapsed: u32,
    pub stay: u32,
    pub to_event: u32,
}
impl Shift {
    pub fn label(self) -> &'static str {
        t(match self.state {
            State::Before => "Starts in",
            State::Working => "Off work in",
            State::Lunch => "Lunch ends in",
            State::After => "Finished for today",
            State::Off => "Day off",
        })
    }
}

pub(super) fn clock(v: u32) -> String {
    let v = v % DAY;
    format!("{:02}:{:02}", v / HOUR, v % HOUR / 60)
}
pub(super) fn duration(v: u32) -> String {
    format!("{:02}:{:02}:{:02}", v / HOUR, v % HOUR / 60, v % 60)
}
fn parse_hour(s: &str) -> Option<u32> {
    let (h, m) = s.trim().split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 || !h.bytes().chain(m.bytes()).all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let h = h.parse::<u32>().ok()?;
    let m = m.parse::<u32>().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    Some(h * HOUR + m * 60)
}
pub(super) fn parse_range(s: &str) -> Option<(u32, u32)> {
    let line = s.trim().replace('：', ":").replace(['–', '—', '~', '～'], "-");
    let (from, to) = line.split_once('-')?;
    let start = parse_hour(from)?;
    let mut end = if to.trim() == "24:00" { 0 } else { parse_hour(to)? };
    if start == end {
        return None;
    }
    if end < start {
        end += DAY;
    }
    Some((start, end))
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            start: 9 * HOUR,
            end: 18 * HOUR,
            lunch: Some((12 * HOUR, 13 * HOUR)),
            pattern: Pattern::Five,
            six_week: 0,
            pay: 10,
            payday: Payday::Next,
        }
    }
}

impl Schedule {
    pub fn read(v: &Value) -> Self {
        let mut result = Self::default();
        if let Some((start, end)) = v["shift"].as_str().and_then(parse_range) {
            result.start = start;
            result.end = end;
        }
        result.lunch = match v.get("lunch") {
            Some(s) => s
                .as_str()
                .and_then(parse_range)
                .and_then(|r| result.valid_lunch(r)),
            None => result.lunch.and_then(|r| result.valid_lunch(r)),
        };
        result.pattern = match v["days"].as_str() {
            Some("six") => Pattern::Six,
            Some("alternate") => Pattern::Alternating,
            _ => Pattern::Five,
        };
        result.six_week = v["anchor"]
            .as_i64()
            .filter(|n| *n >= 0 && *n < 600_000)
            .unwrap_or(0) as i32;
        result.pay = v["pay"].as_u64().unwrap_or(10).clamp(1, 31) as u32;
        result.payday = match v["move"].as_str() {
            Some("prior") => Payday::Earlier,
            Some("same") => Payday::Exact,
            _ => Payday::Next,
        };
        result
    }

    pub fn value(&self) -> Value {
        json!({"shift":self.hours(),"lunch":self.lunch.map(|(a,b)|format!("{}-{}",clock(a),clock(b))),
            "days":match self.pattern{Pattern::Five=>"five",Pattern::Six=>"six",Pattern::Alternating=>"alternate"},
            "anchor":self.six_week,"pay":self.pay,
            "move":match self.payday{Payday::Earlier=>"prior",Payday::Exact=>"same",Payday::Next=>"next"}})
    }
    pub fn hours(&self) -> String {
        format!("{}-{}", clock(self.start), clock(self.end))
    }
    pub fn valid_lunch(&self, pair: (u32, u32)) -> Option<(u32, u32)> {
        let (mut a, mut b) = pair;
        if a < self.start {
            a += DAY;
            b += DAY;
        }
        (a >= self.start && a < b && b <= self.end && b - a < self.end - self.start).then_some((a, b))
    }
    pub fn six_day_week(&self, day: Day) -> bool {
        (dates::week(day) - self.six_week).rem_euclid(2) == 0
    }
    pub fn working(&self, day: Day, dates: &Dates) -> bool {
        match dates.kind(day) {
            Some(Kind::Work) => true,
            Some(Kind::Off) => false,
            _ => match dates::weekday(day) {
                6 => false,
                5 => {
                    self.pattern == Pattern::Six
                        || (self.pattern == Pattern::Alternating && self.six_day_week(day))
                }
                _ => true,
            },
        }
    }
    pub fn monthly_days(&self, d: Day, dates: &Dates) -> u32 {
        (1..=d.days_in_month())
            .filter(|&day| self.working(Day(d.0, d.1, day), dates))
            .count() as u32
    }
    fn net_total(&self) -> u32 {
        self.end - self.start - self.lunch.map_or(0, |(a, b)| b - a)
    }
    pub fn progress(&self, shift: Shift) -> f32 {
        shift.elapsed as f32 / self.net_total() as f32
    }

    pub fn shift(&self, today: Day, seconds: u32, dates: &Dates) -> Shift {
        let prior = today.step(false);
        let (day, now) = if self.end > DAY && seconds < self.end - DAY && self.working(prior, dates) {
            (prior, seconds + DAY)
        } else {
            (today, seconds)
        };
        let mut status = Shift {
            day,
            state: State::Off,
            elapsed: 0,
            stay: 0,
            to_event: 0,
        };
        if !self.working(day, dates) {
            return status;
        }
        if now < self.start {
            status.state = State::Before;
            status.to_event = self.start - now;
            return status;
        }
        if now >= self.end {
            status.state = State::After;
            status.elapsed = self.net_total();
            return status;
        }
        status.stay = self.end - now;
        status.to_event = status.stay;
        status.state = State::Working;
        status.elapsed = now - self.start;
        if let Some((from, to)) = self.lunch {
            status.elapsed -= now.min(to).saturating_sub(from);
            if (from..to).contains(&now) {
                status.state = State::Lunch;
                status.to_event = to - now;
            }
        }
        status
    }

    pub fn next_shift(&self, today: Day, dates: &Dates) -> Option<Day> {
        let mut day = today;
        for _ in 0..366 {
            let next = day.step(true);
            if day == next {
                return None;
            }
            day = next;
            if self.working(day, dates) {
                return Some(day);
            }
        }
        None
    }

    /// Include the previous nominal month: its last payday may have been
    /// pushed into this one. Clamp the requested day before rolling it.
    pub fn next_payday(&self, today: Day, dates: &Dates) -> Option<Day> {
        (-1..=3)
            .filter_map(|offset| {
                let month = today.month(offset);
                let mut day = Day(month.0, month.1, self.pay.min(month.days_in_month()));
                if self.payday != Payday::Exact {
                    for _ in 0..=62 {
                        if self.working(day, dates) {
                            break;
                        }
                        let next = day.step(self.payday == Payday::Next);
                        if day == next {
                            return None;
                        }
                        day = next;
                    }
                    if !self.working(day, dates) {
                        return None;
                    }
                }
                (day >= today).then_some(day)
            })
            .min()
    }

    pub fn estimate(&self, monthly: f64, shift: Shift, dates: &Dates) -> Option<f64> {
        let planned = self.monthly_days(shift.day, dates);
        if planned == 0 || !monthly.is_finite() || monthly <= 0. {
            return None;
        }
        Some(monthly / planned as f64 * shift.elapsed as f64 / self.net_total() as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_suspends_progress_during_lunch_and_keeps_wall_clock_countdown() {
        let pattern = Schedule::default();
        let dates = Dates::default();
        let today = Day(2026, 12, 28);
        let lunch = pattern.shift(today, 12 * 3600 + 900, &dates);
        assert_eq!(lunch.state, State::Lunch);
        assert_eq!((lunch.elapsed, lunch.to_event, lunch.stay), (10800, 2700, 20700));
        assert_eq!(pattern.shift(today, 13 * HOUR, &dates).elapsed, lunch.elapsed);
        assert_eq!(pattern.progress(pattern.shift(today, 18 * HOUR, &dates)), 1.);
        let full = pattern.estimate(2100., lunch, &dates).unwrap();
        assert!((full - 2100. / 23. * 3. / 8.).abs() < 1e-8);
    }

    #[test]
    fn alternating_saturdays_have_a_persistent_anchor_and_manual_exceptions() {
        let d = Day(2026, 12, 26);
        let next = Day(2027, 1, 2);
        let alt = Schedule {
            pattern: Pattern::Alternating,
            six_week: dates::week(d),
            ..Schedule::default()
        };
        assert!(alt.working(d, &Dates::default()));
        assert!(!alt.working(next, &Dates::default()));
        assert_eq!(
            alt.working(next, &Dates::default()),
            Schedule::read(&alt.value()).working(next, &Dates::default())
        );
        let marks = Dates::load(
            true,
            true,
            &json!({"2026-12-26":{"kind":"off"},"2027-01-02":{"kind":"work"}}),
        );
        assert!(!alt.working(d, &marks));
        assert!(alt.working(next, &marks));
    }

    #[test]
    fn monthly_payday_rolls_across_short_month_and_overrides() {
        let s = Schedule {
            pay: 31,
            ..Schedule::default()
        };
        assert_eq!(
            s.next_payday(Day(2026, 3, 1), &Dates::default()),
            Some(Day(2026, 3, 2))
        );
        let dates = Dates::load(true, false, &json!({"2026-03-02":{"kind":"off"}}));
        assert_eq!(s.next_payday(Day(2026, 2, 28), &dates), Some(Day(2026, 3, 3)));
        let early = Schedule {
            payday: Payday::Earlier,
            ..s
        };
        assert_eq!(early.next_payday(Day(2026, 2, 1), &dates), Some(Day(2026, 2, 27)));
    }

    #[test]
    fn cross_midnight_preserves_the_friday_shift_on_saturday() {
        let s = Schedule::read(&json!({"shift":"22:00-06:00","lunch":"01:00-01:30"}));
        let result = s.shift(Day(2026, 12, 26), HOUR + 1200, &Dates::default());
        assert_eq!(result.day, Day(2026, 12, 25));
        assert_eq!(result.state, State::Lunch);
        assert_eq!(result.elapsed, 3 * HOUR);
        assert_eq!(s.value()["lunch"], "01:00-01:30");
        assert!(parse_range("09:00–24:00").is_some());
        assert!(parse_range("6:7-12:00").is_none());
        assert!(parse_range("24:00-12:00").is_none());
        assert!(parse_range("09:00-09:00").is_none());
    }
}
