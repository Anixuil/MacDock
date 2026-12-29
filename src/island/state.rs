//! 由 App 持有的展示状态。任务和页面解耦，关闭面板不会丢失尚未处理的请求。
use super::api::{Action, Activity, Page, Row};
use super::settings::{self, Settings};
use super::strip::Summary;
use crate::i18n::t;
use std::time::{Duration, Instant};

impl Page {
    pub fn label(self) -> &'static str {
        t(match self {
            Self::Home => "Dynamic Island",
            Self::Wizard => "Set up Dynamic Island",
            Self::Search => "Find tools and settings",
            Self::Settings => "Island settings",
            Self::Appearance => "Appearance",
            Self::Permissions => "Features and access",
            Self::Shortcuts => "Keyboard shortcuts",
            Self::Diagnostics => "Island diagnostics",
            Self::Agents => "AI sessions",
            Self::Approvals => "Approvals",
            Self::Quotas => "Usage and quotas",
            Self::Notifications => "Notifications",
            Self::Mail => "Mail",
            Self::Music => "Now playing",
            Self::Translate => "Translate",
            Self::Weather => "World clock and weather",
            Self::CurrentWeather => "Current weather",
            Self::Calendar => "Calendar",
            Self::Countdown => "Workday countdown",
            Self::Shelf => "File shelf",
            Self::Clipboard => "Clipboard",
            Self::Tasks => "To-do list",
            Self::Notes => "Daily notes",
            Self::Links => "Quick links",
            Self::Capture => "Capture",
            Self::Devices => "Devices",
            Self::Storage => "External storage",
            Self::Focus => "Eye care",
            Self::Topmost => "Always on top",
        })
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Permissions => t("Manage sources and privacy"),
            Self::Appearance => t("Appearance, motion and tool order"),
            Self::Shortcuts => t("Open tools from anywhere"),
            Self::Diagnostics => t("Check display, shortcuts and Windows package identity"),
            _ => self.label(),
        }
    }

    pub fn glyph(self) -> char {
        match self {
            Self::Home => '\u{E80F}',
            Self::Wizard | Self::Settings => '\u{E713}',
            Self::Appearance => '\u{E790}',
            Self::Search => '\u{E721}',
            Self::Diagnostics => '\u{E946}',
            Self::Permissions => '\u{E72E}',
            Self::Shortcuts => '\u{E765}',
            Self::Agents => '\u{EA86}',
            Self::Approvals => '\u{E73A}',
            Self::Quotas => '\u{E9D2}',
            Self::Notifications => '\u{EA8F}',
            Self::Mail => '\u{E715}',
            Self::Music => '\u{E8D6}',
            Self::Translate => '\u{F2B7}',
            Self::Weather | Self::CurrentWeather => '\u{E753}',
            Self::Calendar => '\u{E787}',
            Self::Countdown => '\u{E916}',
            Self::Shelf => '\u{E8B7}',
            Self::Clipboard => '\u{E77F}',
            Self::Tasks => '\u{E9D5}',
            Self::Notes => '\u{E70F}',
            Self::Links => '\u{E71B}',
            Self::Capture => '\u{E722}',
            Self::Devices => '\u{E772}',
            Self::Storage => '\u{E88E}',
            Self::Focus => '\u{E7B3}',
            Self::Topmost => '\u{E718}',
        }
    }

    pub fn color(self) -> (u8, u8, u8, u8) {
        match self {
            Self::Approvals | Self::Countdown | Self::Shelf => (255, 190, 95, 255),
            Self::Music | Self::Calendar | Self::Capture => (255, 125, 150, 255),
            Self::Agents | Self::Tasks | Self::Notifications | Self::Focus => (100, 226, 185, 255),
            Self::Translate | Self::Quotas | Self::Topmost => (195, 157, 255, 255),
            Self::Notes | Self::Storage => (251, 213, 113, 255),
            _ => (129, 190, 255, 255),
        }
    }

    pub fn is_setting(self) -> bool {
        matches!(
            self,
            Self::Settings
                | Self::Wizard
                | Self::Permissions
                | Self::Shortcuts
                | Self::Appearance
                | Self::Diagnostics
                | Self::Search
        )
    }

    pub fn is_detachable(self) -> bool {
        matches!(self, Self::Translate | Self::Clipboard)
    }
}

