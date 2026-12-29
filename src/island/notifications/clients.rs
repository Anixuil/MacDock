//! A shell flash can identify a window and its process, never a sender.
//! Notification text and launch arguments are never used as targets.
use super::super::api::wake;
use super::focus::{Source, Window};
use super::inbox::{windows_time_now, App, Client, Notice};
use super::telegram;
use crate::{shell, tray, wechat};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;
use std::time::Instant;
use windows::core::{HSTRING, PCWSTR};
use windows::ApplicationModel::AppInfo;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_LOCAL_SERVER};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Shell::{ApplicationActivationManager, IApplicationActivationManager, AO_NOERRORUI};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetForegroundWindow, GA_ROOTOWNER, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_USER,
};

pub(super) const FLASH: u32 = 0x8006;
pub(super) const ACTIVATE: u32 = 4;
pub(super) const ACTIVATE_FULL: u32 = 0x8004;
pub(super) const DESTROY: u32 = 2;

enum Task {
    Flash {
        hwnd: isize,
        pid: u32,
        created: i64,
        observed: Instant,
    },
    Foreground(Source),
    Open {
        id: u32,
        app: App,
        window: Option<(isize, u32)>,
    },
    Settings,
    Telegram(telegram::Launch),
}

pub(super) enum Update {
    Flash(Notice),
    Seen(Source),
    Window(u32, isize, u32),
    WeChat(u32, wechat::Session),
    Ambiguous(u32),
    Launched(u32),
    Missing(u32),
    Telegram(u32, telegram::Outcome),
}

fn identify(hwnd: isize, pid: u32) -> Option<Client> {
    if pid == 0 || pid == std::process::id() || shell::window_pid(HWND(hwnd as _)) != pid {
        return None;
    }
    let client = Client::process(&shell::exe_name(pid)?);
    (client != Client::Other).then_some(client)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Match {
    Exact(isize, u32),
    Single(isize, u32),
    Ambiguous,
    Missing,
}

fn choose_window(app: &App, preferred: Option<(isize, u32)>, windows: &[shell::AppWindow]) -> Match {
    let mut candidates = windows
        .iter()
        .filter(|window| {
            if preferred.is_some_and(|(_, pid)| window.pid != pid) {
                return false;
            }
            let matches_app = [&window.aumid, &window.window_aumid]
                .into_iter()
                .flatten()
                .any(|aumid| aumid.eq_ignore_ascii_case(&app.id));
            let known_process = app.client != Client::Other
                && window
                    .exe
                    .as_deref()
                    .is_some_and(|path| Client::process(path) == app.client);
            matches_app || known_process
        })
        .map(|window| (window.hwnd.0 as isize, window.pid));
    if let Some((hwnd, pid)) = preferred {
        if candidates.clone().any(|v| v == (hwnd, pid)) {
            return Match::Exact(hwnd, pid);
        }
    }
    match (candidates.next(), candidates.next()) {
        (Some((hwnd, pid)), None) => Match::Single(hwnd, pid),
        (Some(_), Some(_)) => Match::Ambiguous,
        _ => Match::Missing,
    }
}

fn resolve(id: u32, app: &App, window: Option<(isize, u32)>, initialized: bool) -> Update {
    let windows = shell::Shell::default().switcher_windows();
    let choice = choose_window(app, window, &windows);
    if let Match::Exact(hwnd, pid) = choice {
        return Update::Window(id, hwnd, pid);
    }
    // A visible WeChat window may belong to a different account. Inspect
    // hidden main windows and tray receivers before deciding it is unique.
    if app.client == Client::WeChat {
        if let Some(session) = wechat::for_notification(window.map(|(_, pid)| pid)) {
            return Update::WeChat(id, session);
        }
    }
    match choice {
        Match::Single(hwnd, pid) | Match::Exact(hwnd, pid) => Update::Window(id, hwnd, pid),
        Match::Ambiguous => Update::Ambiguous(id),
        Match::Missing if window.is_none() && initialized && launch_package(app) => Update::Launched(id),
        Match::Missing => Update::Missing(id),
    }
}

/// Revalidate on the UI thread. A minimized window still belongs to the
/// application and needs a restore before foreground activation.
pub(super) fn activate(hwnd: isize, pid: u32) -> bool {
    let h = HWND(hwnd as _);
    if !shell::dock_target(h, pid) {
        return false;
    }
    if shell::visible_target(h, pid) {
        shell::activate_visible(h, pid);
    } else {
        shell::activate(h);
    }
    true
}

pub(super) fn foreground(pid: u32, window: Option<isize>) -> bool {
    // An owned modal dialog can receive focus on behalf of its main window.
    let front = unsafe { GetForegroundWindow() };
    shell::visible_target(front, pid)
        && window.is_none_or(|h| {
            front.0 as isize == h || unsafe { GetAncestor(front, GA_ROOTOWNER) }.0 as isize == h
        })
}

fn launch_package(app: &App) -> bool {
    // Use only an AppInfo identity verified by Windows. Never treat a
    // display name, text node, attachment or user-entered rule as a URI.
    if !app.id.contains('!') || app.id.starts_with("shell.") {
        return false;
    }
    let Ok(info) = AppInfo::GetFromAppUserModelId(&HSTRING::from(&app.id)) else {
        return false;
    };
    if !info.AppUserModelId().is_ok_and(|v| v.to_string_lossy() == app.id) {
        return false;
    }
    let id = shell::wide(&app.id);
    // SAFETY: COM is initialized on this worker and the validated AUMID
    // remains alive. No notification-provided launch arguments are passed.
    unsafe {
        let manager: windows::core::Result<IApplicationActivationManager> =
            CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER);
        manager
            .and_then(|m| m.ActivateApplication(PCWSTR(id.as_ptr()), PCWSTR::null(), AO_NOERRORUI))
            .is_ok()
    }
}

