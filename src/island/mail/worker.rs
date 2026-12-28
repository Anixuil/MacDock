//! The worker owns its TLS session and decoded MIME buffers. Only bounded
//! commands leave the UI. Replies belong to a single connection and, for
//! reader actions, a single view generation.
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant};

use super::mime::{Document, Part};
use super::model::{self, Account, Draft, Fault, Identity, Result, Secret, Snapshot};
use super::protocol::{Connection, Control};
use super::rich;
use crate::island::api::wake;
use crate::island::exit::PendingWrite;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

#[derive(Clone)]
pub(super) struct Ticket {
    pub identity: Identity,
    pub cancelled: Arc<AtomicBool>,
}
impl Ticket {
    pub fn new(identity: Identity) -> Self {
        Self {
            identity,
            cancelled: Arc::default(),
        }
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    pub fn live(&self) -> bool {
        !self.cancelled.load(Ordering::Acquire)
    }
    pub fn matches(&self, other: &Self) -> bool {
        self.identity == other.identity && Arc::ptr_eq(&self.cancelled, &other.cancelled) && self.live()
    }
}

pub(super) enum Action {
    Read,
    MarkRead,
    Reply,
    Attachment(Part),
    Inline(usize, String),
    Remote(usize, url::Url),
}

pub(super) enum Request {
    Refresh,
    Reader(Ticket, Action),
    Send(Draft),
}

type Envelope = (Request, Option<PendingWrite>);

impl Request {
    /// Created by the submitting window, never by the account thread.
    fn queued(self) -> Envelope {
        let write = matches!(
            &self,
            Self::Send(_) | Self::Reader(_, Action::MarkRead | Action::Attachment(_))
        )
        .then(PendingWrite::new);
        (self, write)
    }
}

pub(super) enum ResultData {
    Document(Document),
    Reply(Draft),
    Marked,
    Saved(PathBuf),
    Image(usize, Arc<tiny_skia::Pixmap>),
}

pub(super) enum Event {
    Connected(Account, Snapshot),
    Inbox(Snapshot),
    Read(Ticket, Result<ResultData>),
    Sent(Result<()>),
    Offline(Fault),
}

pub(super) struct Worker {
    control: Arc<Control>,
    tx: mpsc::SyncSender<Envelope>,
    rx: mpsc::Receiver<Event>,
    pub started: Instant,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.control.stop();
    }
}

impl Worker {
    pub fn start(host: isize, account: Account, code: Option<Secret>) -> Result<Self> {
        let control = Arc::new(Control::default());
        let job = control.clone();
        let (tx, requests) = mpsc::sync_channel(8);
        let (responses, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("island-mail".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let notify = |event| -> Result<()> {
                    if job.cancelled.load(Ordering::Acquire) {
                        return Err(Fault::Cancelled);
                    }
                    responses.send(event).map_err(|_| Fault::Cancelled)?;
                    wake(host);
                    Ok(())
                };
                let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
                if let Err(error) = serve(&job, account, code, requests, &notify) {
                    if error != Fault::Cancelled {
                        let _ = notify(Event::Offline(error));
                    }
                }
                if com {
                    unsafe {
                        CoUninitialize();
                    }
                }
            })
            .map_err(|_| Fault::Connection)?;
        Ok(Self {
            control,
            tx,
            rx,
            started: Instant::now(),
        })
    }

    pub fn request(&self, cmd: Request) -> Result<()> {
        self.tx.try_send(cmd.queued()).map_err(|e| match e {
            mpsc::TrySendError::Full(_) => Fault::Busy,
            mpsc::TrySendError::Disconnected(_) => Fault::Connection,
        })?;
        self.control.interrupt.store(true, Ordering::Release);
        Ok(())
    }

