//! 区分用户切换应用和灵动岛发起的打开操作。所有已读变更都在主循环内完成。
use super::inbox::{windows_time_now, App, Client, Inbox, Notice};
use super::{Notifications, ACTIVATION_TIMEOUT};
use crate::{shell, wechat};
use std::time::Instant;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetForegroundWindow, IsHungAppWindow, GA_ROOTOWNER,
};

/// 同一进程可拥有多个浏览器应用窗口。窗口标识优先于进程标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Window {
    pub hwnd: isize,
    pub pid: u32,
}

impl Window {
    /// 忽略灵动岛自身和短暂无焦点状态。模态对话框沿用同进程的主窗口。
    fn current() -> Option<Self> {
        let front = unsafe { GetForegroundWindow() };
        let pid = shell::window_pid(front);
        if pid == std::process::id() || !shell::visible_target(front, pid) {
            return None;
        }
        let owner = unsafe { GetAncestor(front, GA_ROOTOWNER) };
        let window = if shell::visible_target(owner, pid) { owner } else { front };
        Some(Self { hwnd: window.0 as isize, pid })
    }
}

/// observed 为切换发生的时刻。后台解析身份期间到达的新记录不属于本次已读范围。
#[derive(Clone)]
pub(super) struct Source {
    window: Window,
    initial: bool,
    client: Client,
    app_id: Option<String>,
    ambiguous: bool,
    observed: Instant,
    activated_at: i64,
}

impl Source {
    pub(super) fn new(window: Window, initial: bool) -> Self {
        Self {
            window,
            initial,
            client: Client::Other,
            app_id: None,
            ambiguous: false,
            observed: Instant::now(),
            activated_at: windows_time_now(),
        }
    }

    /// 只在后台查询窗口和进程身份。未识别的外部窗口也表示已离开上一个来源。
    pub(super) fn identify(mut self, initialized: bool) -> Self {
        let hwnd = HWND(self.window.hwnd as _);
        let pid = self.window.pid;
        if shell::window_pid(hwnd) != pid || unsafe { IsHungAppWindow(hwnd) }.as_bool() {
            return self;
        }
        let (exe, process_app_id) = shell::Shell::default().process_info(pid);
        let client = exe.as_deref().map(Client::process).unwrap_or_default();
        let app_id = if initialized { shell::window_aumid(hwnd) } else { None }.or(process_app_id);
        // 微信的其他账号可能只在托盘中，不能仅凭唯一一个可见窗口认定账号。
        let ambiguous = client == Client::WeChat
            && wechat::for_notification(None).is_some_and(|s| s.process_id() != Some(pid));
        if shell::window_pid(hwnd) == pid {
            self.client = client;
            self.app_id = app_id;
            self.ambiguous = ambiguous;
        }
        self
    }

    #[cfg(test)]
    pub(super) fn for_test(client: Client, pid: u32, app_id: Option<&str>, observed: Instant) -> Self {
        Self {
            client, app_id: app_id.map(str::to_owned), observed,
            ..Self::new(Window { hwnd: pid as isize, pid }, false)
        }
    }

    /// 同一客户端进程内的启动窗、主窗和聊天窗属于一次停留。共享进程的网页应用仍按独立标识区分。
    fn same_source(&self, other: &Source) -> bool {
        if self.window.pid != other.window.pid {
            return false;
        }
        if self.client != Client::Other && self.client == other.client {
            if self.client != Client::Telegram || self.app_id.is_none() || other.app_id.is_none() {
                return true;
            }
        }
        self.app_id.as_ref().zip(other.app_id.as_ref()).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
    }

    fn exact_id(&self, app: &App) -> bool {
        self.app_id.as_ref().is_some_and(|id| id.eq_ignore_ascii_case(&app.id))
    }

    fn existing_unread(&self, notice: &Notice) -> bool {
        notice.visible_unread() && notice.received <= self.observed && notice.created <= self.activated_at
    }

