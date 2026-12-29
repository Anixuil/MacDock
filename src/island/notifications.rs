//! Windows notification listening and ordinary Shell attention flashes.
//! The two permission paths are independent. No activation, screenshot or
//! private notification database is needed to receive an attention flash.
mod banner;
mod clients;
mod focus;
mod history;
mod icons;
mod inbox;
mod labels;
mod panel;
mod telegram;
mod windows_feed;

use super::api::{Action, Activity, BannerKind, Context, Effect, Module, Page, Row};
use crate::i18n::{fill, t};
use inbox::{App, Client, Inbox, Notice, Policy, Rule};
use serde_json::json;
use std::time::{Duration, Instant};
use windows_feed::{Access, Feed, Prompt};

pub(crate) use labels::translation;

/// 顶栏只需最近一条未读的来源和全部未读的数量，不携带标题、正文或聊天链接。
#[derive(Debug)]
pub(super) struct UnreadSummary {
    pub(super) id: u64,
    pub(super) kind: BannerKind,
    pub(super) app_id: String,
    pub(super) window: Option<(isize, u32)>,
    pub(super) app: String,
    pub(super) icon: Option<std::sync::Arc<tiny_skia::Pixmap>>,
    pub(super) count: u32,
    /// 至少一个来源只有系统闪烁信号，不能把信号次数计入已知消息数。
    pub(super) unknown: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Screen {
    #[default]
    List,
    Reader(u32),
    Settings,
    Sources,
    App(u32),
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum Filter {
    #[default]
    All,
    Unread,
    Muted,
}

const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(4);

/// 恢复窗口或调用托盘是异步的，需等目标窗口或已核实的进程真正获得焦点。
#[derive(Clone, Copy)]
struct Activation {
    id: u32,
    pid: u32,
    window: Option<isize>,
    deadline: Instant,
}

impl Activation {
    fn new(id: u32, pid: u32, window: Option<isize>, now: Instant) -> Self {
        Self { id, pid, window, deadline: now + ACTIVATION_TIMEOUT }
    }
}

#[derive(Default)]
pub(crate) struct Notifications {
    access: Access,
    prompt: Option<Prompt>,
    feed: Option<Feed>,
    inbox: Inbox,
    clients: Option<clients::Clients>,
    shell_active: bool,
    policy: Policy,
    screen: Screen,
    filter: Filter,
    /// 顶栏入口临时查看未读，离开时恢复工具页原有的筛选。
    previous_filter: Option<Filter>,
    group: Option<String>,
    search: String,
    app_search: String,
    draft: Option<(App, Rule)>,
    previous: Option<Screen>,
    storage: Option<history::Store>,
    history_loaded: bool,
    history_loading: Option<u32>,
    history_error: bool,
    clearing: bool,
    opening: Option<u32>,
    activation: Option<Activation>,
    focus: focus::Focus,
    telegram: Option<telegram::Intent>,
    last_sound: Option<Instant>,
    expiry: Option<Instant>,
    known: bool,
    refused: bool,
    flash_mask: u8,
}

impl Notifications {
    /// 从仍可见的未读记录生成常驻状态。临时预览、列表分组和搜索都不影响总数。
    pub(super) fn unread_summary(&self, ctx: &Context<'_>) -> Option<UnreadSummary> {
        if !ctx.enabled {
            return None;
        }
        let mut count = 0;
        let mut unknown = false;
        let mut newest: Option<&Notice> = None;
        for item in &self.inbox.items {
            if !item.visible_unread() || !self.display(ctx, item) {
                continue;
            }
            if item.stamp.is_some() {
                count += 1;
            } else {
                unknown = true;
            }
            // Windows 监听与任务栏事件异步到达。时间相同时保留队首更新的记录。
            if newest.is_none_or(|last| item.created > last.created) {
                newest = Some(item);
            }
        }
        let item = newest?;
        Some(UnreadSummary {
            id: item.id.into(),
            kind: item.app.client.banner_kind(),
            app_id: item.app.id.clone(),
            window: item.window,
            app: item.app.name.clone(),
            icon: self.feed.as_ref().and_then(|feed| feed.icon(&item.app.id)),
            count,
            unknown,
        })
    }

    /// 从灵动岛进入时总是显示所有应用的未读记录。打开列表本身不改变阅读状态。
    pub(super) fn open_unread(&mut self) {
        self.reset_list();
        self.previous_filter.get_or_insert(self.filter);
        self.filter = Filter::Unread;
        self.inbox.expire(Instant::now(), true);
    }

    /// 清除本次浏览的筛选上下文，不打断已提交的来源窗口切换。
    fn reset_list(&mut self) {
        self.leave_chat();
        self.screen = Screen::List;
        self.group = None;
        self.search.clear();
        self.app_search.clear();
        self.draft = None;
        self.previous = None;
    }

    pub(super) fn permitted(&self, ctx: &Context<'_>) -> bool {
        ctx.on("notifications") && ctx.on("notice_connected") && self.access == Access::Allowed
    }

    fn grant(&mut self, ctx: &Context<'_>) -> Vec<Effect> {
        if !ctx.on("notifications")
            || ctx.page != Some(Page::Notifications)
            || ctx.window == 0
            || self.prompt.is_some()
            || self.access == Access::Allowed
        {
            return Vec::new();
        }
        self.refused = false;
        self.expiry = None;
        self.feed = None;
        match Prompt::request(ctx.host) {
            Ok(prompt) => {
                self.prompt = Some(prompt);
                self.access = Access::Asking;
            }
            Err(reason) => self.access = reason,
        }
        vec![Effect::Refresh]
    }

    fn reset_windows(&mut self, ctx: &Context<'_>) {
        self.telegram = None;
        self.feed = None;
        self.prompt = None;
        self.history_loaded = false;
        self.history_loading = None;
        self.draft = None;
        self.previous = None;
        self.app_search.clear();
        self.search.clear();
        self.inbox.apply(&self.policy, false, ctx);
        self.inbox.changed = false;
        self.inbox.expire(Instant::now(), true);
        if matches!(self.screen, Screen::Reader(_) | Screen::Sources | Screen::App(_)) {
            self.screen = Screen::List;
            self.group = None;
        }
    }

    fn disconnect(&mut self, ctx: &Context<'_>) -> Vec<Effect> {
        self.reset_windows(ctx);
        self.access = Access::Idle;
        self.refused = true;
        vec![
            Effect::Set("notice_connected".into(), json!(false)),
            Effect::Refresh,
        ]
    }

    fn observe(&mut self, ctx: &Context<'_>, now: Instant, out: &mut Vec<Effect>) {
        if !ctx.on("notifications") {
            if self.feed.is_some() || self.prompt.is_some() || self.access != Access::Idle {
                self.reset_windows(ctx);
                self.access = Access::Idle;
                out.push(Effect::Refresh);
            }
            if ctx.enabled && ctx.on("notice_connected") && !self.refused {
                self.refused = true;
                out.push(Effect::Set("notice_connected".into(), json!(false)));
            }
            return;
        }
        if let Some(access) = self.prompt.as_ref().and_then(Prompt::poll) {
            self.prompt = None;
            self.access = access;
            self.refused = access != Access::Allowed;
            out.push(Effect::Set(
                "notice_connected".into(),
                json!(access == Access::Allowed),
            ));
            out.push(Effect::Refresh);
            return;
        }
        if !ctx.on("notice_connected") || self.refused {
            if self.feed.is_some() || self.access == Access::Allowed {
                self.reset_windows(ctx);
                self.access = Access::Idle;
            }
            return;
        }
        if self.feed.is_none() && self.prompt.is_none() {
            if self.expiry.is_some_and(|deadline| now < deadline) {
                return;
            }
            self.feed = Feed::start(ctx.host, self.policy.clone());
            self.access = if self.feed.is_some() {
                Access::Starting
            } else {
                Access::Temporary
            };
            self.expiry = self.feed.is_none().then_some(now + Duration::from_secs(30));
        }
        while let Some(update) = self.feed.as_ref().and_then(|f| f.updates.try_recv().ok()) {
            match update {
                windows_feed::Update::State(access) => {
                    self.access = access;
                    if matches!(access, Access::Denied | Access::Unsupported | Access::Idle) {
                        self.reset_windows(ctx);
                        self.refused = true;
                        out.push(Effect::Set("notice_connected".into(), json!(false)));
                    }
                }
                windows_feed::Update::Batch { apps, notices } if self.permitted(ctx) => {
                    for app in apps {
                        self.inbox.remember(&app);
                    }
                    for notice in notices {
                        self.receive(ctx, now, notice);
                    }
                }
                _ => {}
            }
            out.push(Effect::Refresh);
        }
        if self.feed.as_ref().is_some_and(|feed| feed.stopped()) {
            self.reset_windows(ctx);
            self.access = Access::Temporary;
            self.expiry = Some(now + Duration::from_secs(15));
            out.push(Effect::Refresh);
        }
    }

    fn receive(&mut self, ctx: &Context<'_>, now: Instant, item: Notice) {
        let quiet = ctx.quiet || !ctx.visible || ctx.typing || ctx.page.is_some();
        let sound = self.inbox.push(item, &self.policy, now, quiet);
        if sound
            && self
                .last_sound
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(2))
        {
            use windows::Win32::{
                System::Diagnostics::Debug::MessageBeep, UI::WindowsAndMessaging::MB_ICONINFORMATION,
            };
            // SAFETY: an asynchronous system cue with no file or message data.
            unsafe {
                let _ = MessageBeep(MB_ICONINFORMATION);
            }
            self.last_sound = Some(now);
        }
    }

    fn client(&mut self, ctx: &Context<'_>) -> Option<&clients::Clients> {
        if self.clients.is_none() {
            self.clients = clients::Clients::new(ctx.host);
        }
        self.clients.as_ref()
    }

    /// 恢复或托盘调用发出后，按实际目标进程关联后续前台事件。
    fn expect_activation(&mut self, id: u32, pid: u32, window: Option<isize>, now: Instant) {
        self.focus.target(id, pid, now);
        self.activation = Some(Activation::new(id, pid, window, now));
    }

    fn finish_open(&mut self, ctx: &Context<'_>, id: u32, error: Option<&str>, out: &mut Vec<Effect>) {
        if self.opening != Some(id) {
            return;
        }
        self.activation = None;
        self.opening = None;
        if error.is_some() {
            self.focus.cancel(id);
        }
        if self.inbox.by_id(id).is_none() {
            return;
        }
        if let Some(message) = error {
            out.push(Effect::Toast(t(message).into()));
        } else {
            self.inbox.mark(id);
            if ctx.page == Some(Page::Notifications) && self.screen == Screen::Reader(id) {
                out.push(Effect::Close);
            }
        }
        out.push(Effect::Refresh);
    }

    fn flashes(&mut self, ctx: &Context<'_>, now: Instant, out: &mut Vec<Effect>) {
        if self.opening.is_some_and(|id| self.inbox.by_id(id).is_none()) {
            self.opening = None;
        }
        if self.activation.is_some_and(|pending| Some(pending.id) != self.opening) {
            self.activation = None;
        }
        self.shell_active = Client::IM.into_iter().any(|client| client.enabled(ctx)) || self.permitted(ctx);
        if self.shell_active && self.clients.is_none() {
            self.client(ctx);
        }
        if self.shell_active {
            self.observe_foreground();
        } else {
            self.focus = focus::Focus::default();
        }
        if !self.shell_active && self.opening.is_none() && ctx.page != Some(Page::Notifications) {
            self.clients = None;
        }
        while let Some(event) = self.clients.as_ref().and_then(|c| c.updates.try_recv().ok()) {
            match event {
                clients::Update::Flash(entry) if entry.app.client.enabled(ctx) => {
                    self.receive(ctx, now, entry)
                }
                clients::Update::Seen(source) if self.shell_active => {
                    self.seen(source);
                }
                clients::Update::Telegram(token, result) => {
                    out.extend(self.finish_chat(ctx, token, result));
                }
                clients::Update::Window(id, hwnd, pid) if self.opening == Some(id) => {
                    if clients::activate(hwnd, pid) {
                        self.expect_activation(id, pid, Some(hwnd), now);
                    } else {
                        self.finish_open(ctx, id, Some("Could not open the app. Try again."), out);
                    }
                }
                clients::Update::WeChat(id, session) if self.opening == Some(id) => {
                    if let Some(pid) = session.process_id() {
                        self.expect_activation(id, pid, None, now);
                    } else {
                        // The tray shows all sessions for the user to choose.
                        self.opening = None;
                    }
                    out.push(Effect::RecallWeChat(session));
                }
                clients::Update::Ambiguous(id) if self.opening == Some(id) => {
                    self.finish_open(ctx, id, Some("Several windows match. Choose the app window manually."), out);
                }
                clients::Update::Launched(id) if self.opening == Some(id) => {
                    self.finish_open(ctx, id, None, out);
                }
                clients::Update::Missing(id) if self.opening == Some(id) => {
                    let tray = self.inbox.by_id(id).and_then(|n| {
                        clients::open_tray(n.app.client, n.window.map(|(_, pid)| pid))
                    });
                    if let Some(pid) = tray {
                        self.expect_activation(id, pid, None, now);
                    } else {
                        self.finish_open(ctx, id, Some("Could not open the app. Try again."), out);
                    }
                }
                _ => continue,
            }
            out.push(Effect::Refresh);
        }
        if let Some(pending) = self.activation {
            if clients::foreground(pending.pid, pending.window) {
                self.finish_open(ctx, pending.id, None, out);
            } else if now >= pending.deadline {
                self.finish_open(ctx, pending.id, Some("Could not open the app. Try again."), out);
            }
        }
    }

    fn clear_history(&mut self, ctx: &Context<'_>) -> Vec<Effect> {
        if self.storage.is_none() {
            self.storage = history::Store::start(ctx.host);
        }
        if !self
            .storage
            .as_ref()
            .is_some_and(|store| store.submit(history::Task::Clear))
        {
            self.storage = None;
            self.history_error = true;
            return vec![
                Effect::Toast(t("Could not clear saved notifications").into()),
                Effect::Refresh,
            ];
        }
        self.clearing = true;
        self.telegram = None;
        self.history_loading = None;
        self.inbox.changed = false;
        self.inbox.items.clear();
        self.inbox.expire(Instant::now(), true);
        self.group = None;
        self.screen = Screen::List;
        vec![Effect::Refresh]
    }

    fn history(&mut self, ctx: &Context<'_>, out: &mut Vec<Effect>) {
        let connected = self.permitted(ctx);
        let enabled = connected && self.policy.history;
        if !enabled {
            // A pause keeps previously loaded history available for explicit
            // removal. Full disconnection clears it in reset_windows().
            self.history_loading = None;
        }
        if enabled && self.storage.is_none() && !self.history_error {
            self.storage = history::Store::start(ctx.host);
            self.history_error = self.storage.is_none();
        }
        let Some(storage) = &self.storage else { return };
        while let Ok(message) = storage.results.try_recv() {
            match message {
                history::Update::Restored(id, result)
                    if enabled && self.history_loading == Some(id) && !self.clearing =>
                {
                    self.history_loading = None;
                    self.history_error = result.is_err();
                    if let Ok(items) = result {
                        self.history_loaded = true;
                        self.inbox.restore(items, &self.policy);
                    }
                }
                history::Update::Written(ok) => self.history_error = !ok,
                history::Update::Cleared(ok) => {
                    self.clearing = false;
                    self.history_loaded = enabled && ok;
                    self.history_error = !ok;
                    out.push(Effect::Toast(
                        t(if ok {
                            "Local notifications cleared"
                        } else {
                            "Could not clear saved notifications"
                        })
                        .into(),
                    ));
                }
                _ => continue,
            }
            out.push(Effect::Refresh);
        }
        if !connected || self.history_error || self.clearing {
            return;
        }
        let queued = if enabled && !self.history_loaded && self.history_loading.is_none() {
            let id = inbox::token();
            self.history_loading = Some(id);
            storage.submit(history::Task::Load(id, self.policy.messages))
        } else if self.history_loaded && std::mem::take(&mut self.inbox.changed) {
            storage.submit(history::Task::Save(self.inbox.snapshot(), self.policy.messages))
        } else {
            return;
        };
        if !queued {
            self.storage = None;
            self.history_loading = None;
            self.history_error = true;
            out.push(Effect::Refresh);
        }
    }
}

impl Module for Notifications {
    fn banner(&self, ctx: &Context<'_>) -> Option<super::api::Banner> {
        self.notification_banner(ctx)
    }

