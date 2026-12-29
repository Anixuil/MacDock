//! 灵动岛运行状态由 App 独占。每个服务只管理自己的数据，通过 Effect 提交界面与设置变更。
use super::{
    agents::Agents,
    api::{Action, Activity, Context, Effect, Module, Page, Row},
    editor::Editor,
    settings::{self, Settings},
    shortcuts::Shortcuts,
    state::{self, Opening, View},
    strip::Summary,
    system::System,
    tools::Tools,
};
use crate::flyout::Flyout;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};
use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::GetForegroundWindow};

pub type SharedView = Rc<RefCell<View>>;

#[derive(Default)]
pub struct Host {
    pub(crate) preview: super::banner::Inline,
    pub(crate) presentation:super::presentation::Presentation,
    pub exit: super::exit::Exit,
    pub hwnd: isize,
    pub settings: Settings,
    pub shortcuts: Shortcuts,
    pub editing: Option<Editor>,
    pub view: Option<SharedView>,
    pub extra_view: Option<SharedView>,
    pub extra: Option<Flyout>,
    pub timer: usize,
    pub guide_pending: bool,
    suspended_guide: Option<GuidePosition>,
    pub drag_deadline: Option<Instant>,
    pub before_drag: Option<(View, f32)>,
    pub busy: bool,
    pub visible: bool,
    pub can_reopen: bool,
    pub can_show_notice: bool,
    pub fullscreen: bool,
    pub live: bool,
    pub main_window: isize,
    pub detaching: bool,
    pub last_app: isize,
    banner: Option<Banner>,
    pub activities: Vec<Activity>,
    pub agents: Agents,
    pub tools: Tools,
    pub system: System,
    pub calendar: super::calendar::Calendar,
    pub mail: super::mail::Mail,
    player: super::media::Player,
    notifications: super::notifications::Notifications,
    translator: super::translate::Translate,
}

const GROUPS: &[Page] = &[
    Page::Agents,
    Page::Tasks,
    Page::Capture,
    Page::Calendar,
    Page::Mail,
    Page::Music,
    Page::Notifications,
    Page::Translate,
];

/// 同一模块下的所有页面共用后台连接和状态，避免每次切换页面重启监听。
fn group(page: Page) -> Page {
    match page {
        Page::Quotas | Page::Approvals => Page::Agents,
        Page::Notes | Page::Clipboard | Page::Shelf | Page::Links => Page::Tasks,
        Page::Devices | Page::Storage | Page::Focus | Page::Topmost => Page::Capture,
        Page::Countdown | Page::Weather | Page::CurrentWeather => Page::Calendar,
        _ => page,
    }
}

struct Banner {
    text: String,
    expires: Instant,
    page: Option<Page>,
}

/// 隐藏菜单栏时只保留导航位置。草稿仍由 Settings 独占，不保留旧窗口、按钮或活动正文。
struct GuidePosition {
    stack: Vec<(Page, f32)>,
    page_scroll: Vec<(Page, f32)>,
    scroll: f32,
}

impl Host {
    pub fn enabled(&self) -> bool {
        self.live && self.settings.enabled()
    }

    /// 首次提示让位给设置窗口。手动重开的向导可能本来就在该窗口上方，允许恢复。
    pub(super) fn guide_ready(&self, flyout_open: bool, settings_open: bool) -> bool {
        self.guide_pending
            && !self.exit.waiting
            && !self.fullscreen
            && (self.visible || (!self.live && self.suspended_guide.is_some()))
            && !self.busy
            && self.editing.is_none()
            && !flyout_open
            && (!settings_open || self.suspended_guide.is_some())
    }

    pub(super) fn begin_guide(&mut self) {
        if self.suspended_guide.is_none() || !self.settings.guide_active() {
            self.settings.begin();
        }
    }

    /// 全屏暂时隐藏、等待写入时退出均可恢复，不应持久化为一次跳过。
    pub(super) fn suspend_guide(&mut self, bar_away: bool, scroll: f32) -> bool {
        if !(bar_away || self.exit.waiting) || !self.settings.guide_active() {
            return false;
        }
        let Some(view) = &self.view else { return false };
        let mut view = view.borrow_mut();
        if view.page != Page::Wizard {
            return false;
        }
        self.suspended_guide = Some(GuidePosition {
            stack: std::mem::take(&mut view.stack),
            page_scroll: std::mem::take(&mut view.page_scroll),
            scroll,
        });
        self.guide_pending = true;
        true
    }

