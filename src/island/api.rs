//! 灵动岛各功能与主循环的边界。模块只生成展示数据和操作意图，宿主统一处理窗口、焦点和设置。

use serde_json::Value;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WAKE: u32 = WM_APP + 178;

/// 后台线程先把结果写入自己的通道，再唤醒 UI。消息不携带指针、正文或凭据。
pub fn wake(hwnd: isize) {
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(HWND(hwnd as _), WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Page {
    Home,
    Settings,
    Wizard,
    Appearance,
    Permissions,
    Shortcuts,
    Diagnostics,
    Search,
    Music,
    Notifications,
    Mail,
    Translate,
    Weather,
    Calendar,
    Countdown,
    Agents,
    Approvals,
    Quotas,
    Shelf,
    Clipboard,
    Tasks,
    Notes,
    Links,
    Capture,
    Devices,
    Storage,
    Focus,
    Topmost,
    /// 无未读时从顶栏直达的实况页，完整天气和世界时钟仍从工具页进入。
    CurrentWeather,
}

/// 每次调用时重新借用主线程状态。HWND 只在本次打开期间有效，跨线程仅保留 host 作唤醒。
pub struct Context<'a> {
    pub host: isize,
    pub window: isize,
    pub page: Option<Page>,
    pub settings: &'a Value,
    pub enabled: bool,
    pub quiet: bool,
    pub typing: bool,
    pub visible: bool,
    pub foreground: isize,
}

impl Context<'_> {
    /// 所有数据来源的缺省值均为关闭。基本工具在向导完成时由宿主写入其初始偏好。
    pub fn on(&self, key: &str) -> bool {
        self.enabled && self.settings.get(key).and_then(Value::as_bool).unwrap_or(false)
    }
}

/// 按钮编号由各页定义。显示期间不把动态列表的下标当作不可变的请求标识。
#[derive(Clone, Debug)]
pub enum Action {
    SelectDay(String),
    Click(u32),
    Confirmed(u32),
    Edited(u32, String),
    Drag(u32),
    Hover(Option<u32>),
    Drop(Vec<String>),
    ImportText(String),
    ImportCapture(String),
    Seek(u32, f32),
}

/// 能被键盘和鼠标操作的同一组原生控件。调用方传入已通过 i18n::t 的文案。
#[derive(Clone, Debug)]
pub enum Row {
    Heading(String),
    Text(String),
    /// 发起审批的参数保留换行与空白，不能使用普通段落的省略或空白压缩。
    Verbatim {
        caption: String,
        text: String,
    },
    Item {
        id: u32,
        title: String,
        detail: String,
    },
    Toggle {
        id: u32,
        title: String,
        on: bool,
    },
    Buttons(Vec<(u32, String)>),
    NowPlaying(Box<TrackCard>),
    Weather(Box<WeatherCard>),
    /// 过去 24 小时的实测电量。每项为距今分钟数、百分比、是否接入电源，按时间正序。
    BatteryHistory(Vec<(u16, u8, bool)>),
    Progress {
        title: String,
        fraction: f32,
    },
    Timeline {
        track: u32,
        position_ms: u64,
        duration_ms: u64,
        seek: bool,
    },
    Quotas(Vec<Quota>),
    Image {
        id: u32,
        image: std::sync::Arc<tiny_skia::Pixmap>,
        height: f32,
    },
}

/// 顶栏只需要当前地点的气象实况，不携带定位坐标或城市名称。
#[derive(Clone, Debug, PartialEq)]
pub struct WeatherNow {
    pub temperature: f64,
    pub code: Option<u32>,
    pub is_day: bool,
    pub condition: String,
    pub stale: bool,
}

impl WeatherNow {
    /// 统一实况卡、顶栏和读屏的摄氏温标，零度附近不显示负零。
    pub fn temperature_label(&self) -> String {
        if self.temperature.is_finite() {
            format!("{}°C", self.temperature.round() as i32)
        } else {
            "—°C".into()
        }
    }
}

/// 当前天气面板使用同一次观测和当天的预报，缺测项不以 0 代替。
#[derive(Clone, Debug, PartialEq)]
pub struct WeatherCard {
    pub now: WeatherNow,
    pub place: String,
    pub checked: String,
    pub feels: String,
    pub humidity: String,
    pub wind: String,
    pub precipitation: String,
    pub high: Option<f64>,
    pub low: Option<f64>,
}

/// 由播放器提供可用操作。暂停、切歌和拖动都带有刚刚展示的曲目代次。
#[derive(Clone, Debug)]
pub struct TrackCard {
    pub key: u64,
    pub title: String,
    pub subtitle: String,
    pub playing: bool,
    pub buttons: [Option<u32>; 3],
    pub art: Option<std::sync::Arc<tiny_skia::Pixmap>>,
}

