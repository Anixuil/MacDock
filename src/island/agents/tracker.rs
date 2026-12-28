//! Merge independently arriving local records and trusted hook events on the
//! frame thread. Only transition *after* a baseline can trigger a popup.
use super::super::api::{Context, Effect};
use super::approvals::Signal;
use super::model::{fresh_id, Key, Phase, Session, Source, SESSION_AGE};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub(super) struct Item {
    pub id: u32,
    pub row: Session,
    pub front: bool,
}

/// Persist opaque UI markers, never a path, title, prompt or answer. These
/// are presentation hints; they are never used to authorize an action.
fn marker(row: &Session, include_phase: bool) -> u64 {
    let mut hash = DefaultHasher::new();
    row.key.hash(&mut hash);
    row.turn.hash(&mut hash);
    if include_phase {
        row.phase.hash(&mut hash);
        if row.phase == Phase::Waiting {
            row.updated.hash(&mut hash);
        }
    }
    hash.finish()
}

#[derive(Default)]
struct History {
    seen: VecDeque<u64>,
    hidden: VecDeque<u64>,
    dirty: bool,
    loaded: bool,
}

impl History {
    fn read(&mut self, json: &Value) {
        if self.loaded {
            return;
        }
        let load = |name: &str| {
            json[name]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_u64)
                .take(300)
                .collect::<VecDeque<_>>()
        };
        self.seen = load("seen");
        self.hidden = load("hidden");
        self.loaded = true;
    }

    fn remember(&mut self, mark: u64, hidden: bool) {
        let values = if hidden { &mut self.hidden } else { &mut self.seen };
        if values.contains(&mark) {
            return;
        }
        values.push_front(mark);
        values.truncate(300);
        self.dirty = true;
    }

    fn save(&mut self) -> Option<Effect> {
        if !std::mem::take(&mut self.dirty) {
            return None;
        }
        Some(Effect::Set(
            "agent_markers".into(),
            json!({"seen":self.seen,"hidden":self.hidden}),
        ))
    }
}

#[derive(Clone)]
struct Pending {
    token: u32,
    phase: Phase,
    due: Instant,
}

#[derive(Default)]
pub(super) struct Tracker {
    rows: BTreeMap<Key, Item>,
    history: History,
    active_sources: BTreeSet<Source>,
    live: BTreeMap<Key, Signal>,
    pending: BTreeMap<Key, Pending>,
    last_wait: BTreeMap<Key, Instant>,
    pub undo: Option<(u64, Instant)>,
}

impl Tracker {
    pub(super) fn read(&mut self, ctx: &Context<'_>) {
        self.history.read(&ctx.settings["agent_markers"]);
    }

    pub(super) fn save(&mut self) -> Option<Effect> {
        self.history.save()
    }

    pub(super) fn row(&self, id: u32) -> Option<&Item> {
        self.rows.values().find(|item| item.id == id)
    }

    pub(super) fn by_key(&self, key: &Key) -> Option<&Item> {
        self.rows.get(key)
    }

    pub(super) fn unseen(&self, row: &Session) -> bool {
        !self.history.seen.contains(&marker(row, true)) && !self.archived(row)
    }

    pub(super) fn archived(&self, row: &Session) -> bool {
        self.history.hidden.contains(&marker(row, false))
    }

    pub(super) fn visible(&self) -> impl Iterator<Item = &Item> {
        self.rows.values().filter(|item| !self.archived(&item.row))
    }

    pub(super) fn mark_seen(&mut self, id: u32) {
        if let Some(item) = self.row(id) {
            let key = item.row.key.clone();
            self.history.remember(marker(&item.row, true), false);
            self.pending.remove(&key);
        }
    }

    pub(super) fn archive(&mut self, id: u32, now: Instant) {
        if let Some(item) = self.row(id) {
            let tag = marker(&item.row, false);
            let key = item.row.key.clone();
            self.history.remember(tag, true);
            self.pending.remove(&key);
            self.undo = Some((tag, now + Duration::from_secs(5)));
        }
    }

    pub(super) fn undo(&mut self, now: Instant) {
        if let Some((tag, _)) = self.undo.take().filter(|(_, expiry)| now < *expiry) {
            self.history.hidden.retain(|v| *v != tag);
            self.history.dirty = true;
        }
    }