    /// 仅在新窗口成功打开后消费暂停记录。原地进入向导时保留当前窗口自己的返回路径。
    pub(super) fn guide_shown(&mut self, new_window: bool) -> Option<f32> {
        self.guide_pending = false;
        let saved = self.suspended_guide.take().filter(|_| new_window)?;
        let mut view = self.view.as_ref()?.borrow_mut();
        view.stack = saved.stack;
        view.page_scroll = saved.page_scroll;
        Some(saved.scroll)
    }

    pub(super) fn discard_guide(&mut self) {
        self.suspended_guide = None;
        self.guide_pending = false;
        self.settings.discard_guide();
    }

    pub fn view_for(&self, extra: bool) -> Option<SharedView> {
        if extra {
            self.extra_view.clone()
        } else {
            self.view.clone()
        }
    }
    pub fn page(&self, extra: bool) -> Option<Page> {
        self.view_for(extra).map(|v| v.borrow().page)
    }
    pub fn window(&self, extra: bool) -> isize {
        if extra {
            self.extra.as_ref().map_or(0, |f| f.hwnd.0 as isize)
        } else {
            self.main_window
        }
    }
    pub fn owns(&self, hwnd: isize) -> bool {
        hwnd != 0 && (self.main_window == hwnd || self.window(true) == hwnd)
    }

    pub fn quiet(&self) -> bool {
        !self.visible || self.fullscreen && settings::flag(&self.settings.values, "quiet")
    }