    fn banner_action(
        &mut self,
        ctx: &Context<'_>,
        id: u64,
        action: super::api::BannerAction,
    ) -> Vec<Effect> {
        self.handle_banner(ctx, id, action)
    }

    fn poll(&mut self, ctx: &Context<'_>) -> Vec<Effect> {
        if !ctx.enabled {
            if self.known {
                *self = Self::default();
            }
            return Vec::new();
        }
        let now = Instant::now();
        let mut out = Vec::new();
        let policy = Policy::read(ctx);
        let flash_mask = Client::IM
            .into_iter()
            .enumerate()
            .fold(0u8, |mask, (index, client)| {
                if client.enabled(ctx) {
                    mask | (1 << index)
                } else {
                    mask
                }
            });
        let changed = !self.known || self.policy != policy || self.flash_mask != flash_mask;
        self.flash_mask = flash_mask;
        if changed {
            let changed_read_access = (
                self.policy.messages,
                self.policy.other,
                self.policy.qq,
                self.policy.telegram,
                &self.policy.rules,
            ) != (
                policy.messages,
                policy.other,
                policy.qq,
                policy.telegram,
                &policy.rules,
            );
            if self.policy.messages && !policy.messages {
                self.search.clear();
                self.inbox.changed |= self.history_loaded;
            }
            self.policy = policy;
            if changed_read_access {
                self.telegram = None;
                self.feed = None;
            }
            self.known = true;
            out.push(Effect::Refresh);
        }
        self.observe(ctx, now, &mut out);
        self.invalidate_stale_chat(ctx);
        self.flashes(ctx, now, &mut out);
        let allowed = ctx.on("notice_connected")
            && ctx.on("notifications")
            && matches!(
                self.access,
                Access::Allowed | Access::Temporary | Access::Starting
            );
        if changed {
            self.inbox.apply(&self.policy, allowed, ctx);
        }
        if self.inbox.expire(
            now,
            !ctx.visible || ctx.quiet || ctx.page == Some(Page::Notifications),
        ) {
            out.push(Effect::Refresh);
        }
        self.history(ctx, &mut out);
        out
    }

