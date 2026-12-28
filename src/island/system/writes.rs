//! A permit spans the actual write, including finalization, publication and
//! cleanup. The tool window and its result receiver may disappear earlier.
use super::{files::Output, media::Movie};
use crate::island::api::wake;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

/// A canceled quit can outlive the tool dialog which normally returns the
/// final filename. Retain only its result, never a screenshot or file bytes.
#[derive(Default)]
pub(super) struct Late {
    pub output: Option<Output>,
    pub movie: Option<Movie>,
}

#[derive(Default)]
struct State {
    generation: u64,
    closing: bool,
    active: usize,
}

#[derive(Default, Clone)]
pub(super) struct Gate {
    generation: u64,
    state: Arc<Mutex<State>>,
    late: Arc<Mutex<Late>>,
}

/// Not cloneable: exactly one release for every admitted write. A failed
/// thread spawn also drops its closure and therefore its permit.
pub(super) struct Permit {
    gate: Gate,
    host: isize,
}

impl Gate {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    pub fn acquire(&self, host: isize) -> Option<Permit> {
        let mut state = self.lock();
        if state.closing || state.generation != self.generation {
            return None;
        }
        state.active = state.active.checked_add(1)?;
        Some(Permit {
            gate: self.clone(),
            host,
        })
    }

    /// Closing and admission share the same lock. Once close returns, either
    /// a writer is counted or its attempt is rejected, even in a dialog race.
    pub fn close(&self) -> bool {
        let mut state = self.lock();
        if state.closing || state.generation != self.generation {
            return false;
        }
        state.closing = true;
        true
    }

    pub fn closed(&self) -> bool {
        let state = self.lock();
        state.closing || state.generation != self.generation
    }

    pub fn pending(&self) -> bool {
        self.lock().active > 0
    }

    pub fn completed(&self, path: &Path, redirected: bool, movie: Option<&Movie>) {
        if !self.closed() {
            return;
        }
        let mut late = self.late.lock().unwrap_or_else(|p| p.into_inner());
        late.output = Some(Output {
            path: path.to_owned(),
            redirected,
        });
        if let Some(recording) = movie {
            late.movie = Some(recording.clone());
        }
    }

    pub fn take_late(&self) -> Late {
        std::mem::take(&mut *self.late.lock().unwrap_or_else(|p| p.into_inner()))
    }

    pub fn discard_results(&mut self) {
        self.late = Arc::default();
    }

    /// Existing permit counts survive a canceled quit. Old dialogs keep a stale
    /// generation, so their eventual return cannot submit a new operation.
    pub fn reopen(&mut self) {
        let next = {
            let mut state = self.lock();
            if !state.closing || state.generation != self.generation {
                return;
            }
            state.generation = state.generation.wrapping_add(1);
            state.closing = false;
            state.generation
        };
        self.generation = next;
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let completed = {
            let mut state = self.gate.lock();
            state.active -= 1;
            (state.active == 0 && state.closing) || state.generation != self.gate.generation
        };
        if completed && self.host != 0 {
            wake(self.host);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_save_is_available_after_aborting_quit_but_not_after_disabling() {
        let mut gate = Gate::default();
        let editor = gate.clone();
        gate.close();
        gate.reopen();
        editor.completed(Path::new("capture.png"), true, None);
        let file = gate.take_late().output.unwrap();
        assert!(file.redirected && file.path == Path::new("capture.png"));
        assert!(gate.take_late().output.is_none());
        gate.discard_results();
        editor.completed(Path::new("older.png"), false, None);
        assert!(gate.take_late().output.is_none());
    }

    #[test]
    fn exit_tracks_each_inflight_write_until_the_last_guard_drops() {
        let gate = Gate::default();
        let recording = gate.acquire(0).unwrap();
        let clip = gate.acquire(0).unwrap();
        let paste = gate.acquire(0).unwrap();
        assert!(gate.close());
        assert!(!gate.close() && gate.acquire(0).is_none());
        drop(recording);
        drop(paste);
        assert!(gate.pending());
        drop(clip);
        assert!(!gate.pending());
    }

    #[test]
    fn dismissing_a_window_or_cancelling_quit_cannot_orphan_a_write() {
        let mut gate = Gate::default();
        let old_dialog = gate.clone();
        let active = old_dialog.acquire(0).unwrap();
        gate.close();
        gate.reopen();
        gate.reopen();
        assert!(old_dialog.acquire(0).is_none());
        assert!(!old_dialog.close());
        let new = gate.acquire(0).unwrap();
        assert!(gate.pending());
        gate.close();
        drop(new);
        assert!(gate.pending());
        drop(active);
        assert!(!gate.pending());
    }

    #[test]
    fn dropping_a_progress_receiver_does_not_finish_the_worker() {
        let gate = Gate::default();
        let permit = gate.acquire(0).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let (finish, wait) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let _job = permit;
            let _ = wait.recv();
            let _ = tx.send(());
        });
        drop(rx);
        gate.close();
        assert!(gate.pending());
        finish.send(()).unwrap();
        worker.join().unwrap();
        assert!(!gate.pending());
    }
}
