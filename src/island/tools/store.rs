//! Local storage is independent of config.json and its export path. One worker
//! per open store serializes writes. In-flight changes collapse to the newest
//! complete snapshot, never to a partially applied edit.
use crate::i18n::t;
use crate::island::api::{Effect, Row};
use crate::island::exit::PendingWrite;
use std::fs::{self, OpenOptions};
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, SystemTime};

pub(in crate::island) trait Record: Clone + Default + Send + 'static {
    const NAME: &'static str;
    const LIMIT: usize;
    fn encode(&self) -> Option<Vec<u8>>;
    fn decode(bytes: &[u8]) -> Option<Self>;
}

enum Reply<R> {
    Loaded(Option<R>),
    Saved(u64, io::Result<Save>),
}

enum Save {
    Primary,
    Conflict(String),
}

pub(in crate::island) struct Store<R: Record> {
    pub data: R,
    pub ready: bool,
    pub failed: bool,
    recovery: Option<String>,
    revision: u64,
    unsaved: bool,
    staged: Option<R>,
    next: Arc<Mutex<Option<(u64, R)>>>,
    trigger: Option<mpsc::SyncSender<PendingWrite>>,
    replies: Option<mpsc::Receiver<Reply<R>>>,
    stopped: Option<mpsc::Receiver<()>>,
}

impl<R: Record> Default for Store<R> {
    fn default() -> Self {
        Self {
            data: R::default(),
            ready: false,
            failed: false,
            recovery: None,
            revision: 0,
            unsaved: false,
            staged: None,
            next: Default::default(),
            trigger: None,
            replies: None,
            stopped: None,
        }
    }
}

pub(super) fn read_limited(path: &Path, max: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

#[cfg(test)]
fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_if(path, bytes, || Ok(true))
}

/// Flush a sibling temporary file and revalidate the destination before
/// replacing it, so a failed write cannot truncate a live document.
pub(super) fn replace_if(
    path: &Path,
    bytes: &[u8],
    may_replace: impl FnOnce() -> io::Result<bool>,
) -> io::Result<()> {
    publish(path, bytes, false, may_replace)
}

/// Publish a new file without ever replacing a path that appeared while the temporary file was flushed.
pub(super) fn create_if(path: &Path, bytes: &[u8], active: impl FnOnce() -> bool) -> io::Result<()> {
    publish(path, bytes, true, || Ok(active()))
}