    fn activities(&self, ctx: &Context<'_>) -> Vec<Activity> {
        let Some(unread) = self.unread_summary(ctx) else {
            return Vec::new();
        };
        // 工具栏和读屏沿用与胶囊相同的计数，活动标题不带任何正文。
        let previewing = !ctx.quiet && ctx.visible && !ctx.typing
            && self.inbox.preview().is_some_and(|item| u64::from(item.id) == unread.id);
        let label = if previewing || unread.count == 0 {
            format!("{} · {}", unread.app, t("New notification"))
        } else {
            let suffix = if unread.unknown { "+" } else { "" };
            fill("{} unread notifications", &format!("{}{suffix}", unread.count))
        };
        vec![Activity::new(Page::Notifications, if previewing { 60 } else { 10 }, label, unread.count)]
    }

    fn rows(&self, ctx: &Context<'_>, _page: Page) -> Vec<Row> {
        self.render(ctx)
    }

    fn act(&mut self, ctx: &Context<'_>, _page: Page, action: Action) -> Vec<Effect> {
        self.handle(ctx, action)
    }

    fn back(&mut self, ctx: &Context<'_>, page: Page) -> Option<Vec<Effect>> {
        if page != Page::Notifications {
            return None;
        }
        self.back_inside(ctx)
    }

