//! Scanning has its own worker so a slow account, UI Automation provider or
//! network response cannot hold an approval open on the UI thread.
use super::super::api::wake;
use super::hooks::{self, HookStatus};
use super::model::{Key, Session, Source};
use super::quota;
use super::scan::{Scanner, Snapshot};
use super::targets;
use crate::island::exit::PendingWrite;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::Arc;
use std::thread;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

pub(super) struct Poll {
    pub selected: BTreeSet<Source>,
    pub hooks: bool,
    pub force: bool,
    pub foreground: isize,
}

pub(super) enum ResultEvent {
    Sessions(Snapshot, BTreeSet<Source>, BTreeSet<Key>),
    Hook(Source, Option<HookStatus>),
    Activated(bool),
    Account(Source, Arc<AtomicBool>, Result<quota::Reply, &'static str>),
}

/// One attempt per provider. Dropping the source invalidates both a pending
/// network reply and a commit that has not yet published its file.
pub(super) struct AccountJob {
    cancelled: Arc<AtomicBool>,
    pub removing: bool,
}

impl AccountJob {
    pub(super) fn new(removing: bool) -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            removing,
        }
    }

    pub(super) fn ticket(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }

    pub(super) fn accepts(&self, ticket: &Arc<AtomicBool>, authorized: bool) -> bool {
        (authorized || self.removing)
            && Arc::ptr_eq(&self.cancelled, ticket)
            && !ticket.load(Ordering::Acquire)
    }
}

impl Drop for AccountJob {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

pub(super) struct Background {
    pub events: Receiver<ResultEvent>,
    sender: Sender<ResultEvent>,
    schedule: SyncSender<Poll>,
    pub scanning: bool,
    pub host: isize,
    cancel: Arc<AtomicBool>,
}

impl Background {
    pub(super) fn start(host: isize) -> Option<Self> {
        let (sender, events) = mpsc::channel();
        let (schedule, jobs) = mpsc::sync_channel::<Poll>(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let done = sender.clone();
        thread::Builder::new()
            .name("island-sessions".into())
            .spawn(move || {
                // SAFETY: COM belongs to this worker only, with one matching
                // uninitialize on its normal exit.
                let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
                let mut scanner = Scanner::default();
                while let Ok(poll) = jobs.recv() {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let snapshot = scanner.run(poll.selected.clone(), poll.hooks, poll.force, &stop);
                    let focused = snapshot
                        .sessions
                        .values()
                        .filter(|session| targets::focused(session, poll.foreground))
                        .map(|session| session.key.clone())
                        .collect();
                    if stop.load(Ordering::Acquire)
                        || done
                            .send(ResultEvent::Sessions(snapshot, poll.selected, focused))
                            .is_err()
                    {
                        break;
                    }
                    wake(host);
                }
                if initialized {
                    unsafe {
                        CoUninitialize();
                    }
                }
            })
            .ok()?;
        Some(Self {
            events,
            sender,
            schedule,
            scanning: false,
            host,
            cancel,
        })
    }

    pub(super) fn scan(&mut self, request: Poll) -> bool {
        if self.scanning || self.schedule.try_send(request).is_err() {
            return false;
        }
        self.scanning = true;
        true
    }

    fn spawn(&self, name: &str, work: impl FnOnce() -> ResultEvent + Send + 'static) -> bool {
        let done = self.sender.clone();
        let host = self.host;
        let stop = self.cancel.clone();
        thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let outcome = work();
                if !stop.load(Ordering::Acquire) && done.send(outcome).is_ok() {
                    wake(host);
                }
            })
            .is_ok()
    }

    pub(super) fn configure(&self, source: Source, install: bool) -> bool {
        let write = PendingWrite::new();
        self.spawn("island-hook-config", move || {
            let _write = write;
            ResultEvent::Hook(source, hooks::configure(source, install).ok())
        })
    }

    pub(super) fn jump(&self, row: Session) -> bool {
        self.spawn("island-session-window", move || {
            ResultEvent::Activated(targets::jump(&row))
        })
    }

    pub(super) fn account(&self, source: Source, task: quota::Task) -> Option<AccountJob> {
        let job = AccountJob::new(matches!(task, quota::Task::Disconnect));
        let ticket = job.ticket();
        // Verification and balance refresh are read-only. A verified key
        // receives its guard only when the UI separately authorizes Commit.
        let write = task.writes().then(PendingWrite::new);
        self.spawn("island-account", move || {
            let _write = write;
            let result = quota::perform(source, task, &ticket);
            ResultEvent::Account(source, ticket, result)
        })
        .then_some(job)
    }

    pub(super) fn website(&self, source: Source) -> bool {
        self.spawn("island-usage-site", move || {
            ResultEvent::Activated(quota::account_link(source).is_some_and(targets::open_link))
        })
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}