/// WinDock already owns a verified notification area registration when it
/// hosts the tray. Stay on the UI thread to access that thread-local list.
pub(super) fn open_tray(client: Client, source_pid: Option<u32>) -> Option<u32> {
    if client == Client::Other {
        return None;
    }
    tray::with_icons(|icons| {
        let icons = icons?;
        let mut matches = icons.iter().filter(|icon| {
            if !icon.active() || icon.callback < WM_USER {
                return false;
            }
            let hwnd = icon.hwnd as isize;
            let pid = shell::window_pid(HWND(hwnd as _));
            source_pid.is_none_or(|source| source == pid) && identify(hwnd, pid) == Some(client)
        });
        let icon = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let pid = shell::window_pid(HWND(icon.hwnd as usize as _));
        if source_pid.is_some_and(|source| source != pid) || identify(icon.hwnd as isize, pid) != Some(client) {
            return None;
        }
        tray::send_mouse(icon, WM_LBUTTONDBLCLK);
        tray::send_mouse(icon, WM_LBUTTONUP);
        Some(pid)
    })
}

pub(super) struct Clients {
    tx: SyncSender<Task>,
    pub updates: Receiver<Update>,
}

impl Clients {
    pub(super) fn new(host: isize) -> Option<Self> {
        let (tx, tasks) = mpsc::sync_channel(64);
        let (results, updates) = mpsc::channel();
        thread::Builder::new()
            .name("island-message-apps".into())
            .spawn(move || {
                // SAFETY: one matching uninitialize if this thread initialized.
                let initialized = unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() };
                while let Ok(task) = tasks.recv() {
                    let event = match task {
                        Task::Flash { hwnd, pid, created, observed } => {
                            let Some(client) = identify(hwnd, pid) else {
                                continue;
                            };
                            if !Client::IM.contains(&client) {
                                continue;
                            }
                            Update::Flash(Notice::from_shell_event(client, hwnd, pid, created, observed))
                        }
                        Task::Foreground(source) => Update::Seen(source.identify(initialized)),
                        Task::Open { id, app, window } => resolve(id, &app, window, initialized),
                        Task::Telegram(request) => Update::Telegram(request.token, request.open(initialized)),
                        Task::Settings => {
                            shell::launch("ms-settings:privacy-notifications");
                            continue;
                        }
                    };
                    if results.send(event).is_err() {
                        break;
                    }
                    wake(host);
                }
                if initialized {
                    unsafe {
                        RoUninitialize();
                    }
                }
            })
            .ok()?;
        Some(Self { tx, updates })
    }

    pub(super) fn flash(&self, hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        let pid = shell::window_pid(HWND(hwnd as _));
        let _ = self.tx.try_send(Task::Flash {
            hwnd,
            pid,
            created: windows_time_now(),
            observed: Instant::now(),
        });
    }

    pub(super) fn focus(&self, window: Window, initial: bool) -> bool {
        self.tx.try_send(Task::Foreground(Source::new(window, initial))).is_ok()
    }

    pub(super) fn open(&self, notice: &Notice) -> bool {
        self.tx
            .try_send(Task::Open {
                id: notice.id,
                app: notice.app.clone(),
                window: notice.window,
            })
            .is_ok()
    }

    pub(super) fn settings(&self) -> bool {
        self.tx.try_send(Task::Settings).is_ok()
    }

    pub(super) fn open_chat(&self, request: telegram::Launch) -> bool {
        self.tx.try_send(Task::Telegram(request)).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(hwnd: isize, pid: u32, exe: &str) -> shell::AppWindow {
        shell::AppWindow {
            hwnd: HWND(hwnd as _),
            pid,
            exe: Some(exe.into()),
            aumid: None,
            window_aumid: None,
            profile_directory: None,
            relaunch: None,
            title: "WeChat".into(),
        }
    }

    #[test]
    fn original_window_wins_and_other_accounts_are_never_substituted() {
        let app = App::flash(Client::WeChat);
        let candidates = [
            window(12, 7, "Weixin.exe"),
            window(15, 8, "WeChat.exe"),
            window(20, 7, "Weixin.exe"),
        ];
        assert_eq!(choose_window(&app, None, &candidates), Match::Ambiguous);
        assert_eq!(choose_window(&app, Some((20, 7)), &candidates), Match::Exact(20, 7));
        assert_eq!(choose_window(&app, Some((12, 8)), &candidates), Match::Single(15, 8));
        assert_eq!(choose_window(&app, Some((12, 9)), &candidates), Match::Missing);
    }

    #[test]
    fn lookalike_titles_and_recycled_handles_are_not_app_identities() {
        let other = App::from_id("Example.Package!Main", "WeChat").unwrap();
        let mut windows = [window(10, 5, "WeChatAppEx.exe")];
        assert_eq!(choose_window(&other, None, &windows), Match::Missing);
        let wechat = App::flash(Client::WeChat);
        assert_eq!(choose_window(&wechat, Some((10, 5)), &windows), Match::Missing);
        windows[0].window_aumid = Some("example.package!main".into());
        assert_eq!(choose_window(&other, None, &windows), Match::Single(10, 5));
    }
}