    fn shell_event(&mut self, code: u32, hwnd: isize) {
        if !self.shell_active {
            return;
        }
        match code {
            clients::DESTROY => self.inbox.window_destroyed(hwnd),
            clients::ACTIVATE | clients::ACTIVATE_FULL => self.observe_foreground(),
            clients::FLASH => {
                if let Some(bridge) = &self.clients {
                    bridge.flash(hwnd);
                }
            }
            _ => {}
        }
    }

    fn leaving(&mut self, page: Page) {
        if page != Page::Notifications {
            return;
        }
        self.reset_list();
        if let Some(filter) = self.previous_filter.take() {
            self.filter = filter;
        }
        // The tray can close the reader before its callback is dispatched.
        if self.activation.is_none() {
            self.opening = None;
        }
    }

    fn shutdown(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use inbox::Stamp;

    fn context(settings: &serde_json::Value) -> Context<'_> {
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

    fn sample(id: u32) -> Notice {
        Notice::from_toast(
            App::from_id("test.app", "Test app").unwrap(),
            Stamp {
                id,
                created: 133_000_000_000_000_000 + i64::from(id),
            },
            &["Private sender".into(), "Private body".into()],
        )
    }

    impl Notifications {
        pub(in crate::island) fn preview_settings_rows(settings: &serde_json::Value) -> Vec<Row> {
            let ctx = context(settings);
            let source = Self {
                access: Access::Allowed,
                policy: Policy::read(&ctx),
                screen: Screen::Settings,
                ..Self::default()
            };
            source.render(&ctx)
        }

        /// 为主循环联调用例准备一条内存通知，不启动系统监听、声音和历史存储。
        pub(in crate::island) fn preview_fixture(settings: &serde_json::Value) -> Self {
            let mut source = Self::default();
            source.access = Access::Allowed;
            source.policy = Policy::read(&context(settings));
            source.inbox.push(sample(1), &source.policy, Instant::now(), false);
            source
        }

        /// 离屏验收只使用合成数据，模拟两条可计数的 QQ 通知和最新一次微信闪烁。
        pub(in crate::island) fn unread_fixture(settings: &serde_json::Value) -> Self {
            let mut source = Self {
                access: Access::Allowed,
                policy: Policy::read(&context(settings)),
                ..Self::default()
            };
            let now = Instant::now();
            let created = inbox::windows_time_now();
            let qq = App::from_id("QQ", "QQ").unwrap();
            for (id, body) in [(1, "项目进度已更新"), (2, "下午三点讨论方案")] {
                let stamp = Stamp { id, created: created - i64::from(3 - id) * 600_000_000 };
                let notice = Notice::from_toast(qq.clone(), stamp, &["项目组".into(), body.into()]);
                source.inbox.push(notice, &source.policy, now, true);
            }
            let flash = Notice::from_shell_event(Client::WeChat, 0, 0, created, now);
            source.inbox.push(flash, &source.policy, now, true);
            source
        }
    }

    #[test]
    fn unread_summary_survives_timeout_and_selects_by_creation_time() {
        let settings = json!({"notifications":true, "notice_connected":true, "messages":true});
        let ctx = context(&settings);
        let now = Instant::now();
        let mut notices = Notifications::preview_fixture(&settings);
        let mut newest = sample(9);
        newest.app = App::from_id("newest.app", "Newest app").unwrap();
        let newest_id = newest.id;
        notices.inbox.push(newest, &notices.policy, now, false);
        // 新到批次可能比前一批更旧，且时间只相差几个 Windows 时间刻度。
        let older = sample(2);
        let older_id = older.id;
        notices.inbox.push(older, &notices.policy, now, false);
        assert!(notices.inbox.expire(now + Duration::from_secs(31), false));
        let summary = notices.unread_summary(&ctx).unwrap();
        assert_eq!(summary.id, u64::from(newest_id));
        assert_eq!(summary.app_id, "newest.app");
        assert_eq!((summary.count, summary.unknown), (3, false));
        assert!(!format!("{summary:?}").contains("Private"));
        notices.inbox.mark(newest_id);
        let remaining = notices.unread_summary(&ctx).unwrap();
        assert_eq!(remaining.id, u64::from(older_id));
        assert_eq!(remaining.count, 2);
        notices.inbox.dismiss(older_id);
        assert_eq!(notices.unread_summary(&ctx).unwrap().count, 1);
        let revoked = json!({"notifications":true, "notice_connected":false});
        assert!(notices.unread_summary(&context(&revoked)).is_none());
    }

    #[test]
    fn mixed_unread_count_becomes_exact_when_the_matching_toast_arrives() {
        let settings = json!({
            "notifications":true, "notice_connected":true, "wechat":true,
            "notice_rules":{"wechat":{"receive":true}}
        });
        let ctx = context(&settings);
        let now = Instant::now();
        let mut notices = Notifications::preview_fixture(&settings);
        notices.inbox.push(sample(2), &notices.policy, now, true);
        let mut toast = sample(3);
        toast.app = App::from_id("wechat", "WeChat").unwrap();
        let flash = Notice::from_shell_event(Client::WeChat, 41, 12, toast.created + 1, now);
        let id = flash.id;
        notices.inbox.push(flash.clone(), &notices.policy, now, true);
        notices.inbox.push(flash, &notices.policy, now, true);
        let mixed = notices.unread_summary(&ctx).unwrap();
        assert_eq!(mixed.kind, BannerKind::WeChat);
        assert_eq!(mixed.window, Some((41, 12)));
        assert_eq!((mixed.count, mixed.unknown), (2, true));
        notices.inbox.push(toast.clone(), &notices.policy, now, true);
        notices.inbox.push(toast, &notices.policy, now, true);
        let exact = notices.unread_summary(&ctx).unwrap();
        assert_eq!((exact.count, exact.unknown), (3, false));
        assert_eq!(exact.id, u64::from(id));
        assert!(notices.inbox.by_id(id).unwrap().body.is_empty());
        assert_eq!(notices.inbox.items.len(), 3);
    }

    #[test]
    fn unknown_only_and_filtered_notices_do_not_invent_a_count() {
        let settings = json!({
            "notifications":true, "notice_connected":true, "messages":true, "wechat":true,
            "notice_rules":{"test.app":{"mute":"private"}}
        });
        let ctx = context(&settings);
        let mut notices = Notifications::preview_fixture(&settings);
        assert!(notices.unread_summary(&ctx).is_none());
        let flash = Notice::from_flash(Client::WeChat, 21, 40, 1);
        let id = flash.id;
        notices.inbox.push(flash, &notices.policy, Instant::now(), true);
        let summary = notices.unread_summary(&ctx).unwrap();
        assert_eq!((summary.count, summary.unknown), (0, true));
        notices.inbox.mark(id);
        assert!(notices.unread_summary(&ctx).is_none());
    }

    #[test]
    fn opening_unread_drops_pending_previews_and_restores_the_tools_filter_on_exit() {
        let settings = json!({"notifications":true, "notice_connected":true});
        let ctx = context(&settings);
        let now = Instant::now();
        let mut notices = Notifications::preview_fixture(&settings);
        notices.inbox.hover(true, now);
        notices.inbox.push(sample(2), &notices.policy, now, false);
        notices.screen = Screen::Settings;
        notices.filter = Filter::Muted;
        notices.group = Some("another.app".into());
        notices.search = "old search".into();
        notices.open_unread();
        assert_eq!(notices.screen, Screen::List);
        assert!(notices.filter == Filter::Unread);
        assert!(notices.group.is_none() && notices.search.is_empty());
        assert!(notices.inbox.preview().is_none());
        notices.open_unread();
        notices.leaving(Page::Notifications);
        assert!(notices.filter == Filter::Muted);
        assert_eq!(notices.unread_summary(&ctx).unwrap().count, 2);
        assert!(notices.inbox.preview().is_none());
    }

    #[test]
    fn delayed_island_activation_preserves_other_notices_until_a_manual_switch() {
        let settings = json!({"notifications":true, "notice_connected":true});
        let ctx = context(&settings);
        let mut notices = Notifications::preview_fixture(&settings);
        let clicked = sample(2);
        let id = clicked.id;
        let now = Instant::now();
        notices.focus.begin(&clicked, now);
        notices.inbox.push(clicked, &notices.policy, now, false);
        notices.opening = Some(id);
        notices.expect_activation(id, 9, Some(88), now);
        notices.finish_open(&ctx, id, None, &mut vec![]);
        let event = |seconds| focus::Source::for_test(
            Client::Other, 9, Some("TEST.APP"), now + Duration::from_secs(seconds),
        );
        notices.seen(event(1));
        assert!(!notices.inbox.by_id(id).unwrap().unread);
        assert_eq!(notices.inbox.unread(), 1);
        notices.seen(focus::Source::for_test(
            Client::Other, 10, None, now + Duration::from_millis(1500),
        ));
        notices.seen(event(2));
        assert!(notices.unread_summary(&ctx).is_none());
    }

    #[test]
    fn manual_foreground_only_marks_earlier_notices_from_the_matched_app() {
        let settings = json!({"notifications":true, "notice_connected":true});
        let ctx = context(&settings);
        let mut notices = Notifications::preview_fixture(&settings);
        let mut another = sample(2);
        another.app = App::from_id("another.app", "Test app").unwrap();
        let other_id = another.id;
        let mut later = sample(3);
        let now = Instant::now();
        later.received = now + Duration::from_millis(1);
        let later_id = later.id;
        notices.inbox.items.extend([another, later]);
        notices.seen(focus::Source::for_test(Client::Other, 12, None, now));
        assert_eq!(notices.inbox.unread(), 3);
        notices.seen(focus::Source::for_test(Client::Other, 12, Some("TEST.APP"), now));
        assert_eq!(notices.unread_summary(&ctx).unwrap().count, 2);
        assert!(notices.inbox.by_id(other_id).unwrap().unread);
        assert!(notices.inbox.by_id(later_id).unwrap().unread);
    }

    #[test]
    fn closing_a_chat_window_keeps_the_source_account_for_main_window_fallback() {
        let mut notices = Notifications::default();
        notices.shell_active = true;
        notices.inbox.items.extend([
            Notice::from_flash(Client::WeChat, 31, 10, 1),
            Notice::from_flash(Client::WeChat, 32, 11, 2),
        ]);
        notices.shell_event(clients::DESTROY, 31);
        assert_eq!(notices.inbox.items[0].window, Some((0, 10)));
        assert_eq!(notices.inbox.items[1].window, Some((32, 11)));
    }

    #[test]
    fn focusing_one_account_resolves_its_flashes_and_bound_toasts_only() {
        let mut notices = Notifications::default();
        let mut toast = sample(1);
        toast.app = App::from_id("Tencent.WeChat", "WeChat").unwrap();
        toast.window = Some((31, 10));
        notices.inbox.items.extend([
            Notice::from_flash(Client::WeChat, 31, 10, 1),
            Notice::from_flash(Client::WeChat, 32, 11, 2),
            toast,
        ]);
        notices.seen(focus::Source::for_test(Client::WeChat, 10, None, Instant::now()));
        assert!(!notices.inbox.items[0].unread);
        assert!(notices.inbox.items[1].unread);
        assert!(!notices.inbox.items[2].unread);
    }

    #[test]
    fn a_failed_or_stale_open_does_not_consume_another_notification() {
        let values = json!({"notifications":true,"notice_connected":true});
        let ctx = context(&values);
        let mut notices = Notifications::default();
        let mut out = Vec::new();
        notices.inbox.items.extend([sample(1), sample(2)]);
        let id = notices.inbox.items[0].id;
        let other = notices.inbox.items[1].id;
        notices.opening = Some(id);
        notices.finish_open(&ctx, other, None, &mut out);
        assert!(out.is_empty());
        assert_eq!(notices.opening, Some(id));
        notices.finish_open(&ctx, id, Some("Could not open the app. Try again."), &mut out);
        assert!(matches!(out.first(), Some(Effect::Toast(_))));
        assert_eq!(notices.inbox.unread(), 2);
        assert!(notices.opening.is_none());

        notices.opening = Some(id);
        notices.activation = Some(Activation::new(id, 3, None, Instant::now()));
        notices.leaving(Page::Notifications);
        assert_eq!(notices.opening, Some(id));
        out.clear();
        notices.finish_open(&ctx, id, None, &mut out);
        assert!(!notices.inbox.by_id(id).unwrap().unread);
        assert!(notices.inbox.by_id(other).unwrap().unread);
        assert!(matches!(out.as_slice(), [Effect::Refresh]));
    }

    #[test]
    fn a_feature_switch_alone_does_not_prompt_or_start_the_windows_listener() {
        let values = json!({"notifications":true, "messages":true, "history":true});
        let ctx = context(&values);
        let mut notices = Notifications::default();
        notices.poll(&ctx);
        assert!(notices.feed.is_none() && notices.prompt.is_none());
        assert!(notices.clients.is_none() && notices.storage.is_none());
        assert_eq!(notices.access, Access::Idle);
        assert!(notices.grant(&ctx).is_empty());
    }

    #[test]
    fn disconnect_removes_windows_data_and_leaves_only_opted_in_flash_alerts() {
        let values = json!({"notifications":true, "notice_connected":true, "messages":true, "wechat":true});
        let ctx = context(&values);
        let mut notices = Notifications::default();
        notices.policy = Policy::read(&ctx);
        notices.access = Access::Allowed;
        notices
            .inbox
            .push(sample(1), &notices.policy, Instant::now(), false);
        notices.inbox.push(
            Notice::from_flash(Client::WeChat, 0, 0, 10),
            &notices.policy,
            Instant::now(),
            true,
        );
        assert_eq!(notices.inbox.items.len(), 2);
        let effects = notices.disconnect(&ctx);
        assert!(
            matches!(&effects[0], Effect::Set(key, value) if key == "notice_connected" && value == false)
        );
        assert!(notices.refused);
        assert_eq!(notices.inbox.items.len(), 1);
        assert_eq!(notices.inbox.items[0].app.client, Client::WeChat);
        assert!(notices.inbox.preview().is_none());
    }

    #[test]
    fn notification_activity_never_copies_private_text_from_authorized_previews() {
        let settings = json!({"notifications":true,"notice_connected":true,"messages":true,"notice_other":true});
        let mut ctx = context(&settings);
        let mut notices = Notifications::default();
        notices.access = Access::Allowed;
        notices.policy = Policy::read(&ctx);
        notices.inbox.push(sample(1), &notices.policy, Instant::now(), false);
        let activity = notices.activities(&ctx).pop().unwrap();
        assert_eq!((activity.priority, activity.count), (60, 1));
        assert!(!activity.title.contains("Private"));
        assert!(notices.render(&ctx).iter().any(|row| {
            matches!(row, Row::Item { detail, .. } if detail.contains("Private body"))
        }));
        ctx.page = None;
        let banner = notices.banner(&ctx).unwrap();
        assert_eq!(banner.title, "Private sender");
        assert_eq!(banner.body, "Private body");
    }

    #[test]
    fn disabling_preview_clears_the_body_even_when_history_remains_selected() {
        let values = json!({"notifications":true,"messages":true,"history":true});
        let ctx = context(&values);
        let mut notices = Notifications::default();
        let mut policy = Policy::read(&ctx);
        notices.inbox.push(sample(1), &policy, Instant::now(), false);
        assert!(!notices.inbox.items[0].body.is_empty());
        policy.messages = false;
        notices.inbox.apply(&policy, true, &ctx);
        assert!(notices.inbox.items[0].body.is_empty() && notices.inbox.items[0].title.is_empty());
    }

    #[test]
    fn reading_one_grouped_notice_restores_its_parent_without_clearing_the_group() {
        let values = json!({"notifications":true,"notice_connected":true,"messages":true});
        let ctx = context(&values);
        let mut notices = Notifications::default();
        notices.access = Access::Allowed;
        notices.policy = Policy::read(&ctx);
        for id in [1, 2] {
            notices
                .inbox
                .push(sample(id), &notices.policy, Instant::now(), false);
        }
        let first = |rows: Vec<Row>| {
            rows.into_iter()
                .find_map(|r| {
                    if let Row::Item { id, .. } = r {
                        if id > 100 {
                            return Some(id);
                        }
                    }
                    None
                })
                .unwrap()
        };
        let group = first(notices.render(&ctx));
        assert!(matches!(
            notices.handle(&ctx, Action::Click(group))[0],
            Effect::PushScroll
        ));
        let item = first(notices.render(&ctx));
        assert!(matches!(
            notices.handle(&ctx, Action::Click(item))[0],
            Effect::PushScroll
        ));
        assert_eq!(notices.inbox.unread(), 1);
        assert!(matches!(
            notices.back(&ctx, Page::Notifications).unwrap()[0],
            Effect::PopScroll
        ));
        assert_eq!(notices.group.as_deref(), Some("test.app"));
        assert!(matches!(notices.screen, Screen::List));
        assert!(matches!(
            notices.back(&ctx, Page::Notifications).unwrap()[0],
            Effect::PopScroll
        ));
        assert!(notices.group.is_none());
        assert!(notices.back(&ctx, Page::Notifications).is_none());
    }

    #[test]
    fn back_discards_an_unsaved_rule_and_returns_to_the_exact_origin() {
        let values = json!({"notifications":true,"notice_connected":true});
        let ctx = context(&values);
        for origin in [Screen::Reader(42), Screen::Sources] {
            let mut notices = Notifications::default();
            notices.screen = Screen::App(17);
            notices.previous = Some(origin);
            notices.draft = Some((
                sample(42).app,
                Rule {
                    receive: Some(false),
                    ..Default::default()
                },
            ));
            let out = notices.back(&ctx, Page::Notifications).unwrap();
            assert_eq!(notices.screen, origin);
            assert!(notices.draft.is_none());
            assert!(matches!(out.as_slice(), [Effect::PopScroll, Effect::Refresh]));
        }
    }
}
