//! Main-thread animation diagnostics. A submission is a successful nonempty
//! layered-window update, not a measurement of physical scanout. No event
//! payload, window handle, song title, key code or pointer position is kept.
use crate::frame_stats;
use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(test)]
#[path = "../../scripts/island_motion_report.rs"]
mod report;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lane {
    Strip,
    Panel,
    Detached,
    Shared,
    Exit,
    DetachedExit,
}

const LANES: usize = Lane::DetachedExit as usize + 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Measure {
    First,
    Gap,
    Queue,
    Input,
    Failed,
    Coalesced,
    Cancelled,
    Overflow,
    Unmatched,
}

impl Lane {
    // Names stay static: no formatting, allocator or file access in the pump.
    fn phase(self, measure: Measure) -> &'static str {
        macro_rules! names {
            ($lane:literal) => {
                match measure {
                    Measure::First => concat!("island_", $lane, "_first_submit"),
                    Measure::Gap => concat!("island_", $lane, "_submit_gap"),
                    Measure::Queue => concat!("island_", $lane, "_input_queue"),
                    Measure::Input => concat!("island_", $lane, "_input_to_submit"),
                    Measure::Failed => concat!("island_", $lane, "_submit_failed"),
                    Measure::Coalesced => concat!("island_", $lane, "_input_coalesced"),
                    Measure::Cancelled => concat!("island_", $lane, "_input_cancelled"),
                    Measure::Overflow => concat!("island_", $lane, "_input_overflow"),
                    Measure::Unmatched => concat!("island_", $lane, "_input_unmatched"),
                }
            };
        }
        match self {
            Self::Strip => names!("strip"),
            Self::Panel => names!("panel"),
            Self::Detached => names!("detached"),
            Self::Shared => names!("shared"),
            Self::Exit => names!("exit"),
            Self::DetachedExit => names!("detached_exit"),
        }
    }
}

enum Event {
    Begin,
    Input,
    Handled,
    Present { ok: bool, animating: bool },
    Idle,
}

#[derive(Clone, Copy)]
struct Waiting {
    queued: usize,
    handled: usize,
    assigned: bool,
}

const CAPACITY: usize = 32;

#[derive(Default)]
struct Track {
    arrivals: [usize; CAPACITY],
    head: usize,
    count: usize,
    missed: usize,
    waiting: Option<Waiting>,
    session: usize,
    began: usize,
    previous: usize,
}

impl Track {
    fn session(&mut self) -> usize {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        if self.session == 0 {
            self.session = NEXT.fetch_add(1, Ordering::Relaxed).max(1);
        }
        self.session
    }

    fn discard(&mut self, cause: Measure, emit: &mut impl FnMut(Measure, usize, usize)) {
        if let Some(old) = self.waiting.take() {
            let id = self.session();
            emit(Measure::Queue, id, old.handled.saturating_sub(old.queued));
            emit(cause, id, 0);
        }
    }

    fn finish(&mut self) {
        self.session = 0;
        self.began = 0;
        self.previous = 0;
        // Already queued Evs have not been handled yet. A turn or an idle
        // frame must not shift their FIFO positions.
    }