fn publish(
    path: &Path,
    bytes: &[u8],
    exclusive: bool,
    ready: impl FnOnce() -> io::Result<bool>,
) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    use windows::{core::PCWSTR, Win32::Storage::FileSystem::MoveFileW};
    static ID: AtomicU64 = AtomicU64::new(0);
    let tmp = path.with_file_name(format!(
        ".windock-{}-{}.tmp",
        std::process::id(),
        ID.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new().create_new(true).write(true).open(&tmp)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        if !ready()? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        if !exclusive {
            return fs::rename(&tmp, path);
        }
        let wide = |path: &Path| path.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let (from, to) = (wide(&tmp), wide(path));
        unsafe { MoveFileW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr())) }
            .map_err(|err| io::Error::from_raw_os_error(err.code().0 & 0xffff))
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn stamp(path: &Path) -> io::Result<Option<(SystemTime, u64)>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(Some((m.modified()?, m.len()))),
        Ok(_) => Err(io::ErrorKind::InvalidInput.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[derive(Clone, Copy)]
struct Version {
    stamp: (SystemTime, u64),
    fingerprint: u64,
}

const CHUNK: usize = 65_536;

fn fingerprint(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    for chunk in bytes.chunks(CHUNK) {
        h.write(chunk);
    }
    h.finish()
}

fn unchanged(path: &Path, known: Option<Version>) -> io::Result<bool> {
    let current = stamp(path)?;
    let Some(version) = known else {
        return Ok(current.is_none());
    };
    if current != Some(version.stamp) {
        return Ok(false);
    }
    // Equal-length edits can share a last-write timestamp on some drives.
    // Compare content in bounded chunks, including for encrypted histories.
    let mut file = fs::File::open(path)?;
    let mut remaining = version.stamp.1;
    let mut buffer = [0; CHUNK];
    let mut h = DefaultHasher::new();
    while remaining != 0 {
        let count = remaining.min(CHUNK as u64) as usize;
        file.read_exact(&mut buffer[..count])?;
        h.write(&buffer[..count]);
        remaining -= count as u64;
    }
    Ok(h.finish() == version.fingerprint && stamp(path)? == current)
}

fn load<R: Record>(path: &Path) -> Option<(R, Option<Version>)> {
    if !path.is_absolute() {
        return None;
    }
    let Some(before) = stamp(path).ok()? else {
        return Some((R::default(), None));
    };
    let bytes = read_limited(path, R::LIMIT).ok()?;
    if stamp(path).ok()? != Some(before) {
        return None;
    }
    let version = Version {
        stamp: before,
        fingerprint: fingerprint(&bytes),
    };
    Some((R::decode(&bytes)?, Some(version)))
}

/// Recovery copies contain exactly the same on-disk representation as the
/// source record. There is no plaintext fallback if DPAPI encryption fails.
fn recovery<R: Record>(path: &Path, bytes: &[u8]) -> io::Result<String> {
    let base = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for index in 0..100 {
        let name = format!("recovery-{at}-{}-{index}-{}", std::process::id(), R::NAME);
        let copy = base.join(&name);
        let mut file = match OpenOptions::new().create_new(true).write(true).open(&copy) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let saved = file.write_all(bytes).and_then(|_| file.sync_all());
        drop(file);
        if let Err(e) = saved {
            let _ = fs::remove_file(copy);
            return Err(e);
        }
        return Ok(name);
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

fn save<R: Record>(path: &Path, value: R, known: &mut Option<Version>) -> io::Result<Save> {
    let bytes = value
        .encode()
        .filter(|b| b.len() <= R::LIMIT)
        .ok_or(io::ErrorKind::InvalidData)?;
    fs::create_dir_all(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    let mut conflict = false;
    let result = publish(path, &bytes, known.is_none(), || {
        conflict = !unchanged(path, *known)?;
        Ok(!conflict)
    });
    if conflict
        || result
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::AlreadyExists)
    {
        return recovery::<R>(path, &bytes).map(Save::Conflict);
    }
    result?;
    let stamp = stamp(path)?.ok_or(io::ErrorKind::NotFound)?;
    *known = Some(Version {
        stamp,
        fingerprint: fingerprint(&bytes),
    });
    Ok(Save::Primary)
}

impl<R: Record> Store<R> {
    pub fn start(&mut self, host: isize) {
        if self.trigger.is_some() || self.failed {
            return;
        }
        let (trigger, work) = mpsc::sync_channel(1);
        let (tx, rx) = mpsc::channel();
        let (exit, stopped) = mpsc::channel();
        let next = self.next.clone();
        let spawn = std::thread::Builder::new()
            .name(format!("island-{}", R::NAME))
            .spawn(move || {
                let path = PathBuf::from(crate::config::dir()).join("island").join(R::NAME);
                let (data, mut known) =
                    load(&path).map_or((None, None), |(data, version)| (Some(data), version));
                let readable = data.is_some();
                if tx.send(Reply::Loaded(data)).is_ok() {
                    super::wake(host);
                }
                if readable {
                    // A trigger owns one outstanding write until its entire snapshot is durable.
                    while let Ok(_write) = work.recv() {
                        let pending = next.lock().unwrap().take();
                        let Some((revision, value)) = pending else {
                            continue;
                        };
                        let saved = save(&path, value, &mut known);
                        if tx.send(Reply::Saved(revision, saved)).is_ok() {
                            super::wake(host);
                        }
                    }
                }
                let _ = exit.send(());
            });
        if spawn.is_err() {
            self.failed = true;
            return;
        }
        self.trigger = Some(trigger);
        self.replies = Some(rx);
        self.stopped = Some(stopped);
    }

    pub fn changed(&mut self) {
        if !self.ready || self.conflicted() || self.staging() {
            return;
        }
        self.revision = self.revision.wrapping_add(1);
        self.unsaved = true;
        *self.next.lock().unwrap() = Some((self.revision, self.data.clone()));
        if let Some(trigger) = &self.trigger {
            // A full channel means a wake-up has already been scheduled.
            if matches!(
                trigger.try_send(PendingWrite::new()),
                Err(mpsc::TrySendError::Disconnected(_))
            ) {
                self.failed = true;
            }
        }
    }

    /// A bulk restore must be durable before it becomes visible. An encoding
    /// failure, external modification or failed write leaves data untouched.
    pub(super) fn stage(&mut self, proposed: R) -> bool {
        if !self.ready || self.failed || self.unsaved || self.staging() {
            return false;
        }
        let Some(sender) = &self.trigger else { return false };
        self.revision = self.revision.wrapping_add(1);
        self.unsaved = true;
        *self.next.lock().unwrap() = Some((self.revision, proposed.clone()));
        if matches!(
            sender.try_send(PendingWrite::new()),
            Err(mpsc::TrySendError::Disconnected(_))
        ) {
            self.next.lock().unwrap().take();
            self.unsaved = false;
            return false;
        }
        self.staged = Some(proposed);
        true
    }

    pub(super) fn staging(&self) -> bool {
        self.staged.is_some()
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.replies {
            while let Ok(reply) = rx.try_recv() {
                match reply {
                    Reply::Loaded(data) => {
                        self.ready = data.is_some();
                        self.failed = !self.ready;
                        if let Some(data) = data {
                            self.data = data;
                            self.recovery = None;
                        }
                        changed = true;
                    }
                    Reply::Saved(revision, result) if revision == self.revision => {
                        changed |= self.unsaved;
                        self.unsaved = result.is_err();
                        let failed = !matches!(result, Ok(Save::Primary));
                        if let Some(staged) = self.staged.take() {
                            if !failed {
                                self.data = staged;
                            }
                            self.unsaved = false;
                        }
                        changed |= self.failed != failed;
                        if let Ok(Save::Conflict(name)) = result {
                            self.recovery = Some(name);
                            changed = true;
                        }
                        self.failed = failed;
                    }
                    _ => {}
                }
            }
        }
        changed
    }

    pub fn retry(&mut self, host: isize) {
        if self.ready && !self.conflicted() {
            self.changed();
        } else {
            let previous = std::mem::take(&mut self.data);
            let recovery = self.recovery.take();
            *self = Self {
                data: previous,
                recovery,
                ..Default::default()
            };
            self.start(host);
        }
    }

    pub fn conflicted(&self) -> bool {
        self.recovery.is_some()
    }
    pub fn saving(&self) -> bool {
        self.unsaved && !self.failed
    }

    pub fn conflict_rows(&self, retry: u32, locate: u32) -> Option<Vec<Row>> {
        let name = self.recovery.as_ref()?;
        let mut rows = vec![Row::text(t("This file changed outside WinDock. The external file is untouched. Your local changes are in a separate recovery copy.")),
            Row::text(name)];
        if !self.ready && self.failed {
            rows.push(Row::text(t(
                "The external file still cannot be read. Check it and retry.",
            )));
        }
        rows.push(Row::buttons([
            (locate, t("Show recovery copy")),
            (retry, t("Load external version")),
        ]));
        Some(rows)
    }

    pub fn locate(&self) -> Vec<Effect> {
        if let Some(name) = &self.recovery {
            let path = PathBuf::from(crate::config::dir()).join("island").join(name);
            let _ = std::thread::Builder::new()
                .name("island-recovery".into())
                .spawn(move || crate::shell::show_in_explorer(&path.to_string_lossy()));
        }
        vec![Effect::Refresh]
    }

    pub fn confirm_reload(&self, retry: u32) -> Vec<Effect> {
        vec![Effect::Confirm(
            retry,
            t("Load the external file now? The local recovery copy will be kept.").into(),
        )]
    }
    pub fn shutdown(&mut self) {
        self.trigger.take();
        if let Some(done) = self.stopped.take() {
            // Only during application shutdown. Never wait for remote folders
            // or clipboard owners, which do not share the storage thread.
            if self.unsaved {
                let _ = done.recv_timeout(Duration::from_secs(2));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default, Clone)]
    struct Sample(String);

    impl Record for Sample {
        const NAME: &'static str = "conflict-fixture.dpapi";
        const LIMIT: usize = 65_536;
        fn encode(&self) -> Option<Vec<u8>> {
            super::super::protect(self.0.as_bytes(), true)
        }
        fn decode(bytes: &[u8]) -> Option<Self> {
            String::from_utf8(super::super::protect(bytes, false)?)
                .ok()
                .map(Self)
        }
    }

    fn settle(store: &mut Store<Sample>) {
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        loop {
            store.poll();
            if store.failed || (store.ready && !store.unsaved) {
                return;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn coalesced_edits_hold_the_exit_until_the_last_transaction_completes() {
        let mut store = Store::<Sample>::default();
        store.ready = true;
        let (tx, rx) = mpsc::sync_channel(1);
        store.trigger = Some(tx);
        store.data = Sample("one".into());
        store.changed();
        let first = rx.try_recv().unwrap();
        store.data = Sample("two".into());
        store.changed();
        store.data = Sample("three".into());
        store.changed();
        drop(first);
        assert!(PendingWrite::pending());
        let final_write = rx.try_recv().unwrap();
        assert!(rx.try_recv().is_err());
        assert_eq!(store.next.lock().unwrap().take().unwrap().1 .0, "three");
        std::thread::spawn(move || drop(final_write)).join().unwrap();
        assert!(!PendingWrite::pending());
    }

    #[test]
    fn new_file_publish_cannot_overwrite_a_concurrent_creator() {
        let dir = std::env::temp_dir().join(format!(
            "windock-first-save-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("Example.md");
        assert_eq!(
            create_if(&path, b"new", || {
                fs::write(&path, b"external").unwrap();
                true
            })
            .unwrap_err()
            .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&path).unwrap(), b"external");
        fs::remove_file(&path).unwrap();
        assert!(create_if(&path, b"cancelled", || false).is_err());
        assert!(!path.exists());
        create_if(&path, b"new", || true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn staged_restore_is_visible_only_after_success_and_cannot_replace_a_concurrent_edit() {
        for ok in [false, true] {
            let mut store = Store::<Sample>::default();
            store.data = Sample("existing".into());
            store.ready = true;
            let (signal, pending) = mpsc::sync_channel(1);
            let (tx, result) = mpsc::channel();
            store.trigger = Some(signal);
            store.replies = Some(result);
            assert!(store.stage(Sample("merged".into())));
            assert!(!store.stage(Sample("stale".into())));
            assert_eq!(store.data.0, "existing");
            drop(pending.try_recv().unwrap());
            let (revision, value) = store.next.lock().unwrap().take().unwrap();
            assert_eq!(value.0, "merged");
            let outcome = if ok {
                Ok(Save::Primary)
            } else {
                Err(io::ErrorKind::PermissionDenied.into())
            };
            tx.send(Reply::Saved(revision, outcome)).unwrap();
            store.poll();
            assert_eq!(store.data.0, if ok { "merged" } else { "existing" });
            assert!(!store.staging() && store.failed != ok);
        }
    }

    #[test]
    fn protected_recovery_preserves_external_data_and_reload_resumes_normal_saves() {
        let dir = PathBuf::from(crate::config::dir()).join("island");
        assert!(dir.starts_with(std::env::temp_dir()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(Sample::NAME);
        assert!(!path.exists());
        let mut store = Store::<Sample>::default();
        store.start(0);
        settle(&mut store);
        let external = Sample("outside".into()).encode().unwrap();
        fs::write(&path, &external).unwrap();
        store.data = Sample("local-only-synthetic-private-record".into());
        store.changed();
        settle(&mut store);
        assert!(store.failed && store.conflicted());
        let copy = dir.join(store.recovery.as_ref().unwrap());
        let bytes = fs::read(&copy).unwrap();
        assert!(!bytes
            .windows(store.data.0.len())
            .any(|w| w == store.data.0.as_bytes()));
        assert_eq!(Sample::decode(&bytes).unwrap().0, store.data.0);
        assert_eq!(fs::read(&path).unwrap(), external);
        store.retry(0);
        settle(&mut store);
        assert_eq!(store.data.0, "outside");
        assert!(store.ready && !store.failed && !store.conflicted());
        store.data = Sample("new changes".into());
        store.changed();
        settle(&mut store);
        assert_eq!(
            Sample::decode(&fs::read(&path).unwrap()).unwrap().0,
            "new changes"
        );
        assert_eq!(fs::read(&copy).unwrap(), bytes);
        store.shutdown();
        fs::remove_file(copy).unwrap();
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn local_replace_is_bounded_and_preserves_prior_data_on_error() {
        let dir = std::env::temp_dir().join(format!("windock-tools-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("fixture.md");
        replace(&path, b"first").unwrap();
        assert!(read_limited(&path, 4).is_err());
        assert_eq!(read_limited(&path, 5).unwrap(), b"first");
        assert!(replace(&dir.join("missing").join("bad.md"), b"other").is_err());
        replace(&path, "中文".as_bytes()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "中文");
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