impl PartialEq for TrackCard {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
            && self.title == other.title
            && self.subtitle == other.subtitle
            && self.playing == other.playing
            && self.buttons == other.buttons
            && match (&self.art, &other.art) {
                (None, None) => true,
                (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
                _ => false,
            }
    }
}

/// 仅百分比型用量使用环形图。按币种计价的余额保留原值与单位。
#[derive(Clone, Debug, PartialEq)]
pub struct Quota {
    pub id: u32,
    pub source: String,
    pub period: String,
    pub remaining: f32,
}

impl Row {
    pub fn heading(title: impl Into<String>) -> Self {
        Self::Heading(title.into())
    }
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(text.into())
    }
    pub fn progress(title: impl Into<String>, fraction: f32) -> Self {
        Self::Progress {
            title: title.into(),
            fraction,
        }
    }
    pub fn item(id: u32, title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::Item {
            id,
            title: title.into(),
            detail: detail.into(),
        }
    }
    pub fn toggle(id: u32, title: impl Into<String>, on: bool) -> Self {
        Self::Toggle {
            id,
            title: title.into(),
            on,
        }
    }
    pub fn buttons<S: Into<String>>(items: impl IntoIterator<Item = (u32, S)>) -> Self {
        Self::Buttons(items.into_iter().map(|(id, label)| (id, label.into())).collect())
    }
}

/// 顶栏只接收已通过来源权限和隐私策略的展示快照。点击按来源和标识回传，不按标题定位。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Banner {
    pub arrived: std::time::Instant,
    pub page: Page,
    pub id: u64,
    pub kind: BannerKind,
    pub app_id: String,
    pub window: Option<(isize, u32)>,
    pub app: String,
    pub title: String,
    pub body: String,
    pub count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BannerKind {
    WeChat,
    QQ,
    Telegram,
    Mail,
    WeCom,
    DingTalk,
    Feishu,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BannerAction {
    Hover(bool),
    Open,
    Dismiss,
    /// 新来源已接替顶栏提示，只结束旧预览，不标记已读。
    Retire,
}

/// 持续活动。审批用 100，错误或等待用 80，消息用 60，工作用 50，计时用 40，媒体用 20。
#[derive(Clone, Debug, PartialEq)]
pub struct Activity {
    pub page: Page,
    pub priority: u8,
    pub title: String,
    pub count: u32,
}

impl Activity {
    pub fn new(page: Page, priority: u8, title: impl Into<String>, count: u32) -> Self {
        Self {
            page,
            priority,
            title: title.into(),
            count,
        }
    }
}

/// 需要文字输入时使用原生编辑控件。秘密字段不预填，不保存到通用设置或日志。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    Line,
    Multiline,
    Secret,
}

/// 点击、确认和输入的回调总是回到发起页面。仅 Set 可以变更非敏感的模块偏好。
pub enum Effect {
    RecallWeChat(crate::wechat::Session),
    OpenTasksOn(String),
    Refresh,
    Open(Page),
    Detach(Page),
    Close,
    PushScroll,
    PopScroll,
    Toast(String),
    Edit(u32, String, String, InputKind),
    Confirm(u32, String),
    Set(String, Value),
    /// 仅由真实请求触发。None 表示持久卡片，Some 为停留秒数。
    Alert(Page, Option<u32>),
    Dismiss(Page),
    Translate(String),
    AnnotateTranslation {
        source: String,
        text: String,
    },
    Shelf(Vec<String>),
    /// 在主窗口隐藏面板后重新派发给源页，适用于截图等动作。
    AfterClose(u32),
    FinishWizard(bool),
    Reset,
    Export,
    Import,
    Recover,
}

pub trait Module {
    fn banner(&self, _ctx: &Context<'_>) -> Option<Banner> {
        None
    }
    fn banner_action(&mut self, _ctx: &Context<'_>, _id: u64, _action: BannerAction) -> Vec<Effect> {
        Vec::new()
    }
    /// 仅在主循环调用。通常每秒一次，也会在 WAKE 和设置变化后调用。I/O 必须放到后台。
    fn poll(&mut self, _ctx: &Context<'_>) -> Vec<Effect> {
        Vec::new()
    }
    fn activities(&self, _ctx: &Context<'_>) -> Vec<Activity> {
        Vec::new()
    }
    fn rows(&self, ctx: &Context<'_>, page: Page) -> Vec<Row>;
    fn act(&mut self, ctx: &Context<'_>, page: Page, action: Action) -> Vec<Effect>;
    /// 模块有自己的子页面时先在内部返回，根页返回 None，由宿主负责退栈。
    fn back(&mut self, _ctx: &Context<'_>, _page: Page) -> Option<Vec<Effect>> {
        None
    }
    fn leaving(&mut self, _page: Page) {}
    fn shell_event(&mut self, _code: u32, _hwnd: isize) {}
    fn shutdown(&mut self) {}
}