pub const TOOLS: &[Page] = &[
    Page::Agents,
    Page::Music,
    Page::Notifications,
    Page::Shelf,
    Page::Clipboard,
    Page::Tasks,
    Page::Translate,
    Page::Notes,
    Page::Mail,
    Page::Links,
    Page::Capture,
    Page::Devices,
    Page::Approvals,
    Page::Quotas,
    Page::Calendar,
    Page::Weather,
    Page::Countdown,
    Page::Focus,
    Page::Topmost,
    Page::Storage,
];

/// 只保存稳定的工具键，不依赖当前语言或用户排序后的下标。
pub fn tool_name(page: Page) -> &'static str {
    match page {
        Page::Music => "music",
        Page::Agents => "agents",
        Page::Notifications => "notifications",
        Page::Shelf => "shelf",
        Page::Clipboard => "clipboard",
        Page::Tasks => "tasks",
        Page::Notes => "notes",
        Page::Translate => "translate",
        Page::Links => "links",
        Page::Mail => "mail",
        Page::Capture => "capture",
        Page::Devices => "devices",
        Page::Quotas => "quotas",
        Page::Approvals => "approvals",
        Page::Calendar => "calendar",
        Page::Weather => "weather",
        Page::Countdown => "countdown",
        Page::Focus => "focus",
        Page::Topmost => "topmost",
        Page::Storage => "storage",
        _ => "",
    }
}

pub fn rearrange(settings: &serde_json::Value, source: Page, to: usize) -> Option<serde_json::Value> {
    let mut tools = tool_order(settings);
    let from = tools.iter().position(|&p| p == source)?;
    if from == to || to >= tools.len() {
        return None;
    }
    tools.remove(from);
    tools.insert(to, source);
    Some(serde_json::Value::Array(
        tools.into_iter().map(|p| tool_name(p).into()).collect(),
    ))
}

pub fn tool_order(settings: &serde_json::Value) -> Vec<Page> {
    let mut tools = TOOLS.to_vec();
    if let Some(order) = settings["custom_order"].as_array().filter(|o| !o.is_empty()) {
        tools.sort_by_key(|p| {
            order
                .iter()
                .take(TOOLS.len())
                .position(|key| key == tool_name(*p))
                .unwrap_or(usize::MAX)
        });
        return tools;
    }
    let priority: &[Page] = match settings["order"].as_str() {
        Some("media") => &[
            Page::Music,
            Page::Devices,
            Page::Weather,
            Page::Capture,
            Page::Focus,
        ],
        Some("work") => &[
            Page::Tasks,
            Page::Notes,
            Page::Clipboard,
            Page::Shelf,
            Page::Translate,
            Page::Links,
        ],
        _ => &[],
    };
    tools.sort_by_key(|p| priority.iter().position(|x| x == p).unwrap_or(usize::MAX));
    tools
}

/// 在顶栏展示正在进行的工作或即时提醒。未读和天气由各自的入口处理。
pub(super) fn foreground(item: &Activity) -> bool {
    match item.page {
        Page::Music | Page::Approvals | Page::Agents | Page::Capture | Page::Focus
        | Page::Translate | Page::Countdown => true,
        // 通知与邮件只能通过已校验权限、前台和悬停状态的 Inline::present 进入主提示。
        Page::Tasks => item.priority >= 60,
        _ => false,
    }
}

