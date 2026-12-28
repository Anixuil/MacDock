//! Encrypted, opt-in local history. WinDock never calls the Windows API
//! that clears the Action Center. No message is stored in general settings.
use super::super::api::wake;
use super::inbox::{App, Notice, Stamp, HISTORY_LIMIT};
use crate::island::exit::PendingWrite;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

const LIMIT: u64 = 4 * 1024 * 1024;

fn encode(items: &[Notice], messages: bool) -> io::Result<Vec<u8>> {
    let rows: Vec<_> = items
        .iter()
        .filter(|item| item.persistent())
        .take(HISTORY_LIMIT)
        .filter_map(|item| {
            let key = item.stamp?;
            Some(json!({
                "app":item.app.id, "name":item.app.name,
                "id":key.id, "created":key.created,
                "title":if messages { item.title.as_str() } else { "" },
                "body":if messages { item.body.as_str() } else { "" },
            }))
        })
        .collect();
    Ok(serde_json::to_vec(&json!({"version":1,"items":rows}))?)
}

fn decode(bytes: &[u8], messages: bool) -> io::Result<Vec<Notice>> {
    let doc: Value = serde_json::from_slice(bytes)?;
    let Some(rows) = doc["items"].as_array().filter(|_| doc["version"] == 1) else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    Ok(rows
        .iter()
        .take(HISTORY_LIMIT)
        .filter_map(|v| {
            let app = App::from_id(v["app"].as_str()?, v["name"].as_str()?)?;
            let id = u32::try_from(v["id"].as_u64()?).ok()?;
            let created = v["created"].as_i64().filter(|time| *time > 0)?;
            let lines = if messages {
                vec![v["title"].as_str()?.to_owned(), v["body"].as_str()?.to_owned()]
            } else {
                Vec::new()
            };
            Notice::from_toast(app, Stamp { id, created }, &lines).restored()
        })
        .collect())
}

fn protect(input: &mut [u8], encode: bool) -> io::Result<Vec<u8>> {
    if input.is_empty() || input.len() as u64 > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let data = CRYPT_INTEGER_BLOB {
        cbData: input.len() as u32,
        pbData: input.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: the input and optional entropy live until DPAPI returns. Copy
    // its output before clearing and freeing the Windows-allocated memory.
    unsafe {
        let mut purpose = *b"WinDock.Island.NotificationHistory.v1";
        let entropy = CRYPT_INTEGER_BLOB {
            cbData: purpose.len() as u32,
            pbData: purpose.as_mut_ptr(),
        };
        if encode {
            CryptProtectData(
                &data,
                PCWSTR::null(),
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )?;
        } else {
            CryptUnprotectData(
                &data,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )?;
        }
        if output.pbData.is_null() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let buffer = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let result = buffer.to_vec();
        buffer.fill(0);
        let _ = LocalFree(HLOCAL(output.pbData.cast()));
        Ok(result)
    }
}

fn load(path: &Path, messages: bool) -> io::Result<Vec<Notice>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 || metadata.len() > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
    let mut raw = protect(&mut bytes, false)?;
    let result = decode(&raw, messages);
    raw.fill(0);
    result
}

