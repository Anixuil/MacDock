//! One writer owns PNG publication and removal. The frame loop changes only
//! the desired state; it never walks a directory or waits for a rename.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use tiny_skia::Pixmap;

pub(super) struct WriteJob {
    pub(super) key: isize,
    pub(super) pid: u32,
    pub(super) file: String,
    pub(super) img: Arc<Pixmap>,
}

enum Work {
    Write(WriteJob),
    Remove(isize),
}

// No entry means a previous run may have left a valid snapshot. Once this
// run touches a window, never fall back to older files during a replacement.
enum Disk {
    Remove,
    Blocked,
    Ready(PathBuf),
}

#[derive(Default)]
pub(super) struct Writes {
    pub(super) published: HashMap<isize, Weak<Pixmap>>,
    disk: HashMap<isize, Disk>,
    readers: HashMap<isize, Arc<()>>,
    running: bool,
    active: Option<isize>,
    pending: VecDeque<WriteJob>,
}

impl Writes {
    pub(super) fn durable(&self, key: isize, img: &Arc<Pixmap>) -> bool {
        self.published
            .get(&key)
            .is_some_and(|p| std::ptr::eq(p.as_ptr(), Arc::as_ptr(img)))
    }

    fn cancel(&mut self, key: isize) {
        if self.active == Some(key) {
            self.active = None;
        }
        self.pending.retain(|j| j.key != key);
        self.published.remove(&key);
        self.readers.remove(&key);
        // Coalesce repeated deletes by HWND. A new write replaces this marker
        // and is itself responsible for deleting all older versions.
        self.disk.insert(key, Disk::Remove);
    }

    fn enqueue(&mut self, job: WriteJob) {
        self.cancel(job.key);
        self.disk.insert(job.key, Disk::Blocked);
        self.pending.push_back(job);
        // A single full-resolution foreground frame may exceed the byte limit.
        while self.pending.len() > 4
            || (self.pending.len() > 1
                && self
                    .pending
                    .iter()
                    .map(|j| j.img.data().len())
                    .sum::<usize>()
                    > 24 << 20)
        {
            let old = self.pending.pop_front().unwrap();
            self.disk.insert(old.key, Disk::Remove);
        }
    }

    fn next(&mut self) -> Option<Work> {
        if let Some(job) = self.pending.pop_front() {
            self.active = Some(job.key);
            return Some(Work::Write(job));
        }
        if let Some((&key, state)) = self
            .disk
            .iter_mut()
            .find(|(_, state)| matches!(state, Disk::Remove))
        {
            *state = Disk::Blocked;
            self.active = Some(key);
            return Some(Work::Remove(key));
        }
        self.running = false;
        None
    }
}

pub(super) static WRITES: LazyLock<Mutex<Writes>> = LazyLock::new(Default::default);

fn submit(update: impl FnOnce(&mut Writes)) {
    {
        let Ok(mut q) = WRITES.lock() else { return };
        update(&mut q);
        if q.running {
            return;
        }
        q.running = true;
    }
    if std::thread::Builder::new()
        .name("persist".into())
        .spawn(write_snapshots)
        .is_err()
    {
        // Release pending image memory. Keep obsolete files invisible until
        // the next submission can retry cleanup.
        if let Ok(mut q) = WRITES.lock() {
            q.running = false;
            while let Some(job) = q.pending.pop_front() {
                q.disk.insert(job.key, Disk::Remove);
            }
        }
    }
}

pub(super) fn queue_write(job: WriteJob) {
    submit(|q| q.enqueue(job));
}

pub(super) fn forget(key: isize) {
    submit(|q| q.cancel(key));
}

pub(super) fn snap_dir() -> String {
    if cfg!(test) {
        return format!("{}\\snaps", crate::config::dir());
    }
    format!(
        "{}\\MacDock-Preview-V2\\snaps",
        std::env::var("LOCALAPPDATA").unwrap_or_default()
    )
}

fn snap_files(dir: &Path, key: isize) -> io::Result<Vec<PathBuf>> {
    let prefix = format!("{key}_");
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(&prefix)
            && name.strip_suffix(".png").is_some_and(|stem| {
                stem.split('_').count() == 6 && stem.split('_').all(|v| v.parse::<i64>().is_ok())
            })
        {
            paths.push(entry.path());
        }
    }
    Ok(paths)
}

/// Keep each caller's PID and geometry checks inside `load`. A concurrent
/// restore or a newer screenshot invalidates even an already-running decoder.
pub(super) fn read_current<T>(
    key: isize,
    load: impl FnOnce(Vec<PathBuf>) -> Option<T>,
) -> Option<T> {
    read_from(&WRITES, Path::new(&snap_dir()), key, load)
}