    fn environment<'a>(
        &self,
        page: Page,
        settings: &'a serde_json::Value,
        explicit: Option<bool>,
    ) -> Context<'a> {
        let on_main = self.page(false).is_some_and(|it| group(it) == group(page));
        let on_extra = self.page(true).is_some_and(|it| group(it) == group(page));
        let extra = explicit.unwrap_or(!on_main && on_extra);
        // 审批需要知道其他页面是否正在编辑，防止普通提醒覆盖用户主动打开的面板。
        let current = if extra { self.page(true) } else { self.page(false) };
        Context {
            host: self.hwnd,
            window: self.window(extra),
            page: current,
            settings,
            enabled: self.enabled(),
            quiet: self.quiet(),
            typing: self.editing.is_some() || self.busy || current == Some(Page::Wizard),
            visible: self.visible
                && (group(page) != Page::Agents || self.can_reopen || current == Some(Page::Approvals)),
            foreground: self.last_app,
        }
    }

    fn module(&mut self, page: Page) -> Option<&mut dyn Module> {
        match group(page) {
            Page::Agents => Some(&mut self.agents),
            Page::Tasks => Some(&mut self.tools),
            Page::Capture => Some(&mut self.system),
            Page::Calendar => Some(&mut self.calendar),
            Page::Mail => Some(&mut self.mail),
            Page::Music => Some(&mut self.player),
            Page::Notifications => Some(&mut self.notifications),
            Page::Translate => Some(&mut self.translator),
            _ => None,
        }
    }

    pub fn leaving(&mut self, page: Page) {
        if self.detaching && page.is_detachable() {
            return;
        }
        if page == Page::Translate {
            self.system.return_to_editor();
        }
        if let Some(module) = self.module(page) {
            module.leaving(page);
        }
    }

    /// 拖入预览暂借当前窗口。不能当作一次正式导航，否则会清掉读信、搜索和未提交内容。
    pub fn preview_shelf(&mut self, scroll: f32) {
        let Some(view) = &self.view else { return };
        let mut current = view.borrow_mut();
        if current.page == Page::Shelf || self.before_drag.is_some() {
            return;
        }
        let mut preview = View::new(Page::Shelf, Opening::Drag, false);
        preview.revision = current.revision.wrapping_add(1);
        let previous = std::mem::replace(&mut *current, preview);
        self.before_drag = Some((previous, scroll));
    }

    pub fn end_shelf_preview(&mut self, committed: bool) -> Option<f32> {
        let (mut old, scroll) = self.before_drag.take()?;
        let view = self.view_for(false)?;
        if committed {
            self.leaving(old.page);
            let mut v = view.borrow_mut();
            v.stack = old.stack;
            v.stack.push((old.page, scroll));
            v.manual();
            return None;
        }
        self.leaving(Page::Shelf);
        let mut v = view.borrow_mut();
        old.revision = v.revision.wrapping_add(1);
        *v = old;
        Some(scroll)
    }

    pub fn shell_event(&mut self, code: u32, hwnd: isize) {
        if !self.enabled() {
            return;
        }
        if let Some(source) = self.module(Page::Notifications) {
            source.shell_event(code, hwnd);
        }
    }

    /// 工具页上次的搜索条件和短时预览是否到期，都不影响默认入口。
    pub(super) fn unread_summary(&self) -> Option<super::notifications::UnreadSummary> {
        let ctx = self.environment(Page::Notifications, &self.settings.values, None);
        self.notifications.unread_summary(&ctx)
    }

    /// 每次单击都重新核对未读。天气页收到新提醒后可以直达通知列表，点已展开的入口则收起。
    pub(super) fn overview_target(&mut self) -> Option<Page> {
        let current = self.page(false);
        if matches!(current, Some(Page::Notifications | Page::Wizard)) {
            return None;
        }
        if self.unread_summary().is_some() {
            self.notifications.open_unread();
            Some(Page::Notifications)
        } else {
            current.is_none().then_some(Page::CurrentWeather)
        }
    }

    /// 只选择一条消息交给顶栏。勿扰、编辑和高优先级操作期间不接管当前内容。
    pub(super) fn message_preview(&mut self) -> Option<super::api::Banner> {
        if !self.enabled() || self.quiet() || self.busy || self.editing.is_some()
            || self.view.is_some() || self.extra_view.is_some() || !self.can_reopen
            || self.banner.is_some() || self.activities.iter().any(|a| a.priority > 60)
        {
            return None;
        }
        let ctx = self.environment(Page::Notifications, &self.settings.values, None);
        let pinned = self.preview.pinned();
        let notice = self.notifications.banner(&ctx);
        let mail = self.mail.banner(&ctx);
        match (notice, mail) {
            (Some(n), Some(m)) => {
                let (latest, older) = if n.arrived >= m.arrived { (n,m) } else { (m,n) };
                if pinned == Some((older.page, older.id)) { return Some(older); }
                // 只保留最新来源的预览，不能在忽略它后把前一条重新弹出。
                self.message_action(older.page,older.id,super::api::BannerAction::Retire);
                Some(latest)
            }
            (n,m) => n.or(m),
        }
    }

    pub(super) fn message_action(&mut self, page: Page, id: u64, action: super::api::BannerAction) -> Vec<Effect> {
        let settings = self.settings.values.clone();
        let ctx = self.environment(page, &settings, None);
        self.module(page).map_or_else(Vec::new, |m| m.banner_action(&ctx, id, action))
    }

    pub fn act(&mut self, page: Page, action: Action, extra: bool) -> Vec<Effect> {
        if page == Page::Diagnostics {
            return super::diagnostics::act(self, action, self.window(extra));
        }
        if page.is_setting() {
            return self.settings.act(page, action);
        }
        if !self.enabled() {
            return vec![];
        }
        let settings = self.settings.values.clone();
        let ctx = self.environment(page, &settings, Some(extra));
        self.module(page)
            .map_or_else(Vec::new, |module| module.act(&ctx, page, action))
    }

    pub fn back(&mut self, page: Page, extra: bool) -> Option<Vec<Effect>> {
        if !self.enabled() {
            return None;
        }
        let settings = self.settings.values.clone();
        let ctx = self.environment(page, &settings, Some(extra));
        self.module(page)?.back(&ctx, page)
    }

    pub fn rows(&mut self, page: Page, extra: bool) -> Vec<Row> {
        if page == Page::Diagnostics {
            return super::diagnostics::rows(self);
        }
        if page.is_setting() {
            return self.settings.rows(page);
        }
        if page == Page::Home || !self.enabled() {
            return vec![];
        }
        let settings = self.settings.values.clone();
        let ctx = self.environment(page, &settings, Some(extra));
        self.module(page).map_or_else(Vec::new, |m| m.rows(&ctx, page))
    }

    pub fn poll(&mut self) -> Vec<(Page, Vec<Effect>)> {
        let settings = self.settings.values.clone();
        let mut output = Vec::new();
        for &key in GROUPS {
            let ctx = self.environment(key, &settings, None);
            if let Some(module) = self.module(key) {
                let events = module.poll(&ctx);
                if !events.is_empty() {
                    output.push((key, events));
                }
            }
        }
        output
    }

    pub fn report(&mut self, message: String) {
        self.banner = Some(Banner {
            text: message,
            expires: Instant::now() + Duration::from_secs(5),
            page: None,
        });
    }

    pub fn expire_banner(&mut self) {
        if self.banner.as_ref().is_some_and(|b| {
            b.expires <= Instant::now()
                || b.page == Some(Page::Devices) && !settings::flag(&self.settings.values, "devices")
        }) {
            self.banner = None;
        }
    }

    fn can_announce_battery(&self) -> bool {
        self.enabled()
            && self.can_show_notice
            && self.can_reopen
            && !self.quiet()
            && !self.busy
            && self.editing.is_none()
            && self.page(false) != Some(Page::Wizard)
            && settings::flag(&self.settings.values, "devices")
            && settings::flag(&self.settings.values, "system_battery_alerts")
            && self.banner.as_ref().is_none_or(|b| b.expires <= Instant::now())
            && self.activities.iter().all(|a| a.priority < 80)
    }

    pub fn entry_page(&self) -> Page {
        if self.activities.iter().all(|a| a.priority < 80) {
            if let Some(target) = self
                .banner
                .as_ref()
                .filter(|b| b.expires > Instant::now())
                .and_then(|b| b.page)
            {
                return target;
            }
        }
        self.activities.iter()
            .find(|item| state::foreground(item))
            .filter(|item| item.priority >= 100 || !settings::flag(&self.settings.values, "home_first"))
            .map_or(Page::Home, |item| item.page)
    }

    /// 重新读取活动快照，不在绘制或菜单栏动画帧内调用模块的后台查询。
    pub fn summary(&mut self) -> Option<Summary> {
        self.activities.clear();
        if !self.enabled() {
            return None;
        }
        let settings = self.settings.values.clone();
        for &key in GROUPS {
            let ctx = self.environment(key, &settings, None);
            if let Some(module) = self.module(key) {
                let activities = module.activities(&ctx);
                self.activities.extend(activities);
            }
        }
        self.activities.sort_by_key(|a| std::cmp::Reverse(a.priority));
        let mut summary = state::summarize(&self.settings, &self.activities, self.view.is_some());
        summary.compact.notifications_open = self.page(false) == Some(Page::Notifications);
        // 天气是空闲胶囊的内容，不作为活动抢占未读或让短线自行展开。
        let weather = self.environment(Page::CurrentWeather, &settings, None);
        summary.compact.weather = self.calendar.strip_weather(&weather);
        summary.compact.weather_pending = summary.compact.weather.is_none()
            && self.calendar.strip_weather_pending(&weather);
        let devices = self.environment(Page::Devices, &settings, None);
        summary.compact.low_battery = self.system.computer_low(&devices);
        if settings::flag(&settings, "music_cover") {
            summary.cover = self.player.cover();
        }
        if summary.primary.as_ref().is_some_and(|it|it.page==Page::Music){
            (summary.track_key,summary.track_title)=self.player.sharing(&settings);
            summary.music_open=self.page(false)==Some(Page::Music);
        }
        self.expire_banner();
        if self.can_announce_battery() {
            if let Some(text) = self.system.battery_banner() {
                self.banner = Some(Banner {
                    text,
                    expires: Instant::now() + Duration::from_secs(5),
                    page: Some(Page::Devices),
                });
            }
        }
        if let Some(banner) = self.banner.as_ref() {
            if summary.primary.as_ref().is_none_or(|a| a.priority < 80) {
                summary.primary = Some(Activity::new(
                    banner.page.unwrap_or(Page::Home),
                    70,
                    &banner.text,
                    0,
                ));
            }
        }
        Some(summary)
    }

    pub fn fill(&mut self, view: &SharedView, extra: bool, force: bool) -> bool {
        let page = view.borrow().page;
        let rows = self.rows(page, extra);
        let options = self.settings.shown(page);
        let banner = self
            .banner
            .as_ref()
            .filter(|b| b.expires > Instant::now())
            .map(|b| b.text.clone());
        let mut v = view.borrow_mut();
        if !force
            && v.options == *options
            && v.banner == banner
            && v.step == self.settings.step
            && same_rows(&v.rows, &rows)
        {
            return false;
        }
        if page == Page::Approvals && !same_actions(&v.rows, &rows) {
            v.revision = v.revision.wrapping_add(1);
        }
        v.options = options.clone();
        v.step = self.settings.step;
        v.rows = rows;
        v.tools = state::tool_order(&v.options);
        v.banner = banner;
        true
    }

    pub fn approval_visible(&self) -> bool {
        self.enabled()
            && !self.quiet()
            && self.editing.is_none()
            && !self.busy
            && self.main_window != 0
            && self.page(false) == Some(Page::Approvals)
            && settings::flag(&self.settings.values, "approval_keys")
            && self
                .activities
                .iter()
                .any(|a| a.page == Page::Approvals && a.priority >= 100)
            && unsafe { GetForegroundWindow() } == HWND(self.main_window as _)
    }

    pub fn playback_shortcut(&self, key: &str) -> Option<Action> {
        self.player.shortcut(key)
    }

    pub fn can_interrupt(&self, seconds: Option<u32>) -> bool {
        if !self.enabled() || self.quiet() || self.editing.is_some() || self.busy {
            return false;
        }
        self.view.as_ref().is_none_or(|v| {
            let v = v.borrow();
            v.page != Page::Wizard && (seconds.is_none() || v.opening == Opening::Alert)
        })
    }

    pub fn shutdown(&mut self) {
        self.shortcuts.stop();
        self.editing = None;
        for &key in GROUPS {
            if let Some(module) = self.module(key) {
                module.shutdown();
            }
        }
        if let Some(mut w) = self.extra.take() {
            w.close();
        }
        self.extra_view = None;
        self.live = false;
    }
}

