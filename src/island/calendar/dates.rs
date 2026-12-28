//! Public calendars are opt-in. A user's exception takes precedence over
//! published dates, which in turn take precedence over the regular week.
use crate::{i18n::t, island::tools::Day};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Kind {
    Work,
    Off,
    Note,
}
impl Kind {
    pub fn title(self) -> &'static str {
        t(match self {
            Self::Work => "Working day",
            Self::Off => "Day off",
            Self::Note => "Date note",
        })
    }
}

#[derive(Clone, Debug)]
pub(super) struct Mark {
    pub kind: Kind,
    pub note: String,
}

#[derive(Clone, Default)]
pub(super) struct Dates {
    pub enabled: bool,
    pub china: bool,
    pub marks: BTreeMap<Day, Mark>,
}

impl Dates {
    pub fn load(enabled: bool, china: bool, raw: &Value) -> Self {
        let mut result = Self {
            enabled,
            china,
            marks: BTreeMap::new(),
        };
        if !enabled {
            return result;
        }
        if let Some(map) = raw.as_object() {
            for (date, entry) in map.iter().take(4096) {
                let Some(valid) = Day::parse(date) else {
                    continue;
                };
                let kind = match entry["kind"].as_str() {
                    Some("off") => Kind::Off,
                    Some("work") => Kind::Work,
                    _ => Kind::Note,
                };
                let note = entry["note"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(80)
                    .collect::<String>();
                if kind != Kind::Note || !note.trim().is_empty() {
                    result.marks.insert(valid, Mark { kind, note });
                }
            }
        }
        result
    }

    pub fn kind(&self, d: Day) -> Option<Kind> {
        if !self.enabled {
            return None;
        }
        if let Some(m) = self.marks.get(&d) {
            if m.kind != Kind::Note {
                return Some(m.kind);
            }
        }
        self.china.then(|| published(d)).flatten().map(|p| p.0)
    }

    pub fn label(&self, d: Day) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let default = if self.china {
            published(d).map(|(_, key)| t(key))
        } else {
            None
        };
        if let Some(m) = self.marks.get(&d) {
            let name = if m.kind != Kind::Note {
                Some(m.kind.title())
            } else {
                default
            };
            return match (name, m.note.is_empty()) {
                (Some(s), false) => Some(format!("{s} · {}", m.note)),
                (Some(s), true) => Some(s.to_owned()),
                (None, _) => Some(m.note.clone()),
            };
        }
        default.map(str::to_string)
    }
}

/// State Council holiday notices for mainland China. No extrapolation to
/// another year. Include both the days off and the replacement working days.
/// 2025 https://www.forestry.gov.cn/c/www/szxx/594663.jhtml
/// 2026 https://www.beijing.gov.cn/zhengce/zhengcefagui/202511/t20251104_4258873.html
/// 2027 https://chinajob.mohrss.gov.cn/c/2026-11-09/635850.shtml
fn published(d: Day) -> Option<(Kind, &'static str)> {
    if !(1..=12).contains(&d.1) || d.2 == 0 || d.2 > d.days_in_month() {
        return None;
    }
    let label = match (d.0, d.1 * 100 + d.2) {
        (2025, 126 | 208 | 427 | 928 | 1011)
        | (2026, 104 | 214 | 228 | 509 | 920 | 1010)
        | (2027, 131 | 214 | 508 | 926 | 1009) => return Some((Kind::Work, "Make-up workday")),
        (2025, 101) | (2026 | 2027, 101..=103) => "New Year's Day",
        (2025, 128..=204) | (2026, 215..=223) | (2027, 205..=213) => "Spring Festival",
        (2025 | 2026, 404..=406) | (2027, 403..=405) => "Qingming Festival",
        (2025..=2027, 501..=505) => "Labour Day",
        (2025, 531..=602) | (2026, 619..=621) | (2027, 609) => "Dragon Boat Festival",
        (2025, 1001..=1008) => "National Day and Mid-Autumn Festival",
        (2026, 925..=927) | (2027, 915) => "Mid-Autumn Festival",
        (2026 | 2027, 1001..=1007) => "National Day",
        _ => return None,
    };
    Some((Kind::Off, label))
}