/// 不同模块可同时保持活动。按优先级稳定排序，审批被处理后自动露出下一项。
pub fn summarize(settings: &Settings, activities: &[Activity], open: bool) -> Summary {
    let opts = &settings.values;
    let theme = super::theme::Palette::from_options(opts);
    let primary = activities
        .iter()
        .filter(|a| foreground(a))
        .min_by_key(|a| std::cmp::Reverse(a.priority))
        .cloned();
    let unread = activities
        .iter()
        .filter(|a| matches!(a.page, Page::Notifications | Page::Mail))
        .fold(0u32, |count, item| count.saturating_add(item.count));
    let playing = activities.iter().any(|a| a.page == Page::Music && a.count > 0);
    Summary {
        compact: Default::default(),
        track_key:0,
        track_title:None,
        music_open:false,
        contrast:theme.contrast,
        primary,
        unread,
        playing,
        open,
        cover: None,
        attention: activities
            .iter()
            .any(|a| a.page == Page::Notifications && a.count == 0),
        reduce_motion: settings::flag(opts, "motion_off"),
        glass: super::theme::translucent(opts) && !theme.contrast,
        light: Some(theme.light),
        width_limit: opts["width"].as_u64().unwrap_or(320).clamp(144, 480) as f32,
        rest: opts["idle"].as_u64().unwrap_or(0).min(2) as u8,
        tint: settings::tint(opts),
    }
}

#[derive(Clone, Debug)]
pub enum Target {
    Open(Page),
    Invoke(Action),
    Back,
    Close,
    Detach,
    Reorder(Page, usize),
    PinWindow,
    ResizeWindow,
}

/// 区分手动、自动短提醒、真实请求和文件拖入。临时提醒不能切走用户手动打开的页面。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opening {
    Manual,
    Alert,
    Request,
    Drag,
}

pub struct View {
    pub page: Page,
    pub opening: Opening,
    pub expiry: Option<Instant>,
    pub stack: Vec<(Page, f32)>,
    pub page_scroll: Vec<(Page, f32)>,
    pub rows: Vec<Row>,
    pub tools: Vec<Page>,
    pub banner: Option<String>,
    pub options: serde_json::Value,
    pub step: usize,
    pub detached: bool,
    pub revision: u64,
    pub intent: Option<Target>,
}

impl View {
    pub fn new(page: Page, opening: Opening, detached: bool) -> Self {
        Self {
            page,
            opening,
            expiry: None,
            stack: Vec::new(),
            page_scroll: Vec::new(),
            rows: Vec::new(),
            tools: Vec::new(),
            banner: None,
            options: serde_json::Value::Null,
            step: 0,
            detached,
            revision: 0,
            intent: None,
        }
    }

    pub fn manual(&mut self) {
        self.opening = Opening::Manual;
        self.expiry = None;
    }

    /// 只自动收起用户手动打开的首页或播放器。审批超时和普通提醒由来源独立管理。
    pub fn pointer_left(&mut self, left: bool, now: Instant) {
        if self.opening != Opening::Manual || self.detached || !matches!(self.page, Page::Music | Page::Home)
        {
            return;
        }
        self.expiry =
            (left && settings::flag(&self.options, "close_on_leave")).then(|| now + Duration::from_secs(5));
    }