fn same_actions(a: &[Row], b: &[Row]) -> bool {
    let ids = |row: &Row| match row {
        Row::Buttons(buttons) => buttons.iter().map(|b| b.0).collect::<Vec<_>>(),
        Row::Item { id, .. } | Row::Toggle { id, .. } => vec![*id],
        _ => Vec::new(),
    };
    a.iter().flat_map(ids).eq(b.iter().flat_map(ids))
}

fn same_rows(a: &[Row], b: &[Row]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| match (a, b) {
            (Row::Text(x), Row::Text(y)) | (Row::Heading(x), Row::Heading(y)) => x == y,
            (
                Row::Verbatim { caption, text },
                Row::Verbatim {
                    caption: b,
                    text: other,
                },
            ) => caption == b && text == other,
            (Row::Buttons(x), Row::Buttons(y)) => x == y,
            (Row::Quotas(x), Row::Quotas(y)) => x == y,
            (Row::NowPlaying(x), Row::NowPlaying(y)) => x == y,
            (Row::Weather(x), Row::Weather(y)) => x == y,
            (Row::BatteryHistory(x), Row::BatteryHistory(y)) => x == y,
            (
                Row::Item { id, title, detail },
                Row::Item {
                    id: i,
                    title: s,
                    detail: d,
                },
            ) => id == i && title == s && detail == d,
            (
                Row::Toggle { id, title, on },
                Row::Toggle {
                    id: i,
                    title: s,
                    on: b,
                },
            ) => id == i && title == s && on == b,
            (
                Row::Progress { title, fraction },
                Row::Progress {
                    title: s,
                    fraction: f,
                },
            ) => title == s && fraction == f,
            (
                Row::Timeline {
                    track,
                    position_ms,
                    duration_ms,
                    seek,
                },
                Row::Timeline {
                    track: b,
                    position_ms: p,
                    duration_ms: d,
                    seek: s,
                },
            ) => track == b && position_ms / 1000 == p / 1000 && duration_ms == d && seek == s,
            (
                Row::Image { id, image, height },
                Row::Image {
                    id: i,
                    image: p,
                    height: h,
                },
            ) => id == i && height == h && std::sync::Arc::ptr_eq(image, p),
            _ => false,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn island_click_prefers_unread_then_weather_and_clicking_outside_preserves_unread() {
        use super::super::{banner::Hit, strip::Part, Event};
        use crate::{config::Config, display::Display, dock::Dock, flyout::FlyEv, menubar, App};
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;

        // 仅创建隐藏的测试宿主，不设置 AppBar、不注册热键、不运行系统通知轮询。
        let hwnd = menubar::create_window();
        let mut cfg = Config::default();
        cfg.island_only = true;
        let mut app = App {
            island: Host::default(),
            dock: Dock::new(HWND::default(), cfg, Display::primary()),
            bar: Some(menubar::MenuBar::new_standalone(hwnd)),
            secondary: vec![], genie: None, fly: None, win: None, win_widgets: false,
            fullscreen: false, fs_window: None, bar_away: false, explorer_pid: None,
            desktop_pending: false, started: [false; 5],
        };
        app.island.live = true;
        app.island.settings.values = serde_json::json!({
            "enabled": true, "guide": "completed", "notifications": true, "messages": true,
            "notice_connected": true, "notice_other": true, "motion_off": true, "tools_shelf_off": true,
            "panel_material": 0,
        });
        let model = |app: &App| app.bar.as_ref().unwrap().island.summary().unwrap().clone();
        app.handle_island(Event::StripFocus(None));
        let body = |app: &App| app.bar.as_ref().unwrap().island_action(Part::Body).unwrap();
        let outside = |app: &mut App| {
            let hwnd = app.island.main_window;
            assert_ne!(hwnd, 0);
            assert!(!unsafe { IsWindowVisible(HWND(hwnd as _)).as_bool() });
            app.island_input(hwnd, FlyEv::Deactivated);
            assert!(!model(app).open && app.fly.is_none());
        };
        assert_eq!(body(&app), Hit::Overview);
        app.handle_island(Event::Activate(body(&app)));
        assert_eq!(app.island.page(false), Some(Page::CurrentWeather));
        outside(&mut app);
        assert!(app.fly.is_none() && app.island.view.is_none());

        app.island.notifications = super::super::notifications::Notifications::preview_fixture(&app.island.settings.values);
        app.handle_island(Event::StripFocus(None));
        let alert = model(&app);
        let key = (Page::Notifications, alert.compact.preview.unwrap().id);
        assert!(alert.primary.unwrap().title.starts_with("Test app"));
        assert_eq!(body(&app), Hit::Unread(key.1));
        app.handle_island(Event::StripHover(key, true));
        assert!(model(&app).primary.unwrap().title.contains("Private body"));
        app.island.settings.values["messages"] = false.into();
        app.handle_island(Event::StripHover(key, true));
        assert!(!model(&app).primary.unwrap().title.contains("Private body"));
        app.handle_island(Event::StripHover(key, false));
        for click_menu_bar in [false, true] {
            app.handle_island(Event::Activate(body(&app)));
            assert_eq!(app.island.page(false), Some(Page::Notifications));
            assert_eq!(app.island.unread_summary().unwrap().count, 1);
            if click_menu_bar {
                assert!(app.handle(crate::Ev::Bar(menubar::BarEv::Down(0, 0))));
                assert!(app.island.view.is_none() && app.fly.is_none());
            } else {
                outside(&mut app);
            }
            let restored = model(&app).compact.preview.unwrap();
            assert!(restored.icon_only && restored.count == 1 && restored.id == key.1);
            assert!(app.island.message_preview().is_none());
        }
        // 从实际列表行进入详情，最后一条已读后下次单击应直达实况，不能重新弹出旧预览。
        app.handle_island(Event::Activate(body(&app)));
        let view = app.island.view_for(false).unwrap();
        let id = view.borrow().rows.iter().find_map(|row| match row {
            Row::Item { id, title, .. } if title.contains("Test app") => Some(*id),
            _ => None,
        }).expect("the unread row");
        view.borrow_mut().intent = Some(super::super::state::Target::Invoke(Action::Click(id)));
        app.island_input(app.island.main_window, FlyEv::Data);
        assert!(app.island.unread_summary().is_none());
        outside(&mut app);
        assert!(model(&app).compact.preview.is_none());
        assert_eq!(body(&app), Hit::Overview);
        app.handle_island(Event::Activate(body(&app)));
        assert_eq!(app.island.page(false), Some(Page::CurrentWeather));
        outside(&mut app);
        assert!(app.fly.is_none() && app.island.view.is_none());
        assert!(!unsafe { IsWindowVisible(hwnd).as_bool() });
        app.bar.as_mut().unwrap().shutdown();
    }

    #[test]
    fn a_new_notification_can_be_opened_directly_from_weather() {
        let mut host = Host::default();
        host.live = true;
        host.visible = true;
        host.settings.values = serde_json::json!({
            "enabled": true, "guide": "completed", "notifications": true,
            "notice_connected": true, "notice_qq": true, "wechat": true,
        });
        host.view = Some(Rc::new(RefCell::new(View::new(Page::CurrentWeather, Opening::Manual, false))));
        assert_eq!(host.overview_target(), None);
        host.notifications = super::super::notifications::Notifications::unread_fixture(&host.settings.values);
        assert_eq!(host.overview_target(), Some(Page::Notifications));
        host.view.as_ref().unwrap().borrow_mut().navigate(Page::Notifications, 0.);
        assert_eq!(host.overview_target(), None);
        let unread = host.unread_summary().unwrap();
        assert_eq!((unread.count, unread.unknown), (2, true));
    }

    #[test]
    fn tools_and_activity_navigation_remain_separate_from_the_overview() {
        let mut host = Host::default();
        for page in [Page::Mail, Page::Notifications] {
            host.activities = vec![Activity::new(page, 10, "Unread", 5)];
            assert_eq!(host.overview_target(), Some(Page::CurrentWeather));
            assert_eq!(host.entry_page(), Page::Home);
            host.activities.push(Activity::new(Page::Music, 20, "Track", 1));
            assert_eq!(host.entry_page(), Page::Music);
        }
    }

    /// 只构造向导的内存状态，不创建 HWND 或读取用户配置。
    fn guide_fixture(completed: bool) -> Host {
        let mut host = Host::default();
        host.live = true;
        host.visible = true;
        if completed {
            host.settings.values = serde_json::json!({"guide":"completed","enabled":true,"width":220});
        }
        host.begin_guide();
        host.settings.step = 2;
        assert!(host.settings.change(Page::Wizard, "clipboard", true.into()));
        assert!(host.settings.change(Page::Wizard, "width", 440.into()));
        let mut view = View::new(Page::Wizard, Opening::Manual, false);
        if completed {
            view.stack.push((Page::Settings, 26.));
        }
        host.view = Some(Rc::new(RefCell::new(view)));
        host
    }

    #[test]
    fn fullscreen_preserves_first_setup_without_skipping_or_granting_permissions() {
        let mut host = guide_fixture(false);
        let saved = host.settings.values.clone();
        host.fullscreen = true;
        host.visible = false;
        assert!(host.suspend_guide(true, 72.));
        host.view = None;
        assert!(!host.guide_ready(false, false));
        host.fullscreen = false;
        assert!(!host.guide_ready(false, false));
        host.visible = true;
        assert!(!host.guide_ready(true, false));
        assert!(host.guide_ready(false, false));
        host.begin_guide();
        host.view = Some(Rc::new(RefCell::new(View::new(Page::Wizard, Opening::Alert, false))));
        assert_eq!(host.guide_shown(true), Some(72.));
        assert!(!host.guide_pending);
        assert_eq!(host.settings.step, 2);
        assert_eq!(host.settings.shown(Page::Wizard)["clipboard"], true);
        assert!(host.settings.first_run() && !host.enabled());
        assert_eq!(host.settings.values, saved);
        assert!(!host.suspend_guide(false, 0.));
    }

    #[test]
    fn fullscreen_restores_manually_reopened_setup_and_its_return_path() {
        let mut host = guide_fixture(true);
        let saved = host.settings.values.clone();
        assert!(host.suspend_guide(true, 48.));
        host.view = None;
        assert!(host.guide_ready(false, true));
        host.begin_guide();
        let view = Rc::new(RefCell::new(View::new(Page::Wizard, Opening::Alert, false)));
        host.view = Some(view.clone());
        assert_eq!(host.guide_shown(true), Some(48.));
        assert_eq!(view.borrow().opening, Opening::Alert);
        assert_eq!(view.borrow_mut().back(), Some(26.));
        assert_eq!(view.borrow().page, Page::Settings);
        assert!(host.enabled());
        assert_eq!(host.settings.shown(Page::Wizard)["width"], 440);
        assert_eq!(host.settings.values, saved);
        assert!(!host.guide_ready(false, false));
    }

    #[test]
    fn cancelled_exit_resumes_setup_but_final_exit_discards_only_the_draft() {
        for completed in [false, true] {
            let mut host = guide_fixture(completed);
            let saved = host.settings.values.clone();
            host.exit.waiting = true;
            assert!(host.suspend_guide(false, 24.));
            host.view = None;
            assert!(!host.guide_ready(false, false));
            host.exit.waiting = false;
            assert!(host.guide_ready(false, false));
            host.begin_guide();
            assert_eq!(host.settings.step, 2);
            assert_eq!(host.settings.shown(Page::Wizard)["width"], 440);
            host.discard_guide();
            assert!(!host.settings.guide_active());
            assert!(!host.guide_ready(false, false));
            assert_eq!(host.settings.first_run(), !completed);
            assert_eq!(host.settings.values, saved);
            host.begin_guide();
            assert_eq!(host.settings.step, 0);
            assert!(!settings::flag(host.settings.shown(Page::Wizard), "clipboard"));
        }
    }

    #[test]
    fn temporary_file_drop_restores_reader_without_popping_the_inner_stack() {
        let mut host = Host::default();
        let mut mail = View::new(Page::Mail, Opening::Manual, false);
        mail.stack.push((Page::Home, 12.));
        mail.page_scroll.push((Page::Mail, 206.));
        mail.rows = vec![Row::text("Synthetic message")];
        host.view = Some(Rc::new(RefCell::new(mail)));
        host.preview_shelf(386.);
        assert_eq!(host.page(false), Some(Page::Shelf));
        assert_eq!(host.end_shelf_preview(false), Some(386.));
        let restored = host.view.as_ref().unwrap().borrow();
        assert_eq!(restored.page, Page::Mail);
        assert_eq!(restored.stack, vec![(Page::Home, 12.)]);
        assert_eq!(restored.page_scroll, vec![(Page::Mail, 206.)]);
        assert_eq!(restored.rows.len(), 1);
    }

    #[test]
    fn requests_require_a_visible_entry_and_ordinary_alerts_do_not_interrupt_editing() {
        let mut host = Host::default();
        host.live = true;
        host.visible = true;
        host.settings.values = serde_json::json!({"enabled":true,"guide":"completed"});
        assert!(
            !host
                .environment(Page::Agents, &host.settings.values, None)
                .visible
        );
        host.can_reopen = true;
        host.view = Some(Rc::new(RefCell::new(View::new(
            Page::Tasks,
            Opening::Manual,
            false,
        ))));
        assert!(!host.can_interrupt(Some(5)));
        assert!(host.can_interrupt(None));
        host.busy = true;
        assert!(!host.can_interrupt(None));
        host.busy = false;
        host.visible = false;
        assert!(!host.can_interrupt(None));
    }

    #[test]
    fn low_battery_waits_for_a_visible_slot_and_approvals_always_win() {
        let mut host = Host::default();
        host.live = true;
        host.visible = true;
        host.can_reopen = true;
        host.settings.values = serde_json::json!({"enabled":true,"guide":"completed","devices":true,"system_battery_alerts":true});
        assert!(!host.can_announce_battery());
        host.can_show_notice = true;
        assert!(host.can_announce_battery());
        host.activities.push(Activity::new(Page::Music, 20, "Example", 1));
        host.settings.values["home_first"] = true.into();
        assert_eq!(host.entry_page(), Page::Home);
        host.settings.values["home_first"] = false.into();
        host.report("Saved".into());
        assert!(!host.can_announce_battery());
        assert_eq!(host.entry_page(), Page::Music);
        host.banner.as_mut().unwrap().page = Some(Page::Devices);
        assert_eq!(host.entry_page(), Page::Devices);
        host.activities
            .insert(0, Activity::new(Page::Approvals, 100, "Example", 1));
        host.settings.values["home_first"] = true.into();
        assert_eq!(host.entry_page(), Page::Approvals);
        host.banner = None;
        assert!(!host.can_announce_battery());
    }

    #[test]
    fn old_approval_buttons_do_not_match_the_next_request() {
        let previous = vec![Row::buttons([(202, "Accept"), (203, "Return")])];
        let current = vec![Row::buttons([(212, "Accept"), (213, "Return")])];
        assert!(!same_actions(&previous, &current));
        assert!(same_actions(&previous, &previous));
    }
}