fn read_from<T>(
    store: &Mutex<Writes>,
    dir: &Path,
    key: isize,
    load: impl FnOnce(Vec<PathBuf>) -> Option<T>,
) -> Option<T> {
    let (ticket, known) = {
        let mut q = store.lock().ok()?;
        let known = match q.disk.get(&key) {
            Some(Disk::Blocked | Disk::Remove) => return None,
            Some(Disk::Ready(path)) => Some(path.clone()),
            None => None,
        };
        (q.readers.entry(key).or_default().clone(), known)
    };
    let paths = known
        .map(|p| vec![p])
        .unwrap_or_else(|| snap_files(dir, key).unwrap_or_default());
    let result = load(paths);
    let mut q = store.lock().ok()?;
    if !q.readers.get(&key).is_some_and(|t| Arc::ptr_eq(t, &ticket)) {
        return None;
    }
    if Arc::strong_count(&ticket) == 2 {
        q.readers.remove(&key);
    }
    result
}

fn remove_old(dir: &Path, key: isize, keep: Option<&Path>) -> bool {
    let paths = match snap_files(dir, key) {
        Ok(paths) => paths,
        Err(e) => return e.kind() == io::ErrorKind::NotFound,
    };
    let mut cleared = true;
    for file in paths {
        if keep == Some(file.as_path()) {
            continue;
        }
        if let Err(e) = fs::remove_file(file) {
            cleared &= e.kind() == io::ErrorKind::NotFound;
        }
    }
    cleared
}

fn process(
    store: &Mutex<Writes>,
    dir: &Path,
    work: Work,
    encode: impl FnOnce(&WriteJob, &Path) -> bool,
) {
    let (key, published) = match work {
        Work::Remove(key) => (key, None),
        Work::Write(job) => {
            let tmp = dir.join("encoding.part");
            let ready = encode(&job, &tmp) && store.lock().is_ok_and(|q| q.active == Some(job.key));
            let saved = ready && fs::rename(&tmp, &job.file).is_ok();
            if !saved {
                let _ = fs::remove_file(tmp);
            }
            (job.key, saved.then_some(job))
        }
    };
    // Only this worker changes files, so an older cleanup can never run after
    // the replacement is published. Never hold the frame loop's lock over I/O.
    let cleared = remove_old(dir, key, published.as_ref().map(|job| Path::new(&job.file)));
    let Ok(mut q) = store.lock() else { return };
    // A cancel between the pre-rename check and here leaves the next intent
    // in charge. No second work item starts until this function returns.
    if q.active.take() != Some(key) {
        return;
    }
    if let Some(job) = published {
        q.published.retain(|_, image| image.strong_count() > 0);
        q.published.insert(key, Arc::downgrade(&job.img));
        q.disk.insert(key, Disk::Ready(job.file.into()));
    } else if cleared {
        q.disk.remove(&key);
    }
}

