//! One explicit opt-in, one local store. Persist measurement time, percentage
//! and AC status only. UTC avoids DST and time zone gaps in the last 24 hours.
use super::{t, Context, Row};
use crate::island::tools::{Record, Store};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const PREF: &str = "system_battery_history";
const DAY: u64 = 24 * 60;
const STEP: u64 = 5;

#[derive(Clone, Default)]
struct Samples(Vec<(u64, u8, bool)>);

impl Record for Samples {
    const NAME: &'static str = "battery-history-v1.json";
    const LIMIT: usize = 64 * 1024;

    fn encode(&self) -> Option<Vec<u8>> {
        serde_json::to_vec(&self.0).ok()
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > Self::LIMIT {
            return None;
        }
        let points = Self(serde_json::from_slice(bytes).ok()?);
        if points.0.len() > DAY as usize + 1
            || points.0.iter().any(|&(_, n, _)| n > 100)
            || points.0.windows(2).any(|ab| ab[0].0 >= ab[1].0)
        {
            return None;
        }
        Some(points)
    }
}

impl Samples {
    fn sample(&mut self, now: u64, reading: Option<(u8, bool)>) -> bool {
        let len = self.0.len();
        // If the wall clock was corrected, future samples are not present data.
        self.0.retain(|&(at, _, _)| at <= now && now - at <= DAY);
        let trimmed = self.0.len() != len;
        let Some((level, ac)) = reading.filter(|&(level, _)| level <= 100) else {
            return trimmed;
        };
        if let Some(last) = self.0.last_mut() {
            if last.2 == ac && now - last.0 < STEP {
                return trimmed;
            }
            if last.0 == now {
                *last = (now, level, ac);
                return true;
            }
        }
        // Never interpolate missing samples while the computer was asleep.
        self.0.push((now, level, ac));
        true
    }

    fn chart(&self, now: u64) -> Vec<(u16, u8, bool)> {
        self.0
            .iter()
            .filter_map(|&(at, percent, ac)| {
                let age = now.checked_sub(at)?;
                (age <= DAY).then_some((age as u16, percent, ac))
            })
            .collect()
    }
}

#[derive(Default)]
pub(super) struct History {
    store: Option<Store<Samples>>,
    minute: Option<u64>,
    reading: Option<(u8, bool)>,
}

impl History {
    pub(super) fn poll(&mut self, ctx: &Context<'_>, reading: Option<(u8, bool)>) -> bool {
        let enabled = ctx.on(PREF) && ctx.on("devices");
        if enabled && self.store.is_none() {
            let mut store = Store::default();
            store.start(ctx.host);
            self.store = Some(store);
        }
        let Some(store) = &mut self.store else {
            return false;
        };
        let changed = store.poll();
        if !store.ready || store.failed {
            return changed;
        }
        if !enabled {
            // A user-confirmed opt-out, only after the host committed the new
            // preference. Revoking device access or exiting simply drops us.
            if !store.data.0.is_empty() {
                store.data.0.clear();
                store.changed();
            } else if !store.saving() {
                *self = Self::default();
            }
            return true;
        }
        let Ok(elapsed) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return changed;
        };
        let now = elapsed.as_secs() / 60;
        if !changed && self.minute == Some(now) && self.reading == reading {
            return false;
        }
        self.minute = Some(now);
        self.reading = reading;
        if store.data.sample(now, reading) {
            store.changed();
        }
        true
    }

    pub(super) fn retry(&mut self, host: isize) {
        if let Some(store) = self.store.as_mut().filter(|s| s.failed) {
            store.retry(host);
        }
    }

    pub(super) fn rows(&self, enabled: bool, rows: &mut Vec<Row>) {
        if self.store.as_ref().is_some_and(|s| s.failed) {
            rows.push(Row::text(t("Battery history unavailable. Refresh to retry.")));
            return;
        }
        if !enabled {
            return;
        }
        let Some((store, now)) = self.store.as_ref().filter(|s| s.ready).zip(self.minute) else {
            rows.push(Row::text(t("Working…")));
            return;
        };
        let chart = store.data.chart(now);
        if chart.is_empty() {
            rows.push(Row::text(t("No computer battery reading available")));
        } else {
            rows.push(Row::BatteryHistory(chart));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_readings_are_recorded_and_ac_changes_are_immediate() {
        let mut history = Samples::default();
        assert!(!history.sample(0, None));
        assert!(!history.sample(0, Some((255, false))));
        assert!(history.sample(1, Some((90, false))));
        assert!(!history.sample(4, Some((88, false))));
        assert!(history.sample(6, Some((87, false))));
        assert!(history.sample(7, Some((86, true))));
        assert!(history.sample(7, Some((86, false))));
        assert!(!history.sample(130, None));
        assert!(history.sample(131, Some((40, true))));
        assert_eq!(
            history.chart(131),
            vec![
                (130, 90, false),
                (125, 87, false),
                (124, 86, false),
                (0, 40, true),
            ]
        );
    }

    #[test]
    fn history_expires_without_a_new_reading_and_corrects_clock_rollbacks() {
        let mut history = Samples(vec![
            (1, 91, true),
            (5, 80, false),
            (500, 15, false),
            (2000, 50, true),
        ]);
        assert!(history.sample(DAY + 5, None));
        assert_eq!(history.chart(DAY + 5), vec![(1440, 80, false), (945, 15, false)]);
        assert!(history.sample(6, Some((87, true))));
        assert_eq!(history.0, vec![(5, 80, false), (6, 87, true)]);
        assert!(history.sample(DAY + 7, None));
        assert!(history.0.is_empty());
    }

    #[test]
    fn record_is_bounded_and_rejects_extra_fields_bad_levels_or_duplicate_times() {
        let data = Samples(vec![(10, 100, true), (15, 0, false)]);
        let encoded = data.encode().unwrap();
        assert_eq!(encoded, b"[[10,100,true],[15,0,false]]");
        assert_eq!(Samples::decode(&encoded).unwrap().0, data.0);
        for bad in [
            "[[2,101,false]]",
            "[[4,20,true],[4,10,true]]",
            "[[1,9,true,0]]",
            "[[3,5,false],[2,4,true]]",
        ] {
            assert!(Samples::decode(bad.as_bytes()).is_none());
        }
        let many = Samples((0..DAY + 2).map(|at| (at, 72, false)).collect());
        assert!(Samples::decode(&many.encode().unwrap()).is_none());
        assert!(Samples::decode(&vec![b' '; Samples::LIMIT + 1]).is_none());
    }
}