pub(super) fn weekday(day: Day) -> usize {
    (day.first_weekday() + day.2 as usize - 1) % 7
}

/// Gregorian serial day. Used for week parity and cross-date labels.
pub(super) fn serial(day: Day) -> i32 {
    let y = day.0 - 1;
    y * 365 + y / 4 - y / 100
        + y / 400
        + (1..day.1)
            .map(|m| Day(day.0, m, 1).days_in_month() as i32)
            .sum::<i32>()
        + day.2 as i32
}

pub(super) fn week(day: Day) -> i32 {
    (serial(day) - 1).div_euclid(7)
}

pub(super) fn encode(day: Day) -> u32 {
    0x1000000 | ((day.0 as u32 - 1970) << 9) | (day.1 << 5) | day.2
}
pub(super) fn decode(id: u32) -> Option<Day> {
    if id & 0xff00_0000 != 0x1000000 {
        return None;
    }
    let date = Day(1970 + ((id & 0xffffff) >> 9) as i32, (id >> 5) & 15, id & 31);
    (date.0 <= 9999 && (1..=12).contains(&date.1) && date.2 > 0 && date.2 <= date.days_in_month())
        .then_some(date)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn published_years_work_overrides_and_cross_month_dates() {
        for (y, total_off, working) in [(2025, 28, 5), (2026, 33, 6), (2027, 29, 5)] {
            let mut days = Vec::new();
            for m in 1..=12 {
                for d in 1..=Day(y, m, 1).days_in_month() {
                    days.push(Day(y, m, d));
                }
            }
            assert_eq!(
                days.iter()
                    .filter(|&&d| published(d).map(|p| p.0) == Some(Kind::Off))
                    .count(),
                total_off
            );
            assert_eq!(
                days.iter()
                    .filter(|&&d| published(d).map(|p| p.0) == Some(Kind::Work))
                    .count(),
                working
            );
        }
        assert_eq!(published(Day(2025, 2, 4)), Some((Kind::Off, "Spring Festival")));
        assert_eq!(published(Day(2026, 1, 4)), Some((Kind::Work, "Make-up workday")));
        assert_eq!(published(Day(2027, 2, 14)), Some((Kind::Work, "Make-up workday")));
        assert_eq!(published(Day(2028, 2, 5)), None);
        assert_eq!(published(Day(2025, 1, 36)), None);
    }

    #[test]
    fn manual_days_override_but_notes_do_not_change_the_schedule() {
        let dates = Dates::load(
            true,
            true,
            &json!({
                "2026-01-04":{"kind":"off","note":"Leave"},
                "2026-01-01":{"kind":"note","note":"Travel"},
                "2027-02-29":{"kind":"work"}
            }),
        );
        assert_eq!(dates.kind(Day(2026, 1, 4)), Some(Kind::Off));
        assert_eq!(dates.kind(Day(2026, 1, 1)), Some(Kind::Off));
        assert_eq!(dates.marks.len(), 2);
        assert!(Dates::load(false, true, &json!({}))
            .kind(Day(2026, 1, 4))
            .is_none());
    }

    #[test]
    fn day_ids_cover_leap_and_month_boundaries() {
        for d in [Day(1970, 1, 1), Day(2024, 2, 29), Day(9999, 12, 31)] {
            assert_eq!(decode(encode(d)), Some(d));
        }
        assert_eq!(serial(Day(2024, 3, 1)) - serial(Day(2024, 2, 28)), 2);
        assert_eq!(weekday(Day(2026, 1, 4)), 6);
        assert_eq!(week(Day(2026, 1, 4)) + 1, week(Day(2026, 1, 5)));
    }
}