fn write_snapshots() {
    let dir = PathBuf::from(snap_dir());
    let _ = fs::create_dir_all(&dir);
    loop {
        let work = {
            let Ok(mut q) = WRITES.lock() else { return };
            let Some(work) = q.next() else { return };
            work
        };
        process(&WRITES, &dir, work, |job, tmp| {
            let img = &job.img;
            crate::gfx::save_png(
                &tmp.to_string_lossy(),
                img.width(),
                img.height(),
                img.data(),
            ) && crate::shell::window_pid(super::hwnd_of(job.key)) == job.pid
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The file operations are real, but only in a new directory of synthetic
    // fixtures. A byte stands in for PNG data so the tests can pause encoding.
    struct Fixture {
        dir: PathBuf,
        store: Mutex<Writes>,
    }

    impl Fixture {
        fn new() -> Self {
            let id = windows::core::GUID::new().unwrap();
            let dir = std::env::temp_dir().join(format!("macdock-snaps-{id:?}"));
            fs::create_dir(&dir).unwrap();
            Self {
                dir,
                store: Mutex::default(),
            }
        }

        fn path(&self, key: isize) -> PathBuf {
            self.dir.join(format!("{key}_12_0_0_1_1.png"))
        }

        fn enqueue(&self, key: isize, img: &Arc<Pixmap>) {
            self.store.lock().unwrap().enqueue(WriteJob {
                key,
                pid: 12,
                file: self.path(key).to_string_lossy().into_owned(),
                img: img.clone(),
            });
        }

        fn next(&self) -> Work {
            self.store.lock().unwrap().next().unwrap()
        }

        fn process(&self, work: Work) {
            process(&self.store, &self.dir, work, |job, tmp| {
                fs::write(tmp, [job.img.data()[0]]).is_ok()
            });
        }

        fn pixel(&self, key: isize) -> Option<u8> {
            read_from(&self.store, &self.dir, key, |paths| {
                fs::read(paths.first()?).ok()?.first().copied()
            })
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            for key in [1, 2] {
                let _ = fs::remove_file(self.path(key));
            }
            let _ = fs::remove_file(self.dir.join("encoding.part"));
            let _ = fs::remove_dir(&self.dir);
        }
    }

    fn image(value: u8) -> Arc<Pixmap> {
        let mut p = Pixmap::new(1, 1).unwrap();
        p.data_mut().copy_from_slice(&[value, 0, 0, 255]);
        Arc::new(p)
    }

    #[test]
    fn snapshot_queue_cancels_stale_and_bounds_backlog() {
        let mut q = Writes {
            active: Some(1),
            ..Default::default()
        };
        let img = image(10);
        for key in [1, 2, 3, 4, 5, 3] {
            q.enqueue(WriteJob {
                key,
                pid: 1,
                file: String::new(),
                img: img.clone(),
            });
        }
        assert_eq!(q.active, None);
        assert_eq!(
            q.pending.iter().map(|j| j.key).collect::<Vec<_>>(),
            [2, 4, 5, 3]
        );
        q.published.insert(5, Arc::downgrade(&img));
        assert!(q.durable(5, &img));
        assert!(!q.durable(5, &Arc::new(img.as_ref().clone())));
        q.cancel(5);
        assert!(!q.durable(5, &img));
        assert_eq!(q.pending.len(), 3);
    }

    #[test]
    fn immediate_reminimize_survives_an_already_started_cleanup() {
        let f = Fixture::new();
        fs::write(f.path(1), [10]).unwrap();
        assert_eq!(f.pixel(1), Some(10));
        f.store.lock().unwrap().cancel(1);
        assert!(f.path(1).is_file());
        assert_eq!(f.pixel(1), None);
        let old_cleanup = f.next();
        let replacement = image(20);
        f.enqueue(1, &replacement);
        f.process(old_cleanup);
        f.process(f.next());
        assert!(f.store.lock().unwrap().durable(1, &replacement));
        // The cold-frame conversion releases the weak reference, not the file.
        f.store.lock().unwrap().published.remove(&1);
        assert_eq!(f.pixel(1), Some(20));
        assert!(f.store.lock().unwrap().next().is_none());
    }

    #[test]
    fn cancelled_encoding_and_decoding_cannot_publish_stale_pixels() {
        let f = Fixture::new();
        fs::write(f.path(1), [10]).unwrap();
        let result = read_from(&f.store, &f.dir, 1, |paths| {
            let pixels = fs::read(paths.first()?).ok()?;
            f.enqueue(1, &image(20));
            Some(pixels)
        });
        assert_eq!(result, None);
        process(&f.store, &f.dir, f.next(), |_, tmp| {
            fs::write(tmp, [20]).unwrap();
            f.store.lock().unwrap().cancel(1);
            f.enqueue(1, &image(30));
            true
        });
        assert_eq!(f.pixel(1), None);
        f.process(f.next());
        assert_eq!(f.pixel(1), Some(30));
        assert!(!f.dir.join("encoding.part").exists());
    }

    #[test]
    fn one_native_3k_frame_keeps_its_slot_and_evicted_files_are_invalidated() {
        let f = Fixture::new();
        fs::write(f.path(1), [10]).unwrap();
        fs::write(f.path(2), [20]).unwrap();
        let large = Arc::new(Pixmap::new(3120, 2080).unwrap());
        assert!(large.data().len() > 24 << 20);
        f.enqueue(1, &image(11));
        f.enqueue(2, &large);
        assert_eq!(f.store.lock().unwrap().pending.len(), 1);
        assert_eq!(f.pixel(1), None);
        assert_eq!(f.pixel(2), None);
        f.process(f.next());
        f.process(f.next());
        assert!(!f.path(1).exists());
        assert!(f.store.lock().unwrap().durable(2, &large));
        assert_eq!(f.pixel(2), Some(0));
    }

    #[test]
    fn failed_encoding_does_not_resurrect_a_previous_image() {
        let f = Fixture::new();
        fs::write(f.path(1), [10]).unwrap();
        fs::write(f.path(2), [20]).unwrap();
        f.enqueue(1, &image(11));
        process(&f.store, &f.dir, f.next(), |_, _| false);
        assert_eq!(f.pixel(1), None);
        assert_eq!(f.pixel(2), Some(20));
    }
}