fn clear(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn store(path: &Path, items: &[Notice], messages: bool) -> io::Result<()> {
    if items.is_empty() {
        return clear(path);
    }
    let mut data = encode(items, messages)?;
    let cipher = protect(&mut data, true)?;
    data.fill(0);
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    let temp = path.with_extension(format!("{}-{}.tmp", std::process::id(), super::inbox::token()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(&temp)?;
    let result = (|| {
        file.write_all(&cipher)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

pub(super) enum Task {
    Load(u32, bool),
    Save(Vec<Notice>, bool),
    Clear,
}

pub(super) enum Update {
    Restored(u32, Result<Vec<Notice>, ()>),
    Written(bool),
    Cleared(bool),
}

type Envelope = (Task, Option<PendingWrite>);
type Queue = Arc<Mutex<VecDeque<Envelope>>>;

pub(super) struct Store {
    pub results: Receiver<Update>,
    pending: Queue,
    signal: Sender<()>,
}

impl Store {
    pub(super) fn start(host: isize) -> Option<Self> {
        let (send, results) = mpsc::channel();
        let (signal, wakeup) = mpsc::channel();
        let pending = Queue::default();
        let current = pending.clone();
        thread::Builder::new()
            .name("island-notice-history".into())
            .spawn(move || {
                let path = PathBuf::from(crate::config::dir())
                    .join("island")
                    .join("notifications.bin");
                while wakeup.recv().is_ok() {
                    let Some((task, write)) = current.lock().unwrap_or_else(|e| e.into_inner()).pop_front()
                    else {
                        continue;
                    };
                    let outcome = match task {
                        Task::Load(id, messages) => {
                            Update::Restored(id, load(&path, messages).map_err(|_| ()))
                        }
                        Task::Save(rows, messages) => Update::Written(store(&path, &rows, messages).is_ok()),
                        Task::Clear => Update::Cleared(clear(&path).is_ok()),
                    };
                    drop(write);
                    if send.send(outcome).is_ok() {
                        wake(host);
                    }
                }
            })
            .ok()?;
        Some(Self {
            results,
            pending,
            signal,
        })
    }

    /// A reconnect may request a load while an explicit deletion is still
    /// queued. Only supersede like operations, and never lose a pending clear.
    pub(super) fn submit(&self, task: Task) -> bool {
        let mut next = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((previous, _)) = next.back_mut() {
            if matches!(
                (&task, &*previous),
                (Task::Save(..), Task::Save(..)) | (Task::Load(..), Task::Load(..))
            ) {
                // The replacement inherits the pending job's signal and guard.
                *previous = task;
                return true;
            }
        }
        let write = (!matches!(&task, Task::Load(..))).then(PendingWrite::new);
        if matches!(task, Task::Clear) {
            next.clear();
        }
        next.push_back((task, write));
        if self.signal.send(()).is_err() {
            next.clear();
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::island::api::{Context, Page};
    use crate::island::notifications::{inbox::Client, Access, Notifications, Policy};
    use std::time::Instant;

    fn synthetic(id: u32) -> Notice {
        Notice::from_toast(
            App::from_id("example.app", "Example").unwrap(),
            Stamp {
                id,
                created: 133_000_000_000_000_000 + i64::from(id),
            },
            &[format!("example {id}")],
        )
    }

    // No worker or Windows listener. Inspect only queued commands and inject
    // synthetic replies to cover settings changes while a load is outstanding.
    fn simulated() -> (Notifications, Sender<Update>, Queue, Receiver<()>) {
        let (reply, results) = mpsc::channel();
        let (signal, wakeup) = mpsc::channel();
        let pending = Queue::default();
        let mut notices = Notifications::default();
        notices.access = Access::Allowed;
        notices.storage = Some(Store {
            results,
            pending: pending.clone(),
            signal,
        });
        (notices, reply, pending, wakeup)
    }

    fn context(settings: &Value) -> Context<'_> {
        Context {
            host: 0,
            window: 0,
            page: Some(Page::Notifications),
            settings,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        }
    }

    #[test]
    fn coalescing_and_clearing_history_keep_only_the_writes_that_can_finish() {
        let (notices, _reply, pending, wakeup) = simulated();
        let store = notices.storage.as_ref().unwrap();
        assert!(store.submit(Task::Load(1, false)));
        assert!(store.submit(Task::Load(2, false)));
        assert!(!PendingWrite::pending());
        assert!(matches!(
            pending.lock().unwrap().pop_front(),
            Some((Task::Load(2, _), None))
        ));
        assert!(store.submit(Task::Save(vec![], true)));
        assert!(store.submit(Task::Save(vec![], false)));
        assert!(PendingWrite::pending());
        assert_eq!(pending.lock().unwrap().len(), 1);
        let Some((Task::Save(_, false), Some(active))) = pending.lock().unwrap().pop_front() else {
            panic!()
        };
        assert!(store.submit(Task::Save(vec![], false)));
        assert!(store.submit(Task::Load(3, false)));
        assert!(store.submit(Task::Clear));
        assert_eq!(pending.lock().unwrap().len(), 1);
        let Some((Task::Clear, Some(clear))) = pending.lock().unwrap().pop_front() else {
            panic!()
        };
        drop(active);
        assert!(PendingWrite::pending());
        std::thread::spawn(move || drop(clear)).join().unwrap();
        assert!(!PendingWrite::pending());
        drop(wakeup);
        assert!(!store.submit(Task::Clear));
        assert!(pending.lock().unwrap().is_empty() && !PendingWrite::pending());
    }

    #[test]
    fn paused_notifications_never_enter_a_later_save_or_evict_saved_records() {
        let (mut notices, _reply, pending, _wakeup) = simulated();
        let settings =
            json!({"notifications":true, "notice_connected":true, "messages":true, "history":true});
        let ctx = context(&settings);
        notices.policy = Policy::read(&ctx);
        notices.history_loaded = true;
        let now = Instant::now();
        notices.inbox.push(synthetic(1), &notices.policy, now, true);
        notices.history(&ctx, &mut vec![]);
        pending.lock().unwrap().clear();
        notices.policy.history = false;
        for id in 2..=HISTORY_LIMIT as u32 + 3 {
            notices.inbox.push(synthetic(id), &notices.policy, now, true);
        }
        notices.history(&ctx, &mut vec![]);
        assert!(pending.lock().unwrap().is_empty());
        notices.policy.history = true;
        notices.inbox.push(synthetic(900), &notices.policy, now, true);
        notices.history(&ctx, &mut vec![]);
        let Some((Task::Save(rows, true), _write)) = pending.lock().unwrap().pop_front() else {
            panic!()
        };
        let saved = decode(&encode(&rows, true).unwrap(), true).unwrap();
        assert_eq!(
            saved.iter().map(|n| n.title.as_str()).collect::<Vec<_>>(),
            ["example 900", "example 1"]
        );
    }

    #[test]
    fn deleting_while_paused_survives_a_queued_reconnect_and_ignores_old_loads() {
        let (mut notices, reply, pending, _wakeup) = simulated();
        let settings =
            json!({"notifications":true, "notice_connected":true, "messages":true, "history":true});
        let ctx = context(&settings);
        notices.policy = Policy::read(&ctx);
        notices.history(&ctx, &mut vec![]);
        let Some((Task::Load(first, true), None)) = pending.lock().unwrap().pop_front() else {
            panic!()
        };
        let old = synthetic(1).restored().unwrap();
        let id = old.id;
        reply
            .send(Update::Restored(first, Ok(vec![old.clone()])))
            .unwrap();
        notices.history(&ctx, &mut vec![]);
        notices.policy.history = false;
        notices.inbox.delete(id);
        notices.history(&ctx, &mut vec![]);
        notices.reset_windows(&ctx);
        notices.policy.history = true;
        notices.history(&ctx, &mut vec![]);
        let mut tasks = pending.lock().unwrap();
        assert!(matches!(tasks.pop_front(), Some((Task::Save(rows, true), Some(_))) if rows.is_empty()));
        let Some((Task::Load(next, true), None)) = tasks.pop_front() else {
            panic!()
        };
        drop(tasks);
        assert_ne!(first, next);
        reply.send(Update::Restored(first, Ok(vec![old]))).unwrap();
        reply.send(Update::Restored(next, Ok(Vec::new()))).unwrap();
        notices.history(&ctx, &mut vec![]);
        assert!(notices.inbox.items.is_empty() && notices.history_loaded);
    }

    #[test]
    fn local_history_excludes_chat_mirrors_and_private_text_when_disabled() {
        let key = Stamp {
            id: 21,
            created: 133_000_000_000_000_000,
        };
        let text = vec!["Sensitive example".to_owned(), "Body example".to_owned()];
        let rows = [
            Notice::from_toast(App::from_id("Example", "Sample").unwrap(), key, &text)
                .restored()
                .unwrap(),
            Notice::from_toast(App::from_id("QQ", "QQ").unwrap(), key, &text),
            Notice::from_flash(Client::WeChat, 1, 2, 3),
        ];
        let bytes = encode(&rows, false).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("example"));
        let restored = decode(&bytes, true).unwrap();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].body, "");
        assert!(!restored[0].unread);
        let serialized = encode(&rows, true).unwrap();
        assert_eq!(decode(&serialized, true).unwrap()[0].title, "Sensitive example");
        assert_eq!(decode(&serialized, false).unwrap()[0].title, "");
    }

    #[test]
    fn malformed_or_newer_history_is_not_reset_automatically() {
        assert!(decode(br#"{"version":2,"items":[]}"#, false).is_err());
        assert!(decode(b"partial", true).is_err());
    }
}
