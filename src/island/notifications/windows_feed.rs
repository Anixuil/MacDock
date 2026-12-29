//! The WinRT consent prompt starts on the foreground UI thread. The MTA
//! worker can inspect permission and receive changes, but can never request
//! access. Do not fall back to reading the Windows notification database.
use super::super::api::wake;
use super::icons::{IconQueue, SourceIcons};
use super::inbox::{clean, App, Client, Notice, Policy, Stamp};
use super::telegram::Target;
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use windows::Foundation::{AsyncOperationCompletedHandler, AsyncStatus, IAsyncOperation, TypedEventHandler};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::UI::Notifications::Management::{
    UserNotificationListener, UserNotificationListenerAccessStatus as Permission,
};
use windows::UI::Notifications::{
    KnownNotificationBindings, NotificationKinds, UserNotification, UserNotificationChangedEventArgs,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Access {
    #[default]
    Idle,
    Asking,
    Starting,
    Allowed,
    Denied,
    Unsupported,
    Temporary,
}

fn classify(result: windows::core::Result<Permission>) -> Access {
    match result {
        Ok(Permission::Allowed) => Access::Allowed,
        Ok(Permission::Denied) => Access::Denied,
        Ok(_) => Access::Idle,
        Err(err) => match err.code().0 as u32 {
            0x8007_0005 => Access::Denied,
            0x8004_0154 | 0x8007_3d54 | 0x8007_3d55 | 0x8000_4001 | 0x8007_0032 => Access::Unsupported,
            _ => Access::Temporary,
        },
    }
}

pub(super) struct Prompt(IAsyncOperation<Permission>);

impl Prompt {
    pub(super) fn request(host: isize) -> Result<Self, Access> {
        let operation = UserNotificationListener::Current()
            .and_then(|l| l.RequestAccessAsync())
            .map_err(|err| classify(Err(err)))?;
        let completed = AsyncOperationCompletedHandler::<Permission>::new(move |_, _| {
            wake(host);
            Ok(())
        });
        // Polling on the regular frame tick is a fallback if the apartment
        // rejected a completion handler after displaying the system prompt.
        let _ = operation.SetCompleted(&completed);
        Ok(Self(operation))
    }

    pub(super) fn poll(&self) -> Option<Access> {
        if self.0.Status() == Ok(AsyncStatus::Started) {
            return None;
        }
        Some(classify(self.0.GetResults()))
    }
}

impl Drop for Prompt {
    fn drop(&mut self) {
        if self.0.Status() == Ok(AsyncStatus::Started) {
            let _ = self.0.Cancel();
        }
    }
}

pub(super) enum Update {
    State(Access),
    Batch { apps: Vec<App>, notices: Vec<Notice> },
}

#[derive(Default)]
struct Seen {
    keys: HashSet<Stamp>,
    order: VecDeque<Stamp>,
    baseline: bool,
}

impl Seen {
    fn remember(&mut self, key: Stamp) -> bool {
        if !self.keys.insert(key) {
            return false;
        }
        self.order.push_back(key);
        if self.order.len() > 4096 {
            if let Some(oldest) = self.order.pop_front() {
                self.keys.remove(&oldest);
            }
        }
        true
    }
}

fn identify(item: &UserNotification) -> Option<App> {
    let info = item.AppInfo().ok()?;
    let app_id = info.AppUserModelId().ok()?.to_string_lossy();
    let title = info
        .DisplayInfo()
        .and_then(|i| i.DisplayName())
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    App::from_id(&app_id, &title)
}

fn lines(item: &UserNotification, client: Client) -> windows::core::Result<Vec<String>> {
    let visual = item.Notification()?.Visual()?;
    let binding = visual.GetBinding(&KnownNotificationBindings::ToastGeneric()?)?;
    let tx = binding.GetTextElements()?;
    let mut out = Vec::new();
    for i in 0..tx.Size()?.min(9) {
        let raw = tx.GetAt(i).and_then(|element| element.Text());
        if i == 0 && client == Client::Telegram {
            // Preserve the first slot even when the title is empty or
            // inaccessible. Never promote the body to a public username.
            out.push(raw.map(|value| value.to_string_lossy()).unwrap_or_default());
        } else if let Ok(value) = raw {
            let value = clean(&value.to_string_lossy(), 2048);
            if !value.is_empty() {
                out.push(value);
            }
        }
    }
    Ok(out)
}

/// Recheck the selected Windows notification on the worker immediately
/// before launch. A removed or replaced toast must not resolve a chat.
pub(super) fn current_telegram(target: &Target) -> bool {
    let Ok(listener) = UserNotificationListener::Current() else {
        return false;
    };
    if classify(listener.GetAccessStatus()) != Access::Allowed {
        return false;
    }
    let Ok(item) = listener.GetNotification(target.stamp.id) else {
        return false;
    };
    let (Ok(id), Ok(time), Some(app)) = (item.Id(), item.CreationTime(), identify(&item)) else {
        return false;
    };
    if !target.matches(
        &app,
        Stamp {
            id,
            created: time.UniversalTime,
        },
    ) {
        return false;
    }
    let title = item
        .Notification()
        .and_then(|notification| notification.Visual())
        .and_then(|visual| visual.GetBinding(&KnownNotificationBindings::ToastGeneric()?))
        .and_then(|binding| binding.GetTextElements())
        .and_then(|texts| texts.GetAt(0))
        .and_then(|element| element.Text());
    title.is_ok_and(|value| target.matches_title(&value.to_string_lossy()))
        && classify(listener.GetAccessStatus()) == Access::Allowed
}

fn snapshot(
    listener: &UserNotificationListener,
    policy: &Policy,
    stop: &AtomicBool,
    seen: &mut Seen,
) -> Result<Update, Access> {
    let op = listener
        .GetNotificationsAsync(NotificationKinds::Toast)
        .map_err(|e| classify(Err(e)))?;
    let until = Instant::now() + Duration::from_secs(10);
    while op.Status() == Ok(AsyncStatus::Started) {
        if stop.load(Ordering::Acquire) || Instant::now() >= until {
            let _ = op.Cancel();
            return Err(Access::Temporary);
        }
        thread::sleep(Duration::from_millis(40));
    }
    let items = op.GetResults().map_err(|e| classify(Err(e)))?;
    let mut apps = Vec::new();
    let mut notices = Vec::new();
    let count = items.Size().map_err(|_| Access::Temporary)?.min(2048);
    for i in 0..count {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let Ok(notification) = items.GetAt(i) else {
            continue;
        };
        let (Ok(id), Ok(time)) = (notification.Id(), notification.CreationTime()) else {
            continue;
        };
        let stamp = Stamp {
            id,
            created: time.UniversalTime,
        };
        // AppInfo can be expensive. Ask only for unseen (id, creation time)
        // pairs, not every item on every reconciliation.
        if !seen.remember(stamp) {
            continue;
        }
        let Some(app) = identify(&notification) else {
            continue;
        };
        if !apps.iter().any(|existing: &App| existing.id == app.id) {
            apps.push(app.clone());
        }
        // No history replay on startup/reconnect and no body read for apps
        // the user has not selected. No links or images are dereferenced.
        if !seen.baseline || !policy.accepts(&app) {
            continue;
        }
        let body = if policy.messages {
            lines(&notification, app.client).unwrap_or_default()
        } else {
            Vec::new()
        };
        notices.push(Notice::from_toast(app, stamp, &body));
    }
    let permission = classify(listener.GetAccessStatus());
    if permission != Access::Allowed {
        return Err(permission);
    }
    seen.baseline = true;
    notices.sort_by_key(|item| item.stamp.map(|stamp| stamp.created));
    Ok(Update::Batch { apps, notices })
}

pub(super) struct Feed {
    pub updates: Receiver<Update>,
    icons: Arc<SourceIcons>,
    stop: Arc<AtomicBool>,
    poke: SyncSender<()>,
    worker: thread::JoinHandle<()>,
}

impl Feed {
    pub(super) fn start(host: isize, policy: Policy) -> Option<Self> {
        let (notify, updates) = mpsc::sync_channel::<Update>(8);
        let (poke, changes) = mpsc::sync_channel::<()>(1);
        let signal = poke.clone();
        let icons = Arc::new(SourceIcons::default());
        let worker_icons = icons.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let worker = thread::Builder::new()
            .name("island-notifications".into())
            .spawn(move || {
                let send = |update| {
                    if !cancel.load(Ordering::Acquire) && notify.send(update).is_ok() {
                        wake(host);
                    }
                };
                // SAFETY: this is a new, dedicated MTA thread. Listener and
                // subscription are dropped before RoUninitialize.
                let result = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
                if result.is_err() {
                    send(Update::State(Access::Unsupported));
                    return;
                }
                let outcome = listen(&policy, &cancel, &changes, signal, &send, host, &worker_icons);
                if let Err(access) = outcome {
                    send(Update::State(access));
                }
                unsafe {
                    RoUninitialize();
                }
            })
            .ok()?;
        Some(Self {
            updates,
            icons,
            stop,
            poke,
            worker,
        })
    }

    /// 按实际来源读取后台完成的图标。缓存随本次订阅释放，撤权后不会传给下一次订阅。
    pub(super) fn icon(&self, app_id: &str) -> Option<Arc<tiny_skia::Pixmap>> {
        self.icons.get(app_id)
    }

    pub(super) fn refresh(&self) {
        let _ = self.poke.try_send(());
    }
    pub(super) fn stopped(&self) -> bool {
        self.worker.is_finished()
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.refresh();
    }
}

fn listen(
    policy: &Policy,
    stop: &AtomicBool,
    changes: &Receiver<()>,
    signal: SyncSender<()>,
    send: &impl Fn(Update),
    host: isize,
    icons: &SourceIcons,
) -> Result<(), Access> {
    let listener = UserNotificationListener::Current().map_err(|e| classify(Err(e)))?;
    let access = classify(listener.GetAccessStatus());
    if access != Access::Allowed {
        return Err(access);
    }
    let handler =
        TypedEventHandler::<UserNotificationListener, UserNotificationChangedEventArgs>::new(move |_, _| {
            let _ = signal.try_send(());
            Ok(())
        });
    let subscription = listener.NotificationChanged(&handler).ok();
    let interval = Duration::from_secs(if subscription.is_some() { 60 } else { 15 });
    let mut seen = Seen::default();
    let mut pending_icons = IconQueue::default();
    let mut refresh = true;
    let mut next = Instant::now();
    let mut last = Access::Starting;
    let outcome = loop {
        if stop.load(Ordering::Acquire) {
            break Ok(());
        }
        let access = classify(listener.GetAccessStatus());
        if access != Access::Allowed {
            break Err(access);
        }
        if refresh || Instant::now() >= next {
            match snapshot(&listener, policy, stop, &mut seen) {
                Ok(batch) => {
                    if last != Access::Allowed {
                        send(Update::State(Access::Allowed));
                        last = Access::Allowed;
                    }
                    if let Update::Batch { apps, notices } = &batch {
                        if !apps.is_empty() || !notices.is_empty() {
                            pending_icons.enqueue(notices, policy);
                            send(batch);
                        }
                    }
                }
                Err(Access::Temporary) => {
                    if last != Access::Temporary {
                        send(Update::State(Access::Temporary));
                    }
                    last = Access::Temporary;
                }
                Err(reason) => break Err(reason),
            }
            next = Instant::now()
                + if last == Access::Temporary {
                    Duration::from_secs(10)
                } else {
                    interval
                };
        }
        // 首次收取先交付通知，图标完成后单独唤醒。每次查询间优先处理系统的新批次。
        if last == Access::Allowed && pending_icons.pending() {
            let allowed =
                || !stop.load(Ordering::Acquire) && classify(listener.GetAccessStatus()) == Access::Allowed;
            if pending_icons.resolve_one(icons, allowed) {
                wake(host);
            }
            refresh = changes.try_recv().is_ok();
            continue;
        }
        // GetAccessStatus is cheap. Check independently of incoming toasts
        // so revocation is honored even when the desktop is idle.
        refresh = match changes.recv_timeout(Duration::from_secs(3)) {
            Ok(()) => true,
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => break Ok(()),
        };
    };
    if let Some(token) = subscription {
        let _ = listener.RemoveNotificationChanged(token);
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_reused_by_windows_only_counts_with_a_new_creation_time() {
        let mut seen = Seen::default();
        let stamp = Stamp { id: 9, created: 100 };
        assert!(seen.remember(stamp));
        assert!(!seen.remember(stamp));
        assert!(seen.remember(Stamp {
            created: 101,
            ..stamp
        }));
        assert_eq!(seen.keys.len(), 2);
    }

    #[test]
    fn unspecified_and_denied_are_not_access_grants() {
        assert_eq!(classify(Ok(Permission::Unspecified)), Access::Idle);
        assert_eq!(classify(Ok(Permission::Denied)), Access::Denied);
        assert_eq!(classify(Ok(Permission::Allowed)), Access::Allowed);
    }
}