    pub fn navigate(&mut self, page: Page, scroll: f32) {
        self.manual();
        if self.page != page {
            if self.stack.len() >= 24 {
                self.stack.remove(0);
            }
            if page == Page::Home {
                self.stack.clear()
            } else {
                self.stack.push((self.page, scroll))
            }
            self.page = page;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub fn back(&mut self) -> Option<f32> {
        let (page, scroll) = self.stack.pop()?;
        self.manual();
        self.page = page;
        self.revision = self.revision.wrapping_add(1);
        Some(scroll)
    }

    pub fn show_alert(&mut self, page: Page, seconds: Option<u32>, now: Instant) {
        self.page = page;
        self.opening = if seconds.is_some() {
            Opening::Alert
        } else {
            Opening::Request
        };
        self.expiry = seconds.map(|duration| now + Duration::from_secs(duration.clamp(1, 120) as u64));
        self.revision = self.revision.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_auto_collapse_is_optional_and_cannot_shorten_an_approval() {
        let now = Instant::now();
        let mut view = View::new(Page::Music, Opening::Manual, false);
        view.pointer_left(true, now);
        assert!(view.expiry.is_none());
        view.options = serde_json::json!({"close_on_leave":true});
        view.pointer_left(true, now);
        assert_eq!(view.expiry, Some(now + Duration::from_secs(5)));
        view.pointer_left(false, now);
        assert!(view.expiry.is_none());
        view.show_alert(Page::Approvals, None, now);
        view.pointer_left(true, now);
        assert!(view.expiry.is_none());
        view.show_alert(Page::Music, Some(3), now);
        view.pointer_left(false, now);
        assert_eq!(view.expiry, Some(now + Duration::from_secs(3)));
        view.navigate(Page::Wizard, 0.);
        view.pointer_left(true, now);
        assert!(view.expiry.is_none());
    }
    #[test]
    fn approval_does_not_erase_unread_or_music() {
        let s = Settings::default();
        let mut active = vec![
            Activity::new(Page::Music, 20, "Music", 1),
            Activity::new(Page::Notifications, 10, "Messages", 2),
        ];
        active.push(Activity::new(Page::Approvals, 100, "Approval", 1));
        let data = summarize(&s, &active, false);
        assert_eq!(data.primary.unwrap().page, Page::Approvals);
        assert!(data.playing);
        assert_eq!(data.unread, 2);
        active.pop();
        assert_eq!(summarize(&s, &active, false).primary.unwrap().page, Page::Music);
    }
    #[test]
    fn background_items_leave_the_clock_visible_while_live_work_has_priority() {
        let settings = Settings::default();
        let mut items = vec![
            Activity::new(Page::Notifications, 10, "Unread", 2),
            Activity::new(Page::Mail, 12, "Unread mail", 1),
            Activity::new(Page::Tasks, 40, "Working", 1),
            Activity::new(Page::Weather, 6, "Weather", 1),
        ];
        let idle = summarize(&settings, &items, false);
        assert!(idle.primary.is_none());
        assert_eq!(idle.unread, 3);
        items.push(Activity::new(Page::Music, 20, "Song", 1));
        items.push(Activity::new(Page::Notifications, 60, "New", 1));
        assert_eq!(summarize(&settings, &items, false).primary.unwrap().page, Page::Music);
        items.pop();
        assert_eq!(summarize(&settings, &items, false).primary.unwrap().page, Page::Music);
        items.push(Activity::new(Page::Translate, 50, "Translating", 1));
        assert_eq!(summarize(&settings, &items, false).primary.unwrap().page, Page::Translate);
        items.push(Activity::new(Page::Capture, 80, "Recording", 1));
        assert_eq!(summarize(&settings, &items, false).primary.unwrap().page, Page::Capture);
    }

    #[test]
    fn a_flash_without_a_real_unread_count_only_shows_a_dot() {
        let data = summarize(
            &Settings::default(),
            &[
                Activity::new(Page::Agents, 80, "Waiting", 1),
                Activity::new(Page::Notifications, 10, "New alert", 0),
            ],
            false,
        );
        assert!(data.attention);
        assert_eq!(data.unread, 0);
    }

    #[test]
    fn interaction_cancels_auto_close_and_back_restores_scroll() {
        let mut view = View::new(Page::Home, Opening::Manual, false);
        view.show_alert(Page::Agents, Some(5), Instant::now());
        assert!(view.expiry.is_some());
        view.navigate(Page::Approvals, 82.);
        assert!(view.expiry.is_none());
        assert_eq!(view.back(), Some(82.));
        assert_eq!(view.page, Page::Agents);
        assert_eq!(view.opening, Opening::Manual);
    }

    #[test]
    fn custom_order_never_loses_or_duplicates_tools() {
        let settings = serde_json::json!({"custom_order":["unknown","shelf","shelf","tasks"]});
        let tools = tool_order(&settings);
        assert_eq!(&tools[..2], &[Page::Shelf, Page::Tasks]);
        assert_eq!(tools.len(), TOOLS.len());
        let changed = rearrange(&settings, Page::Mail, 0).unwrap();
        assert_eq!(changed[0], "mail");
        assert!(rearrange(&settings, Page::Home, 4).is_none());
    }
}