    /// 若同一聊天客户端仍有多个账号来源，缺少窗口绑定的通知不能只靠进程名判断归属。
    fn can_infer_account(&self, inbox: &Inbox) -> bool {
        if self.client == Client::Other || self.ambiguous {
            return false;
        }
        let mut unbound_id: Option<&str> = None;
        for item in &inbox.items {
            if item.app.client != self.client || !self.existing_unread(item) {
                continue;
            }
            if let Some((_, pid)) = item.window {
                if pid != self.window.pid {
                    return false;
                }
            } else if unbound_id.is_some_and(|id| !id.eq_ignore_ascii_case(&item.app.id)) {
                return false;
            } else {
                unbound_id = Some(&item.app.id);
            }
        }
        true
    }

    fn matches(&self, app: &App, source_pid: Option<u32>) -> bool {
        if source_pid.is_some_and(|pid| pid != self.window.pid) {
            return false;
        }
        if self.exact_id(app) {
            return true;
        }
        // 同一客户端的独立账号可注册不同标识，不得用相同的可执行文件覆盖已知差异。
        if source_pid.is_none() && self.app_id.as_deref().is_some_and(|id| Client::app_id(id) != Client::Other) {
            return false;
        }
        // 通用应用只能按确切的 AppUserModelID 匹配。聊天客户端可复用已核实的进程。
        self.client != Client::Other && self.client == app.client
    }
}

/// 灵动岛主动唤起来源时，异步窗口激活可能晚于打开成功的回调。
struct Handoff {
    id: u32,
    origin: Option<Window>,
    app: App,
    pid: Option<u32>,
    started: Instant,
    deadline: Instant,
}

#[derive(Default)]
pub(super) struct Focus {
    previous: Option<Window>,
    /// 仅保存最近一次已解析的外部来源，用于合并连续的同应用窗口切换。
    current: Option<Source>,
    handoffs: Vec<Handoff>,
}

impl Focus {
    /// 只响应外部窗口之间的真实切换，避免关闭面板后恢复原窗口造成误清。
    fn changed(&mut self, front: Window) -> bool {
        self.previous.replace(front).is_some_and(|old| old != front)
    }

    /// 只为本次消息请求预留一次对应应用的前台事件，快速连续点击时彼此独立。
    pub(super) fn begin(&mut self, notice: &Notice, now: Instant) {
        self.handoffs.retain(|h| h.deadline >= now && h.id != notice.id);
        self.handoffs.push(Handoff {
            id: notice.id,
            origin: self.previous,
            app: notice.app.clone(),
            pid: notice.window.map(|(_, pid)| pid),
            started: now,
            deadline: now + ACTIVATION_TIMEOUT,
        });
    }

    pub(super) fn target(&mut self, id: u32, pid: u32, now: Instant) {
        if let Some(handoff) = self.handoffs.iter_mut().find(|h| h.id == id) {
            handoff.pid = Some(pid);
            handoff.deadline = now + ACTIVATION_TIMEOUT;
        }
    }

    pub(super) fn cancel(&mut self, id: u32) {
        self.handoffs.retain(|h| h.id != id);
    }

    /// 已处于目标窗口时不会收到新的激活回调，离开该来源就应结束对应打开请求。
    fn from_island(&mut self, source: &Source) -> bool {
        let mut matched = false;
        self.handoffs.retain(|h| {
            if source.observed < h.started {
                return true;
            }
            if source.observed > h.deadline {
                return false;
            }
            if source.matches(&h.app, h.pid) {
                matched = true;
                return false;
            }
            !self.current.as_ref().is_some_and(|old| {
                h.origin == Some(old.window) && old.matches(&h.app, h.pid)
            })
        });
        matched
    }

    /// 只有独立进入另一个来源时才消费未读。初次采样和同一来源内换窗只更新基准。
    fn manual_entry(&mut self, source: &Source) -> bool {
        let opened = self.from_island(source);
        let continued = self.current.as_ref().is_some_and(|old| old.same_source(source));
        self.current = Some(source.clone());
        !source.initial && !opened && !continued && (source.client != Client::Other || source.app_id.is_some())
    }
}