    fn observe(&mut self, event: Event, now: usize, mut emit: impl FnMut(Measure, usize, usize)) {
        match event {
            Event::Input => {
                if self.count == CAPACITY || self.missed != 0 {
                    // Keep the missing tail separate until it has drained.
                    // Otherwise a later key could inherit an earlier timestamp.
                    self.missed = self.missed.saturating_add(1);
                    emit(Measure::Overflow, 0, 0);
                } else {
                    self.arrivals[(self.head + self.count) % CAPACITY] = now;
                    self.count += 1;
                }
            }
            Event::Handled => {
                self.discard(Measure::Coalesced, &mut emit);
                if self.count > 0 {
                    let queued = self.arrivals[self.head];
                    self.head = (self.head + 1) % CAPACITY;
                    self.count -= 1;
                    self.waiting = Some(Waiting {
                        queued,
                        handled: now,
                        assigned: false,
                    });
                } else if self.missed > 0 {
                    self.missed -= 1;
                } else {
                    emit(Measure::Unmatched, 0, 0);
                }
            }
            Event::Begin => {
                if self.waiting.is_some_and(|w| w.assigned) {
                    self.discard(Measure::Cancelled, &mut emit);
                }
                if let Some(waiting) = &mut self.waiting {
                    waiting.assigned = true;
                }
                self.finish();
                self.session();
                self.began = now;
            }
            Event::Present { ok, animating } => {
                if !ok {
                    if let Some(input) = &mut self.waiting {
                        input.assigned = true;
                    }
                    emit(Measure::Failed, self.session(), 0);
                    if !animating {
                        self.discard(Measure::Cancelled, &mut emit);
                        self.finish();
                    }
                    return;
                }
                if self.began != 0 {
                    let start = std::mem::take(&mut self.began);
                    emit(Measure::First, self.session(), now.saturating_sub(start));
                }
                if let Some(input) = self.waiting.take() {
                    let id = self.session();
                    emit(Measure::Queue, id, input.handled.saturating_sub(input.queued));
                    emit(Measure::Input, id, now.saturating_sub(input.queued));
                }
                if animating {
                    self.session();
                    if let Some(gap) = now.checked_sub(self.previous).filter(|_| self.previous != 0) {
                        emit(Measure::Gap, self.session(), gap);
                    }
                    self.previous = now;
                } else {
                    self.finish();
                }
            }
            Event::Idle => {
                self.discard(Measure::Cancelled, &mut emit);
                self.finish();
            }
        }
    }
}

thread_local! {
    static TRACKS: RefCell<[Track; LANES]> = RefCell::default();
}

fn observe(lane: Lane, event: Event) {
    observe_at(lane, event, frame_stats::now_us());
}

fn observe_at(lane: Lane, event: Event, now: usize) {
    if now == 0 {
        return;
    }
    TRACKS.with(|tracks| {
        tracks.borrow_mut()[lane as usize].observe(event, now, |measure, session, micros| {
            frame_stats::record(lane.phase(measure), session, micros);
        });
    });
}

/// The menu bar knows whether a button event hit the capsule only after
/// dispatch. Never record the adjacent application menus' input.
pub(crate) fn strip_input(queued: usize) {
    if queued == 0 {
        return;
    }
    observe_at(Lane::Strip, Event::Input, queued);
    handled(Lane::Strip);
    begin(Lane::Strip);
}

/// A close action can retire a panel before the live window submits another
/// frame. Transfer just that input, never other messages still in the FIFO.
pub(crate) fn closing(from: Lane, to: Lane) {
    if frame_stats::now_us() == 0 {
        return;
    }
    TRACKS.with(|tracks| {
        let mut tracks = tracks.borrow_mut();
        if let Some(mut input) = tracks[from as usize].waiting.take() {
            input.assigned = false;
            let exit = &mut tracks[to as usize];
            exit.discard(Measure::Coalesced, &mut |m, id, us| {
                frame_stats::record(to.phase(m), id, us)
            });
            exit.waiting = Some(input);
        }
    });
}

/// Start or reverse an operation before preparing its first frame.
pub(crate) fn begin(lane: Lane) {
    observe(lane, Event::Begin)
}

/// Match one call immediately before posting a UI-thread Ev to one handled().
pub(crate) fn input(lane: Lane) {
    observe(lane, Event::Input)
}

/// Call when consuming that Ev, before begin() or presenting its feedback.
pub(crate) fn handled(lane: Lane) {
    observe(lane, Event::Handled)
}

/// Call once per real nontransparent submit, after any dirty-rect fallback.
/// A static update can complete an input but cannot span an animation gap.
pub(crate) fn present(lane: Lane, ok: bool, animating: bool) {
    observe(lane, Event::Present { ok, animating })
}