    pub(super) fn filter(&mut self, selected: &BTreeSet<Source>) {
        self.rows.retain(|k, _| selected.contains(&k.source));
        self.live.retain(|k, _| selected.contains(&k.source));
        self.pending.retain(|k, _| selected.contains(&k.source));
        self.last_wait.retain(|k, _| selected.contains(&k.source));
        self.active_sources.retain(|s| selected.contains(s));
    }

    fn update(&mut self, row: Session, front: bool, now: Instant, alert: bool) {
        let old = self.rows.get(&row.key);
        let new_turn = old.is_none_or(|item| item.row.turn != row.turn);
        let changed = new_turn || old.is_none_or(|item| item.row.phase != row.phase);
        let id = if new_turn {
            fresh_id()
        } else {
            old.map(|item| item.id).unwrap_or_else(fresh_id)
        };
        if changed || front {
            self.pending.remove(&row.key);
        }
        if front
            && matches!(
                row.phase,
                Phase::Waiting | Phase::Done | Phase::Failed | Phase::Ready
            )
        {
            self.history.remember(marker(&row, true), false);
        }
        if changed && alert && !front && self.unseen(&row) {
            let delay = match row.phase {
                Phase::Waiting => Some(3),
                Phase::Done | Phase::Ready if row.user_turn => Some(6),
                Phase::Failed if row.user_turn => Some(0),
                _ => None,
            };
            if let Some(delay) = delay {
                self.pending.insert(
                    row.key.clone(),
                    Pending {
                        token: id,
                        phase: row.phase,
                        due: now + Duration::from_secs(delay),
                    },
                );
            }
        }
        self.rows.insert(row.key.clone(), Item { id, row, front });
    }

    pub(super) fn signal(&mut self, signal: Signal, now: Instant, front: bool, alert: bool) {
        let mut row = self
            .rows
            .get(&signal.key)
            .map(|v| v.row.clone())
            .unwrap_or_else(|| Session::new(signal.key.clone()));
        if !signal.project.is_empty() {
            row.project = signal.project.clone();
        }
        if signal.pid.is_some() {
            row.pid = signal.pid;
        }
        if signal.event == "UserPromptSubmit" {
            row.begin(
                (!signal.turn.is_empty()).then_some(signal.turn.as_str()),
                signal.received,
                true,
            );
        } else {
            if !signal.turn.is_empty() {
                row.turn = signal.turn.clone();
            }
            row.phase = signal.phase;
            row.updated = signal.received;
            row.tool = signal.tool.clone();
        }
        self.live.insert(signal.key.clone(), signal);
        self.update(row, front, now, alert);
    }

    pub(super) fn end_wait(&mut self, key: &Key, now: Instant) {
        self.pending.remove(key);
        self.last_wait.insert(key.clone(), now);
        self.live.remove(key);
        if let Some(item) = self.rows.get_mut(key) {
            if item.row.phase == Phase::Waiting {
                // Neither denial nor handing a request back means completion.
                self.history.remember(marker(&item.row, true), false);
                item.row.phase = Phase::Idle;
                item.row.tool.clear();
            }
        }
    }

    pub(super) fn refresh(
        &mut self,
        rows: &BTreeMap<Key, Session>,
        foreground: &BTreeSet<Key>,
        sources: &BTreeSet<Source>,
        now: Instant,
        ts: i64,
        alerts: bool,
    ) {
        self.live
            .retain(|key, s| sources.contains(&key.source) && ts.saturating_sub(s.received) <= SESSION_AGE);
        self.rows.retain(|key, _| {
            sources.contains(&key.source) && (rows.contains_key(key) || self.live.contains_key(key))
        });
        for row in rows.values().filter(|s| sources.contains(&s.key.source)) {
            let mut next = row.clone();
            let previous = self.rows.get(&next.key);
            if let Some(signal) = self.live.get(&row.key) {
                if let Some(item) = previous {
                    next.pid = item.row.pid;
                    if row.updated <= signal.received && signal.event != "SessionStart" {
                        next.phase = item.row.phase;
                        next.updated = signal.received;
                        next.tool = item.row.tool.clone();
                        next.user_turn |= item.row.user_turn;
                        next.turn = item.row.turn.clone();
                    }
                }
            }
            let first = !self.active_sources.contains(&row.key.source);
            let alert = alerts && !first && (previous.is_some() || ts.saturating_sub(row.updated) <= 20);
            self.update(next, foreground.contains(&row.key), now, alert);
        }
        self.active_sources.clone_from(sources);
        self.pending.retain(|k, _| self.rows.contains_key(k));
        self.last_wait
            .retain(|_, t| now.saturating_duration_since(*t) < TIMEOUT_BETWEEN_WAITS);
        for item in self.rows.values_mut() {
            item.row.expire(ts);
        }
    }