    pub fn receive(&self) -> Option<Event> {
        match self.rx.try_recv() {
            Ok(item) => Some(item),
            Err(mpsc::TryRecvError::Disconnected) => Some(Event::Offline(Fault::WorkerStopped)),
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }
}

fn serve(
    control: &Arc<Control>,
    mut account: Account,
    code: Option<Secret>,
    commands: mpsc::Receiver<Envelope>,
    notify: &impl Fn(Event) -> Result<()>,
) -> Result<()> {
    control.check()?;
    let enrolling = code.is_some();
    let secret = match code {
        Some(s) => s,
        None => account.secret()?,
    };
    let mut session = Connection::connect(&account.endpoint, &secret, control.clone())?;
    let mut snapshot = session.refresh(&Snapshot::default()).map_err(|e| {
        if e == Fault::Unsupported {
            Fault::Authentication
        } else {
            e
        }
    })?;
    control.check()?;
    if enrolling {
        account.sealed = secret.seal()?;
    }
    drop(secret);
    notify(Event::Connected(account.clone(), snapshot.clone()))?;
    loop {
        control.check()?;
        control.interrupt.store(false, Ordering::Release);
        let (job, write) = match commands.try_recv() {
            Ok(job) => job,
            Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
            Err(mpsc::TryRecvError::Empty) if session.idle => {
                session.wait_idle()?;
                commands.try_recv().unwrap_or((Request::Refresh, None))
            }
            Err(mpsc::TryRecvError::Empty) => match commands.recv_timeout(Duration::from_secs(5)) {
                Ok(job) => job,
                Err(mpsc::RecvTimeoutError::Timeout) => (Request::Refresh, None),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            },
        };
        control.check()?;
        match job {
            Request::Send(draft) => {
                let _write = write;
                // There is no retry path here or in the connection loop.
                notify(Event::Sent(model::submit(&account, &draft)))?;
                continue;
            }
            Request::Reader(ticket, action) => {
                // Closing the reader invalidates its view, not an already
                // confirmed write. Account revocation still stops the worker.
                if !ticket.live() && write.is_none() {
                    continue;
                }
                let _write = write;
                let key = ticket.identity;
                let marked = matches!(action, Action::MarkRead);
                let result = match action {
                    Action::Read => session.read(key).map(ResultData::Document),
                    Action::MarkRead => session.mark_read(key).map(|_| ResultData::Marked),
                    Action::Reply => session.reply(key).map(ResultData::Reply),
                    Action::Attachment(part) => session
                        .save(key, &part, &control.cancelled)
                        .map(ResultData::Saved),
                    Action::Inline(index, cid) => session
                        .inline(key, &cid)
                        .map(|image| ResultData::Image(index, image)),
                    Action::Remote(index, url) => rich::load_remote(&url, &ticket.cancelled)
                        .map(|image| ResultData::Image(index, image)),
                };
                let broken = result.as_ref().err().copied().filter(|e| {
                    matches!(
                        e,
                        Fault::Connection | Fault::TimedOut | Fault::InvalidResponse | Fault::Changed
                    )
                });
                if ticket.live() {
                    notify(Event::Read(ticket, result))?;
                }
                if let Some(error) = broken {
                    return Err(error);
                }
                if !marked {
                    continue;
                }
            }
            Request::Refresh => {}
        }
        snapshot = session.refresh(&snapshot)?;
        notify(Event::Inbox(snapshot.clone()))?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_confirmed_mail_writes_hold_exit_until_the_worker_releases_them() {
        let ticket = Ticket::new(Identity { validity: 1, uid: 7 });
        let (tx, commands) = mpsc::sync_channel(1);
        let (_, rx) = mpsc::channel();
        let worker = Worker {
            control: Arc::default(),
            tx,
            rx,
            started: Instant::now(),
        };
        for request in [
            Request::Refresh,
            Request::Reader(ticket.clone(), Action::Read),
            Request::Reader(ticket.clone(), Action::Reply),
            Request::Reader(ticket.clone(), Action::Inline(0, "id".into())),
        ] {
            worker.request(request).unwrap();
            assert!(!PendingWrite::pending());
            assert!(commands.try_recv().unwrap().1.is_none());
        }
        let part = Part {
            path: vec![1],
            name: "example.txt".into(),
            mime: "text/plain".into(),
            cid: None,
            size: 4,
            encoding: "7bit",
            charset: "utf-8".into(),
        };
        for request in [
            Request::Send(Draft::default()),
            Request::Reader(ticket.clone(), Action::MarkRead),
            Request::Reader(ticket.clone(), Action::Attachment(part)),
        ] {
            worker.request(request).unwrap();
            assert!(PendingWrite::pending());
            assert_eq!(worker.request(Request::Send(Draft::default())), Err(Fault::Busy));
            let (request, write) = commands.try_recv().unwrap();
            if let Request::Reader(view, _) = request {
                view.cancel();
            }
            assert!(PendingWrite::pending());
            std::thread::spawn(move || drop(write)).join().unwrap();
            assert!(!PendingWrite::pending());
        }
        drop(commands);
        assert_eq!(
            worker.request(Request::Send(Draft::default())),
            Err(Fault::Connection)
        );
        assert!(!PendingWrite::pending());
    }

    #[test]
    fn a_reopened_message_rejects_replies_from_the_old_view() {
        let key = Identity { validity: 31, uid: 9 };
        let old = Ticket::new(key);
        let request = old.clone();
        assert!(old.matches(&request));
        old.cancel();
        let current = Ticket::new(key);
        assert!(!old.matches(&request));
        assert!(!current.matches(&request));
        assert!(current.live());
    }
}