/// End a segment on cancellation, hiding, or settling without another submit.
pub(crate) fn idle(lane: Lane) {
    observe(lane, Event::Idle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Measure::*;

    #[derive(Default)]
    struct Trace {
        track: Track,
        values: Vec<(Measure, usize, usize)>,
    }

    impl Trace {
        fn push(&mut self, now: usize, event: Event) {
            self.track
                .observe(event, now, |m, id, v| self.values.push((m, id, v)));
        }
        fn submitted(&mut self, now: usize) {
            self.push(
                now,
                Event::Present {
                    ok: true,
                    animating: true,
                },
            );
        }
        fn samples(&self, measure: Measure) -> Vec<usize> {
            self.values
                .iter()
                .filter(|(m, _, _)| *m == measure)
                .map(|(_, _, v)| *v)
                .collect()
        }
    }

    #[test]
    fn failures_keep_the_first_visible_frame_pending_and_sessions_never_bridge_idle() {
        let mut t = Trace::default();
        t.push(10, Event::Input);
        t.push(24, Event::Handled);
        t.push(25, Event::Begin);
        t.push(
            30,
            Event::Present {
                ok: false,
                animating: true,
            },
        );
        t.submitted(60);
        t.submitted(80);
        t.push(90, Event::Begin);
        t.submitted(130);
        t.push(
            134,
            Event::Present {
                ok: true,
                animating: false,
            },
        );
        t.submitted(8000);
        t.push(8010, Event::Idle);
        t.submitted(14000);
        t.submitted(14011);
        assert_eq!(t.samples(Failed), [0]);
        assert_eq!(t.samples(First), [35, 40]);
        assert_eq!(t.samples(Input), [50]);
        assert_eq!(t.samples(Queue), [14]);
        assert_eq!(t.samples(Gap), [20, 11]);
        let ids = t
            .values
            .iter()
            .filter(|x| x.0 == First)
            .map(|x| x.1)
            .collect::<Vec<_>>();
        assert_ne!(ids[0], ids[1]);
        assert_eq!(t.values.iter().find(|x| x.0 == Input).unwrap().1, ids[0]);
    }

    #[test]
    fn coalescing_and_reversals_cannot_finish_an_older_input() {
        let mut t = Trace::default();
        t.push(1, Event::Input);
        t.push(6, Event::Input);
        t.push(9, Event::Handled);
        t.push(10, Event::Begin);
        t.push(17, Event::Handled);
        t.push(18, Event::Begin);
        t.submitted(21);
        t.submitted(22);
        t.push(27, Event::Input);
        t.push(29, Event::Handled);
        t.push(30, Event::Begin);
        t.push(33, Event::Begin);
        t.submitted(39);
        assert_eq!(t.samples(Coalesced), [0]);
        assert_eq!(t.samples(Cancelled), [0]);
        assert_eq!(t.samples(Queue), [8, 11, 2]);
        assert_eq!(t.samples(Input), [15]);
        assert_eq!(t.samples(First), [3, 6]);
    }

    #[test]
    fn overlapping_exits_have_independent_first_frames_intervals_and_idle() {
        let mut tracks: [Track; LANES] = Default::default();
        let mut samples = Vec::new();
        let present = || Event::Present {
            ok: true,
            animating: true,
        };
        for (lane, at, event) in [
            (Lane::Exit, 10, Event::Begin),
            (Lane::Exit, 20, present()),
            (Lane::DetachedExit, 25, Event::Begin),
            (Lane::DetachedExit, 37, present()),
            (Lane::Exit, 40, present()),
            (Lane::Exit, 41, Event::Idle),
            (Lane::DetachedExit, 53, present()),
        ] {
            tracks[lane as usize].observe(event, at, |m, id, us| samples.push((lane.phase(m), id, us)));
        }
        let main = samples[0].1;
        let detached = samples[1].1;
        assert_ne!(main, detached);
        assert_eq!(
            samples,
            [
                ("island_exit_first_submit", main, 10),
                ("island_detached_exit_first_submit", detached, 12),
                ("island_exit_submit_gap", main, 20),
                ("island_detached_exit_submit_gap", detached, 16),
            ]
        );
    }

    #[test]
    fn a_full_queue_recovers_without_lending_its_timestamps_to_later_events() {
        let mut t = Trace::default();
        for n in 1..=CAPACITY + 2 {
            t.push(n, Event::Input);
        }
        for n in 1..=CAPACITY + 2 {
            t.push(40 + n, Event::Handled);
        }
        t.submitted(99);
        assert!(t.samples(Input).is_empty());
        assert_eq!(t.samples(Overflow).len(), 2);
        t.push(100, Event::Input);
        t.push(110, Event::Idle);
        t.push(118, Event::Handled);
        t.push(
            125,
            Event::Present {
                ok: true,
                animating: false,
            },
        );
        assert_eq!(t.samples(Input), [25]);
        assert_eq!(Lane::Shared.phase(Gap), "island_shared_submit_gap");
    }
}