    /// A reminder is not an approval. Colliding reminders choose the newest
    /// session and never replay dismissed/foreground work after quiet mode.
    pub(super) fn ready(&mut self, now: Instant, quiet: bool, waiting: bool, completed: bool) -> Option<u32> {
        if quiet {
            self.pending.clear();
            return None;
        }
        let mut newest: Option<(i64, u32)> = None;
        let due: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, p)| now >= p.due)
            .map(|(k, _)| k.clone())
            .collect();
        for key in due {
            let Some(reminder) = self.pending.remove(&key) else {
                continue;
            };
            let Some(item) = self.rows.get(&key) else { continue };
            if item.front
                || item.id != reminder.token
                || item.row.phase != reminder.phase
                || !self.unseen(&item.row)
            {
                continue;
            }
            if reminder.phase == Phase::Waiting {
                if !waiting {
                    continue;
                }
                if item.row.tool != "AskUserQuestion" {
                    if self
                        .last_wait
                        .get(&key)
                        .is_some_and(|t| now.saturating_duration_since(*t) < TIMEOUT_BETWEEN_WAITS)
                    {
                        continue;
                    }
                    self.last_wait.insert(key.clone(), now);
                }
            } else if !completed {
                continue;
            }
            newest = newest.max(Some((item.row.updated, item.id)));
        }
        newest.map(|(_, id)| id)
    }
}

const TIMEOUT_BETWEEN_WAITS: Duration = Duration::from_secs(120);

#[cfg(test)]
mod tests {
    use super::*;

    fn row(phase: Phase) -> Session {
        let mut s = Session::new(Key::new(Source::Codex, "id").unwrap());
        s.begin(Some("turn"), 10, true);
        s.phase = phase;
        s
    }

    #[test]
    fn historical_completions_and_quiet_periods_never_replay() {
        let now = Instant::now();
        let mut tracker = Tracker::default();
        let done = row(Phase::Done);
        let rows = BTreeMap::from([(done.key.clone(), done)]);
        tracker.refresh(
            &rows,
            &BTreeSet::new(),
            &BTreeSet::from([Source::Codex]),
            now,
            10,
            true,
        );
        assert!(tracker
            .ready(now + Duration::from_secs(7), false, true, true)
            .is_none());
        tracker.update(row(Phase::Waiting), false, now, true);
        assert!(tracker.ready(now, true, true, true).is_none());
        assert!(tracker
            .ready(now + Duration::from_secs(4), false, true, true)
            .is_none());
    }

    #[test]
    fn a_resumed_turn_cancels_the_completion_countdown() {
        let start = Instant::now();
        let mut tracker = Tracker::default();
        tracker.update(row(Phase::Done), false, start, true);
        assert_eq!(
            tracker.ready(start + Duration::from_secs(5), false, true, true),
            None
        );
        tracker.update(row(Phase::Running), false, start + Duration::from_secs(5), true);
        assert_eq!(
            tracker.ready(start + Duration::from_secs(8), false, true, true),
            None
        );
        tracker.update(row(Phase::Waiting), false, start, true);
        assert!(tracker
            .ready(start + Duration::from_secs(3), false, true, true)
            .is_some());
    }

    #[test]
    fn seen_does_not_resolve_waiting_and_archive_applies_only_to_that_turn() {
        let now = Instant::now();
        let mut tracker = Tracker::default();
        let mut s = row(Phase::Waiting);
        tracker.update(s.clone(), false, now, true);
        let id = tracker.visible().next().unwrap().id;
        tracker.mark_seen(id);
        assert!(!tracker.unseen(&s));
        assert_eq!(tracker.row(id).unwrap().row.phase, Phase::Waiting);
        tracker.archive(id, now);
        assert_eq!(tracker.visible().count(), 0);
        tracker.undo(now);
        assert_eq!(tracker.visible().count(), 1);
        tracker.archive(id, now);
        s.begin(Some("next"), 20, true);
        tracker.update(s, false, now, true);
        assert_ne!(tracker.visible().next().unwrap().id, id);
    }
}