impl Notifications {
    /// Shell 消息低延迟响应，主循环复核漏掉的切换。两条路径共享同一个窗口记录。
    pub(super) fn observe_foreground(&mut self) {
        let Some(front) = Window::current() else { return };
        let previous = self.focus.previous;
        if self.focus.changed(front) || previous.is_none() {
            if self.clients.as_ref().is_none_or(|bridge| !bridge.focus(front, previous.is_none())) {
                // 通道短时满载时，让下一次主循环仍能复核该窗口。
                self.focus.previous = previous;
            }
        }
    }

    /// 用户主动进入来源应用，只在本地标记此前属于该来源的未读。
    pub(super) fn seen(&mut self, source: Source) {
        if !self.focus.manual_entry(&source) {
            return;
        }
        let can_infer = source.can_infer_account(&self.inbox);
        for entry in &mut self.inbox.items {
            if !source.existing_unread(entry) {
                continue;
            }
            let pid = entry.window.map(|(_, pid)| pid);
            if pid.is_none() && (source.ambiguous || !can_infer && !source.exact_id(&entry.app)) {
                continue;
            }
            if source.matches(&entry.app, pid) {
                entry.acknowledge(source.activated_at);
            }
        }
        self.inbox.end_flashes(source.client, source.window.pid, source.observed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::island::notifications::inbox::Stamp;
    use std::time::Duration;

    fn toast(id: u32, app_id: &str) -> Notice {
        let app = App::from_id(app_id, "Example").unwrap();
        Notice::from_toast(app, Stamp { id, created: 133_000_000_000_000_000 + i64::from(id) }, &[])
    }

    #[test]
    fn one_island_handoff_protects_the_entire_foreground_visit_across_chat_windows() {
        let mut notices = Notifications::default();
        let clicked = Notice::from_flash(Client::WeChat, 11, 7, 1);
        let other = Notice::from_flash(Client::WeChat, 12, 7, 2);
        let now = Instant::now();
        notices.focus.begin(&clicked, now);
        notices.inbox.items.push_front(other);
        let chat = |hwnd, seconds| {
            let mut event = Source::for_test(Client::WeChat, 7, None, now + Duration::from_secs(seconds));
            event.window.hwnd = hwnd;
            event
        };
        notices.seen(chat(10, 1));
        notices.seen(chat(11, 2));
        notices.seen(chat(12, 8));
        assert_eq!(notices.inbox.unread(), 1);
        // 中间的外部进程没有应用标识，也应结束上一次停留。
        notices.seen(Source::for_test(Client::Other, 8, None, now + Duration::from_secs(9)));
        notices.seen(chat(12, 10));
        assert_eq!(notices.inbox.unread(), 0);
    }

    #[test]
    fn opening_the_already_active_window_does_not_swallow_a_quick_manual_return() {
        let mut notices = Notifications::default();
        let clicked = toast(1, "example.app");
        notices.inbox.items.push_front(toast(2, "example.app"));
        let now = Instant::now();
        let mut initial = Source::for_test(Client::Other, 7, Some("EXAMPLE.APP"), now);
        initial.initial = true;
        assert!(!notices.focus.changed(initial.window));
        notices.seen(initial);
        assert_eq!(notices.inbox.unread(), 1);
        notices.focus.begin(&clicked, now);
        notices.focus.target(clicked.id, 7, now);
        // 关闭灵动岛后恢复同一窗口，不会再采集一次前台切换。
        assert!(!notices.focus.changed(Window { hwnd: 7, pid: 7 }));
        let away = Source::for_test(Client::Other, 8, None, now + Duration::from_millis(10));
        assert!(notices.focus.changed(away.window));
        notices.seen(away);
        assert_eq!(notices.inbox.unread(), 1);
        let back = Source::for_test(Client::Other, 7, Some("example.app"), now + Duration::from_millis(20));
        assert!(notices.focus.changed(back.window));
        notices.seen(back);
        assert_eq!(notices.inbox.unread(), 0);
    }

    #[test]
    fn two_web_apps_in_one_browser_process_are_separate_visits() {
        let mut notices = Notifications::default();
        let clicked = toast(1, "browser.chat");
        notices.inbox.items.extend([toast(2, "browser.chat"), toast(3, "browser.mail")]);
        let now = Instant::now();
        notices.focus.begin(&clicked, now);
        let web = |hwnd, app_id| {
            let mut event = Source::for_test(Client::Other, 42, Some(app_id), now);
            event.window.hwnd = hwnd;
            event
        };
        notices.seen(web(1, "browser.chat"));
        notices.seen(web(2, "BROWSER.CHAT"));
        assert_eq!(notices.inbox.unread(), 2);
        notices.seen(web(3, "browser.mail"));
        assert!(notices.inbox.items[0].unread);
        assert!(!notices.inbox.items[1].unread);
        notices.seen(web(2, "browser.chat"));
        assert_eq!(notices.inbox.unread(), 0);
    }

    #[test]
    fn a_process_alone_cannot_mark_two_unbound_telegram_accounts() {
        let first = "Telegram.TelegramDesktop.0123456789abcdef0123456789abcdef";
        let second = "Telegram.TelegramDesktop.123456789abcdef0123456789abcdef0";
        let mut notices = Notifications::default();
        let mut bound = toast(3, first);
        bound.window = Some((40, 7));
        notices.inbox.items.extend([toast(1, first), toast(2, second), bound]);
        let now = Instant::now();
        notices.seen(Source::for_test(Client::Telegram, 7, None, now));
        assert!(notices.inbox.items[0].unread && notices.inbox.items[1].unread);
        assert!(!notices.inbox.items[2].unread);
        notices.seen(Source::for_test(Client::Other, 10, None, now));
        notices.seen(Source::for_test(Client::Telegram, 7, Some(first), now));
        assert!(!notices.inbox.items[0].unread);
        assert!(notices.inbox.items[1].unread);
    }

    #[test]
    fn restoring_a_window_after_the_island_closes_does_not_count_as_a_switch() {
        let mut focus = Focus::default();
        let original = Window { hwnd: 20, pid: 3 };
        let another = Window { hwnd: 21, pid: 4 };
        assert!(!focus.changed(original));
        // 本进程的面板不参加记录，关闭后仍为同一个外部窗口。
        assert!(!focus.changed(original));
        assert!(focus.changed(another));
        assert!(!focus.changed(another));
        assert!(focus.changed(original));
        assert!(focus.changed(Window { hwnd: 20, pid: 5 }));
    }

    #[test]
    fn a_failed_or_expired_handoff_does_not_suppress_a_manual_switch() {
        let mut focus = Focus::default();
        let notice = Notice::from_flash(Client::WeChat, 31, 7, 1);
        let now = Instant::now();
        let event = |when| Source::for_test(Client::WeChat, 7, None, when);
        focus.begin(&notice, now);
        focus.cancel(notice.id);
        assert!(!focus.from_island(&event(now)));
        focus.begin(&notice, now);
        assert!(!focus.from_island(&event(now + ACTIVATION_TIMEOUT + Duration::from_millis(1))));
    }

    #[test]
    fn a_foreground_event_cannot_consume_a_later_handoff_or_another_account() {
        let mut focus = Focus::default();
        let notice = Notice::from_flash(Client::WeChat, 31, 7, 1);
        let earlier = Instant::now();
        let now = earlier + Duration::from_millis(1);
        focus.begin(&notice, now);
        assert!(!focus.from_island(&Source::for_test(Client::WeChat, 7, None, earlier)));
        assert!(!focus.from_island(&Source::for_test(Client::WeChat, 8, None, now)));
        assert!(focus.from_island(&Source::for_test(Client::WeChat, 7, None, now)));
        assert!(!focus.from_island(&Source::for_test(Client::WeChat, 7, None, now)));
    }

    #[test]
    fn recognized_chat_processes_do_not_override_distinct_account_identities() {
        let first = "Telegram.TelegramDesktop.0123456789abcdef0123456789abcdef";
        let second = "Telegram.TelegramDesktop.123456789abcdef0123456789abcdef0";
        let app = App::from_id(first, "Telegram").unwrap();
        let now = Instant::now();
        assert!(Source::for_test(Client::Telegram, 1, Some(first), now).matches(&app, None));
        assert!(!Source::for_test(Client::Telegram, 1, Some(second), now).matches(&app, None));
        assert!(!Source::for_test(Client::Telegram, 1, Some(first), now).matches(&app, Some(2)));
    }

    #[test]
    fn a_late_toast_cannot_revive_a_flash_handled_by_a_manual_switch() {
        let mut notices = Notifications::default();
        notices.policy.rules.entry("wechat".into()).or_default().receive = Some(true);
        let now = Instant::now();
        let created = 133_000_000_000_000_000;
        let flash = Notice::from_shell_event(Client::WeChat, 5, 9, created, now);
        let id = flash.id;
        notices.inbox.push(flash, &notices.policy, now, true);
        let mut source = Source::for_test(Client::WeChat, 9, None, now);
        source.activated_at = created + 10;
        notices.seen(source);
        let app = App::from_id("wechat", "WeChat").unwrap();
        let late = Notice::from_toast(app, Stamp { id: 1, created: created + 1 }, &[]);
        notices.inbox.push(late, &notices.policy, now, false);
        assert_eq!(notices.inbox.items.len(), 1);
        assert!(notices.inbox.by_id(id).unwrap().stamp.is_some());
        assert_eq!(notices.inbox.unread(), 0);
        assert!(notices.inbox.preview().is_none());
    }

    #[test]
    fn a_new_toast_after_a_switch_survives_in_either_callback_order() {
        for toast_first in [true, false] {
            let mut notices = Notifications::default();
            notices.policy.rules.entry("wechat".into()).or_default().receive = Some(true);
            let now = Instant::now();
            let created = 133_000_000_000_000_000;
            let flash = Notice::from_shell_event(Client::WeChat, 5, 9, created, now);
            notices.inbox.push(flash, &notices.policy, now, true);
            let mut source = Source::for_test(Client::WeChat, 9, None, now);
            source.activated_at = created + 10;
            let app = App::from_id("wechat", "WeChat").unwrap();
            let newer = Notice::from_toast(app, Stamp { id: 1, created: created + 11 }, &[]);
            if toast_first {
                notices.inbox.push(newer, &notices.policy, now, false);
                notices.seen(source);
            } else {
                notices.seen(source);
                notices.inbox.push(newer, &notices.policy, now, false);
            }
            assert_eq!(notices.inbox.unread(), 1);
            assert!(notices.inbox.items[0].unread);
            assert!(notices.inbox.items[0].stamp.is_some());
        }
    }

    #[test]
    fn ambiguous_wechat_sessions_leave_unbound_toasts_unread() {
        let mut notices = Notifications::default();
        let app = App::from_id("wechat", "WeChat").unwrap();
        let toast = Notice::from_toast(app, Stamp { id: 1, created: 123 }, &[]);
        notices.inbox.items.push_front(toast);
        let mut source = Source::for_test(Client::WeChat, 3, None, Instant::now());
        source.ambiguous = true;
        notices.seen(source);
        assert_eq!(notices.inbox.unread(), 1);
        notices.seen(Source::for_test(Client::Other, 8, None, Instant::now()));
        notices.seen(Source::for_test(Client::WeChat, 3, None, Instant::now()));
        assert_eq!(notices.inbox.unread(), 0);
    }
}
