//! 菜单栏内的灵动岛。坐标以当前屏幕的逻辑像素为准，绘制、点击、拖放和面板锚点共用布局结果。
use super::api::{Activity, Page};
use super::motion::{now, Spring};
use super::shared::{Hero, Mask};
use crate::gfx::{self, Font};
use std::sync::Arc;
use std::time::Instant;
use tiny_skia::{BlendMode, IntRect, Pixmap, PixmapMut, PixmapPaint, Transform};
use windows::Win32::Foundation::RECT;

mod content;
mod layout;
#[cfg(test)]
mod motion_tests;
mod surface;
use content::Content;
use surface::Material;

const BAR: f32 = 30.;
const HEIGHT: f32 = 24.;
const HANDLE: f32 = 46.;
const HANDLE_HIT: f32 = 86.;
// 悬停展开后至少覆盖原有热区，防止鼠标静止在短线边缘时反复开合。
const IDLE: f32 = HANDLE_HIT;
const ICON: f32 = 28.;
const CLEARANCE: f32 = 6.;
const EASE_MS: f32 = 230.;

/// 主循环提交顶栏可见的系统状态和消息快照。展开与收起由面板、指针和焦点共同决定。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Compact {
    pub offline: bool,
    pub low_battery: bool,
    /// 当前地点的天气快照。只有已配置但尚未取得数据时才显示温度占位。
    pub weather: Option<super::api::WeatherNow>,
    pub weather_pending: bool,
    pub preview: Option<Preview>,
    /// 未读提醒仍占据主体时，审批、录屏等活动可以单独在右侧响应点击。
    pub status: Option<Activity>,
    /// 面板已打开时，区分“进入通知列表”和“收起当前列表”的读屏语义。
    pub notifications_open: bool,
}

/// 正文只从当前获准的活动标题取得。应用闪烁只表示还有提醒，不累加到确切条数。
#[derive(Clone, Debug)]
pub(crate) struct Preview {
    pub id: u64,
    pub icon: Option<Arc<Pixmap>>,
    pub count: u32,
    pub unknown: bool,
    pub icon_only: bool,
}

impl Preview {
    /// 混合来源以已知条数为下限。没有确切条数时由绘制层显示提示点。
    pub(crate) fn count_label(&self) -> Option<String> {
        match self.count {
            0 => None,
            100.. => Some("99+".into()),
            n if self.unknown => Some(format!("{n}+")),
            n => Some(n.to_string()),
        }
    }
}

impl PartialEq for Preview {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.count == other.count
            && self.unknown == other.unknown
            && self.icon_only == other.icon_only
            && match (&self.icon, &other.icon) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

/// 同一帧的绘制、指针命中与辅助功能子控件使用相同的水平分区。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Part {
    Body,
    Status,
    Tools,
    Dismiss,
    Playback,
}

/// 末端按钮从右向左排布，压下时仅缩放外轮廓，不缩小命中区域。
#[derive(Clone, Copy, Default)]
struct Controls {
    end: Option<Part>,
    playback: bool,
    /// 相对于左边缘的分界线。只在当前帧确实能显示活动标题时发布。
    status_offset: Option<f32>,
}

impl Controls {
    const END: f32 = 30.;
    const PLAY: f32 = 26.;

    fn width(self) -> f32 {
        match (self.end, self.playback) {
            (None, _) => 0.,
            (_, true) => Self::END + Self::PLAY,
            _ => Self::END,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Summary {
    pub compact: Compact,
    pub primary: Option<Activity>,
    pub unread: u32,
    pub attention: bool,
    pub playing: bool,
    pub cover: Option<Arc<Pixmap>>,
    /// 只有未被歌词、提醒覆盖的完整曲名可交给跨窗过渡层。
    pub track_key: u64,
    pub track_title: Option<String>,
    pub music_open: bool,
    pub contrast: bool,
    pub open: bool,
    pub light: Option<bool>,
    pub glass: bool,
    pub reduce_motion: bool,
    pub width_limit: f32,
    pub rest: u8,
    pub tint: [u8; 3],
}

impl Summary {
    /// 右侧活动只与通知共存。邮件和媒体继续使用各自原有的按钮及标题布局。
    fn notice_status(&self) -> Option<&Activity> {
        self.compact.status.as_ref().filter(|_| {
            self.compact.preview.is_some()
                && self.primary.as_ref().is_some_and(|a| a.page == Page::Notifications)
        })
    }
}

impl PartialEq for Summary {
    fn eq(&self, rhs: &Self) -> bool {
        self.compact == rhs.compact
            && self.primary == rhs.primary
            && self.unread == rhs.unread
            && self.attention == rhs.attention
            && self.playing == rhs.playing
            && self.track_key == rhs.track_key
            && self.track_title == rhs.track_title
            && self.music_open == rhs.music_open
            && self.contrast == rhs.contrast
            && self.open == rhs.open
            && self.light == rhs.light
            && self.glass == rhs.glass
            && self.reduce_motion == rhs.reduce_motion
            && self.rest == rhs.rest
            && self.tint == rhs.tint
            && self.width_limit == rhs.width_limit
            && match (&self.cover, &rhs.cover) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Span {
    pub center: f32,
    pub width: f32,
}

impl Span {
    pub fn left(self) -> f32 {
        self.center - self.width * 0.5
    }
    pub fn right(self) -> f32 {
        self.center + self.width * 0.5
    }
    fn blend(self, to: Self, t: f32) -> Self {
        Self {
            center: self.center + (to.center - self.center) * t,
            width: self.width + (to.width - self.width) * t,
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Space {
    pub screen: f32,
    pub left: f32,
    pub right: f32,
}

impl Space {
    fn fit(self, target: Span) -> Option<Span> {
        let left = self.left + CLEARANCE;
        let right = self.right - CLEARANCE;
        if right - left < ICON {
            return None;
        }
        let width = target.width.min(right - left);
        let half = width / 2.;
        Some(Span {
            width,
            center: target.center.max(left + half).min(right - half),
        })
    }

    /// 先缩短文案，再仅留图标，最后才向一侧让位。没有空间时不留下透明点击区。
    pub fn place(self, desired: f32, compact: f32) -> Option<Span> {
        self.place_with_fallback(desired, compact, ICON)
    }

    /// 居中宽度不足时，通知仍可利用较宽一侧的空隙，同时保住图标和数字。
    fn place_with_fallback(self, desired: f32, compact: f32, fallback: f32) -> Option<Span> {
        let center = self.screen * 0.5;
        let room = 2. * ((center - self.left).min(self.right - center) - CLEARANCE);
        let width = if desired <= room {
            desired
        } else if compact <= room {
            room
        } else {
            fallback
        };
        self.fit(Span { center, width })
    }
}

/// 用最后实际提交的几何和速度接续。中心、宽度与高度共用同一条时间曲线。
#[derive(Clone, Copy, Default)]
struct Velocity {
    center: f32,
    width: f32,
    height: f32,
}

struct Transition {
    from: Span,
    to: Span,
    start_height: f32,
    end_height: f32,
    start: Instant,
    velocity: Velocity,
    moving: bool,
}

impl Transition {
    fn current(&self, at: Instant) -> (Span, f32, Velocity, bool) {
        let duration = EASE_MS / 1000.;
        let t = at.saturating_duration_since(self.start).as_secs_f32() / duration;
        if !self.moving || t >= 1. {
            return (self.to, self.end_height, Velocity::default(), false);
        }
        // 五次曲线在两端速度为零。额外项延续换向时的真实导数，随后快速衰减。
        let u = 1. - t;
        let ease = 1. - (1. + 4. * t) * u.powi(4);
        let carry = t * u.powi(4) * duration;
        let speed = |a: f32, b: f32, v: f32| u.powi(3) * (20. * t * (b - a) / duration + (1. - 5. * t) * v);
        let mut span = self.from.blend(self.to, ease);
        span.center += self.velocity.center * carry;
        span.width += self.velocity.width * carry;
        let h =
            self.start_height + (self.end_height - self.start_height) * ease + self.velocity.height * carry;
        let velocity = Velocity {
            center: speed(self.from.center, self.to.center, self.velocity.center),
            width: speed(self.from.width, self.to.width, self.velocity.width),
            height: speed(self.start_height, self.end_height, self.velocity.height),
        };
        (span, h, velocity, true)
    }

    fn bounds(&self) -> (f32, f32) {
        // t·(1−t)^4 的峰值为 0.08192。含换向余量，避免前一帧的边缘留在脏区之外。
        let reserve =
            2. + (self.velocity.center.abs() + self.velocity.width.abs() * 0.5) * 0.082 * EASE_MS / 1000.;
        (
            self.from.left().min(self.to.left()) - reserve,
            self.from.right().max(self.to.right()) + reserve,
        )
    }
}

/// 只存没有灵动岛的局部菜单栏底图。任何重画都从干净的底图开始，折射不会累加。
struct Tile {
    x: i32,
    base: Pixmap,
}

/// 当前已提交的轮廓。共享元素和可点击范围都从此帧读取，不能从尚未画出的目标猜测。
#[derive(Clone, Copy, Default)]
struct Frame {
    span: Span,
    height: f32,
    radius: f32,
}

impl Frame {
    fn new(span: Span, height: f32, pressure: f32) -> Self {
        let inset = pressure * 1.35;
        let height = (height - inset).clamp(0., HEIGHT + 0.8);
        let span = Span {
            width: (span.width - 2. * inset).max(1.),
            ..span
        };
        Self {
            span,
            height,
            radius: (height * 0.5 - pressure * 0.8).max(0.).min(span.width * 0.5),
        }
    }
}

#[derive(Default)]
pub struct Strip {
    data: Option<Summary>,
    space: Space,
    dpi: f32,
    transition: Option<Transition>,
    displayed: Option<(Span, f32)>,
    velocity: Velocity,
    frame: Option<Frame>,
    controls: Controls,
    pointer_x: Option<i32>,
    transitioning: bool,
    sampled: Option<Instant>,
    tile: Option<Tile>,
    pub hovered: bool,
    pub pressed: bool,
    /// 由宿主管理显式键盘和读屏焦点，鼠标悬停独立反馈。
    pub focused: Option<Part>,
    reduced: bool,
    material: Material,
    content: Content,
    mask: Mask,
    pending_refresh: bool,
    start: Option<Instant>,
}

impl Strip {
    pub(crate) fn summary(&self) -> Option<&Summary> {
        self.data.as_ref()
    }

    pub fn update(&mut self, next: Option<Summary>) -> bool {
        if next.is_none() {
            let was_enabled = self.data.is_some();
            *self = Self::default();
            return was_enabled;
        }
        if self.data == next && !self.pending_refresh {
            return false;
        }
        if self
            .data
            .as_ref()
            .zip(next.as_ref())
            .is_some_and(|(before, after)| before.track_key != after.track_key)
        {
            self.mask = Mask::default();
        }
        self.data = next;
        self.pending_refresh = true;
        true
    }

    /// 权限或可见来源改变时，原文字、缩略图和跨窗锚点立即失效。
    pub fn clear_history(&mut self) {
        self.content = Content::default();
        self.mask = Mask::default();
        self.pending_refresh = true;
    }

    pub fn reset_pointer(&mut self) -> bool {
        let changed = self.hovered || self.pressed;
        self.hovered = false;
        self.pressed = false;
        self.pointer_x = None;
        changed
    }

    /// 只重新调度胶囊区域，不因连续指针事件反复测量整条菜单栏。
    pub fn pointer(&mut self, x_dip: f32, y_dip: f32) {
        if self.tile.is_none() || !x_dip.is_finite() || !y_dip.is_finite() {
            return;
        }
        let x = (x_dip * self.dpi).round() as i32;
        let previous = self.pointer_x.replace(x).and_then(|p| self.part(p));
        let moved = !self.reduced && self.material.pointer(x_dip, y_dip, now());
        if moved || previous != self.part(x) {
            self.transitioning = true;
        }
    }

    pub fn target(&self) -> Option<Span> {
        self.transition.as_ref().map(|t| t.to)
    }

    pub fn visual_span(&self) -> Option<Span> {
        self.frame.map(|f| f.span)
    }

    pub fn music_anchor(&self) -> Option<Hero> {
        if self.pending_refresh || self.tile.is_none() {
            return None;
        }
        self.content
            .anchor(self.data.as_ref()?, self.frame?, self.dpi, self.controls)
    }

    /// 真正得到过渡层呈现确认后才隐藏对应内容。掩码本身不改变胶囊大小和命中区。
    pub fn set_handoff(&mut self, mask: Mask) -> bool {
        if self.mask == mask {
            return false;
        }
        self.mask = mask;
        self.tile.is_some()
    }

    pub fn can_show_notice(&self) -> bool {
        self.tile.is_some()
            && self
                .space
                .place(200., 104.)
                .is_some_and(|slot| slot.width >= 154.)
    }

    pub fn label(&self) -> Option<&str> {
        let data = self.data.as_ref()?;
        if self.hide_preview_title(data) {
            return None;
        }
        let item = data.primary.as_ref()?;
        if item.page == Page::Music && data.music_open {
            Some(Page::Music.label())
        } else {
            Some(&item.title)
        }
    }

    /// 常驻通知仅在指针或键盘进入后附加来源和总数。邮件沿用自己的隐私设置。
    fn hide_preview_title(&self, data: &Summary) -> bool {
        if data.notice_status().is_some() {
            return true;
        }
        data.compact.preview.as_ref().is_some_and(|p| p.icon_only)
            && !(data.primary.as_ref().is_some_and(|a| a.page == Page::Notifications)
                && (self.hovered || self.focused.is_some()))
    }

    fn hit_span(&self) -> Option<Span> {
        // 按下时内缩只影响绘制，边缘处按下再松开仍然属于同一次点击。
        let current = self.displayed.map(|(span, _)| span).or_else(|| self.target())?;
        // 短线只有 4 DIP 高。整行有足够的垂直点击空间，横向永远让开两侧原有按钮。
        let width = if self.data.as_ref()?.primary.is_none() && self.frame.is_none_or(|f| f.height < 20.) {
            current.width.max(HANDLE_HIT)
        } else {
            current.width.max(ICON)
        };
        self.space.fit(Span {
            center: current.center,
            width,
        })
    }

    pub fn hit(&self, x_px: i32) -> bool {
        self.zone().is_some_and(|r| (r.left..r.right).contains(&x_px))
    }

    /// 只发布实际呈现的按钮。先换算共享边界，避免小数缩放时相邻控件相差一个像素。
    fn regions(&self) -> impl Iterator<Item = (Part, RECT)> {
        let mut body = self.zone().unwrap_or_default();
        let right = body.right;
        let mut split = |part: Part, inset: f32| {
            let left = (right - (inset * self.dpi).round() as i32).max(body.left);
            let rect = RECT { left, ..body };
            body.right = left;
            (part, rect)
        };
        let end = self.controls.end.map(|part| split(part, Controls::END));
        let play = self
            .controls
            .playback
            .then(|| split(Part::Playback, self.controls.width()));
        let status = self.controls.status_offset.map(|offset| {
            // 按下时只收紧可见轮廓。分界线始终以未按下的按钮边界计算，避免抬起时串到另一侧。
            let left = (body.left + (offset * self.dpi).round() as i32).min(body.right);
            let bounds = RECT { left, ..body };
            body.right = left;
            (Part::Status, bounds)
        });
        [Some((Part::Body, body)), status, play, end]
            .into_iter()
            .flatten()
            .filter(|(_, r)| r.right > r.left)
    }

    pub(crate) fn part(&self, x_px: i32) -> Option<Part> {
        self.regions()
            .find_map(|(part, r)| (r.left..r.right).contains(&x_px).then_some(part))
    }

    pub(crate) fn has_part(&self, part: Part) -> bool {
        self.regions().any(|(id, _)| id == part)
    }

    pub(crate) fn source_visible(&self) -> bool {
        self.frame.is_some_and(|frame| self.content.source_visible(frame, self.controls))
    }

    pub(crate) fn parts(&self) -> Vec<(Part, RECT)> {
        self.regions().collect()
    }

    pub fn zone(&self) -> Option<RECT> {
        let s = self.hit_span()?;
        Some(RECT {
            left: (s.left() * self.dpi).ceil() as i32,
            top: 0,
            right: (s.right() * self.dpi).floor() as i32,
            bottom: (BAR * self.dpi).round() as i32,
        })
    }

    /// 完成帧真正画出后才结束过渡，暂停调度时仍能补上终态。
    pub fn transitioning(&self) -> bool {
        self.tile.is_some() && self.transitioning
    }

    /// 用上一次实际绘制的时间排除已完成的通道，不能按当前时间先排除尚未画出的终态。
    pub fn animation_deadline(&self) -> Option<Instant> {
        if !self.transitioning() { return None; }
        let tx = self.transition.as_ref()?;
        let sampled = self.sampled.unwrap_or(tx.start);
        let geometry = (tx.moving).then(|| tx.start + std::time::Duration::from_millis(EASE_MS as u64))
            .filter(|&end| end > sampled);
        [geometry, self.material.deadline(sampled), self.content.deadline(sampled)]
            .into_iter().flatten().min()
    }

    /// 稳态只为可见的音波或未读点唤醒。减弱动效和高对比模式无需装饰计时器。
    pub fn pulse_period(&self) -> u32 {
        if self.reduced || self.transitioning() || self.tile.is_none() {
            return 0;
        }
        self.frame
            .filter(|f| f.height >= 20.)
            .map_or(0, |frame| self.content.pulse_period(frame, self.controls))
    }

    fn hide(&mut self) {
        self.transition = None;
        self.transitioning = false;
        self.sampled = None;
        self.displayed = None;
        self.frame = None;
        self.controls = Controls::default();
        self.velocity = Velocity::default();
        self.tile = None;
        self.reset_pointer();
        self.material.clear_pointer();
        self.clear_history();
        self.pending_refresh = false;
    }

    pub fn prepare(&mut self, base: &Pixmap, space: Space, dpi: f32, dark_text: bool, reduce: bool) {
        self.prepare_at(base, space, dpi, dark_text, reduce, now())
    }

    fn prepare_at(
        &mut self,
        base: &Pixmap,
        space: Space,
        dpi: f32,
        dark_text: bool,
        reduce: bool,
        at: Instant,
    ) {
        if !dpi.is_finite() || dpi <= 0. || self.data.is_none() {
            self.hide();
            return;
        }
        let data = self.data.as_ref().unwrap();
        let reset = self.frame.is_none() || self.dpi != dpi;
        self.space = space;
        self.dpi = dpi;
        self.reduced = reduce || data.reduce_motion || data.contrast;
        let instant = reset || self.reduced;
        let idle = data.primary.is_none();
        let engaged = self.hovered || self.focused.is_some();
        let resting = idle
            && !engaged
            && !data.open
            && data.rest != 1
            && !data.compact.offline
            && !data.compact.low_battery
            && data.unread == 0
            && !data.attention;
        let font = Font {
            face: gfx::ui_face(),
            px: (12.4 * dpi).round().max(1.) as i32,
            weight: 550,
        };
        // 同行时唯一允许绘制的文字是活动标题，悬停和键盘聚焦也不能带出通知正文。
        let title = if let Some(status) = data.notice_status() {
            clean_title(status.title.trim())
        } else {
            data.primary
                .as_ref()
                .filter(|_| !self.hide_preview_title(data))
                .map(|a| clean_title(&a.title))
                .unwrap_or_default()
        };
        self.content.measure(data, dpi, dark_text, engaged, at, instant);
        let desired = if resting {
            HANDLE
        } else {
            self.content.preferred_width(data, &title, font, dpi)
        };
        let slot = if let Some(minimum) = self.content.notice_width() {
            let paired = minimum + layout::STATUS_MIN;
            if data.notice_status().is_some() && !title.is_empty() {
                // 放不下可辨认的活动标题时，不留一块可点击的空白。
                if space.right - space.left - 2. * CLEARANCE < paired {
                    space.place_with_fallback(minimum, minimum, minimum)
                } else {
                    space.place_with_fallback(desired, paired, paired)
                }
            } else {
                space.place_with_fallback(desired, minimum, minimum)
            }
        } else if let Some(compact) = self.content.weather_width().filter(|_| !resting) {
            // 描述只在居中区域能完整容纳时展示，不为一段省略文字挤占两侧菜单。
            let compact = compact.min(desired);
            space.place_with_fallback(desired, desired, compact)
        } else {
            space.place(desired, if resting { HANDLE } else { 56. })
        };
        let Some(target) = slot else {
            self.hide();
            return;
        };
        let height = if resting {
            if data.rest == 2 {
                0.
            } else {
                4.
            }
        } else {
            HEIGHT
        };
        self.start.get_or_insert(at);
        if instant
            || self
                .transition
                .as_ref()
                .is_none_or(|t| t.to != target || t.end_height != height)
        {
            let (from, h) = if instant {
                (target, height)
            } else {
                self.displayed
                    .and_then(|(s, h)| space.fit(s).map(|s| (s, h)))
                    .unwrap_or((target, height))
            };
            let moving = !instant && (from != target || (h - height).abs() > 0.001);
            self.displayed = Some((from, h));
            if !moving {
                self.velocity = Velocity::default();
            }
            self.transition = Some(Transition {
                from,
                to: target,
                start_height: h,
                end_height: height,
                start: at,
                velocity: self.velocity,
                moving,
            });
        }
        let tx = self.transition.as_ref().unwrap();
        let (left, right) = tx.bounds();
        let x = (left * dpi).floor().max(0.) as i32;
        let end = (right * dpi).ceil().min(base.width() as f32) as i32;
        let Some(background) =
            IntRect::from_xywh(x, 0, (end - x).max(1) as u32, base.height()).and_then(|r| base.clone_rect(r))
        else {
            self.hide();
            return;
        };
        self.tile = Some(Tile { x, base: background });
        self.material
            .retarget(data, dark_text, self.hovered, self.pressed, at, instant);
        self.content
            .prepare(data, &title, target.width, font, dpi, at, instant);
        self.transitioning = tx.current(at).3 || self.material.running(at) || self.content.running();
        if instant {
            self.frame = Some(Frame::new(target, height, self.material.pressure(at)));
        }
        self.pending_refresh = false;
    }

    pub fn paint(&mut self, pm: &mut PixmapMut<'_>) -> Option<RECT> {
        self.paint_at(pm, now())
    }

    fn paint_at(&mut self, pm: &mut PixmapMut<'_>, at: Instant) -> Option<RECT> {
        let (tile, tx) = (self.tile.as_ref()?, self.transition.as_ref()?);
        let (mut span, height, velocity, moving) = tx.current(at);
        span.width = span.width.max(ICON);
        span = self.space.fit(span)?;
        let height = height.clamp(0., HEIGHT + 0.8);
        self.displayed = Some((span, height));
        self.velocity = velocity;
        // 按压直接由菜单栏窗口消息触发，没有新的数据快照也必须响应。
        self.material
            .interact(self.hovered, self.pressed, at, self.reduced);
        let frame = Frame::new(span, height, self.material.pressure(at));
        self.frame = Some(frame);
        self.controls = self.content.controls(span.width, height);
        self.content.advance(at);
        self.transitioning = moving || self.material.running(at) || self.content.running();
        self.sampled = Some(at);
        let dirty = RECT {
            left: tile.x,
            top: 0,
            right: tile.x + tile.base.width() as i32,
            bottom: tile.base.height() as i32,
        };
        pm.draw_pixmap(
            tile.x,
            0,
            tile.base.as_ref(),
            &PixmapPaint {
                blend_mode: BlendMode::Source,
                ..Default::default()
            },
            Transform::identity(),
            None,
        );
        if frame.height < 0.01 {
            return Some(dirty);
        }
        let palette = self.material.paint(pm, frame, self.dpi, at);
        let phase = if self.reduced {
            0.
        } else {
            at.saturating_duration_since(self.start?).as_secs_f32()
        };
        let hot = self.pointer_x.filter(|_| self.hovered).and_then(|x| self.part(x));
        self.content
            .paint(pm, frame, self.dpi, palette, self.mask, phase, self.controls, hot);
        if let Some(part) = self.focused {
            if let Some((_, bounds)) = self.regions().find(|(id, _)| *id == part) {
                content::focus_ring(pm, frame, self.dpi, bounds, palette);
            }
        }
        Some(dirty)
    }
}

fn fraction(value: f32, low: f32, high: f32) -> f32 {
    let p = ((value - low) / (high - low)).clamp(0., 1.);
    p * p * (3. - 2. * p)
}

fn clean_title(value: &str) -> String {
    value.chars().filter(|c| !c.is_control()).take(120).collect()
}

pub(super) fn fit_text(title: &str, font: Font, max_px: f32) -> String {
    if max_px < font.px as f32 || title.is_empty() {
        return String::new();
    }
    if gfx::smooth_text_width(title, font) <= max_px as f64 {
        return title.to_string();
    }
    let mut ends: Vec<_> = title.char_indices().map(|(i, _)| i).collect();
    ends.push(title.len());
    let n = ends.partition_point(|&end| {
        gfx::smooth_text_width(&format!("{}…", &title[..end]), font) <= max_px as f64
    });
    if n == 0 {
        String::new()
    } else {
        format!("{}…", &title[..ends[n - 1]])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_and_long_menus_keep_center_until_an_icon_cannot_fit() {
        let mut area = Space {
            screen: 1560.,
            left: 378.,
            right: 1078.,
        };
        assert_eq!(
            area.place(300., 104.),
            Some(Span {
                center: 780.,
                width: 300.
            })
        );
        area.left = 690.;
        assert_eq!(
            area.place(300., 104.),
            Some(Span {
                center: 780.,
                width: 168.
            })
        );
        area.left = 747.;
        assert_eq!(
            area.place(300., 104.),
            Some(Span {
                center: 780.,
                width: ICON
            })
        );
        area.left = 784.;
        assert_eq!(
            area.place(300., 104.),
            Some(Span {
                center: 804.,
                width: ICON
            })
        );
        area.right = 807.;
        assert_eq!(area.place(300., 104.), None);
    }

    #[test]
    fn placements_never_cover_left_or_right_buttons() {
        for left in (0..1024).step_by(13) {
            for right in (0..=1024).step_by(19) {
                let gap = Space {
                    screen: 1024.,
                    left: left as f32,
                    right: right as f32,
                };
                for width in [46., 86., 184., 400.] {
                    if let Some(b) = gap.place(width, 46.) {
                        assert!(b.left() >= gap.left + CLEARANCE && b.right() <= gap.right - CLEARANCE);
                        assert!(b.width >= ICON && b.width <= width);
                    }
                }
            }
        }
    }

    #[test]
    fn idle_and_reduced_motion_do_not_require_a_frame_timer() {
        let prefs = crate::island::settings::Settings::default();
        let base = Pixmap::new(960, 30).unwrap();
        let mut strip = Strip::default();
        let space = Space {
            screen: 960.,
            left: 226.,
            right: 770.,
        };
        strip.update(Some(crate::island::state::summarize(&prefs, &[], false)));
        strip.prepare(&base, space, 1., false, false);
        assert!(!strip.transitioning());
        assert_eq!(strip.pulse_period(), 0);
        assert_eq!(strip.target().unwrap().width, HANDLE);
        strip.hovered = true;
        strip.prepare(&base, space, 1., false, false);
        assert_eq!(strip.target().unwrap().width, IDLE);
        assert!(strip.hit(480));
        strip.prepare(&base, space, 1., false, true);
        assert!(!strip.transitioning());
        assert_eq!(strip.pulse_period(), 0);
        strip.update(None);
        assert!(!strip.hit(480));
        assert!(strip.zone().is_none());
    }

    #[test]
    fn strip_wakes_for_each_pending_channel_then_stops() {
        use std::time::Duration;
        let prefs = crate::island::settings::Settings::default();
        let mut data = crate::island::state::summarize(&prefs, &[], false);
        data.contrast = false;
        data.reduce_motion = false;
        data.rest = 0;
        let base = Pixmap::new(960, 30).unwrap();
        let mut output = base.clone();
        let start = Instant::now();
        let space = Space { screen: 960., left: 226., right: 770. };
        let mut strip = Strip::default();
        strip.update(Some(data));
        strip.prepare_at(&base, space, 1., false, false, start);
        strip.paint_at(&mut output.as_mut(), start).unwrap();
        assert_eq!(strip.animation_deadline(), None);
        strip.hovered = true;
        strip.prepare_at(&base, space, 1., false, false, start);
        strip.paint_at(&mut output.as_mut(), start).unwrap();
        let first = strip.animation_deadline().unwrap();
        assert_eq!(first, start + Duration::from_millis(crate::island::motion::STYLE_MS as u64));
        strip.paint_at(&mut output.as_mut(), first).unwrap();
        let end = strip.animation_deadline().unwrap();
        assert!(end > first);
        strip.paint_at(&mut output.as_mut(), end).unwrap();
        assert!(!strip.transitioning());
        assert_eq!(strip.animation_deadline(), None);
        assert_eq!(strip.visual_span().unwrap().width, IDLE);
    }

    #[test]
    fn transition_requires_a_final_paint_and_reverses_from_visible_span() {
        let prefs = crate::island::settings::Settings::default();
        let base = Pixmap::new(960, 30).unwrap();
        let mut output = base.clone();
        let space = Space {
            screen: 960.,
            left: 226.,
            right: 770.,
        };
        let mut strip = Strip::default();
        strip.update(Some(crate::island::state::summarize(&prefs, &[], false)));
        strip.prepare(&base, space, 1., false, false);
        strip.paint(&mut output.as_mut()).unwrap();
        strip.hovered = true;
        strip.prepare(&base, space, 1., false, false);
        let start = strip.transition.as_ref().unwrap().start;
        strip
            .paint_at(&mut output.as_mut(), start + std::time::Duration::from_millis(35))
            .unwrap();
        let visible = strip.displayed.unwrap();
        assert!(strip.transitioning() && visible.0.width > HANDLE && visible.0.width < IDLE);
        assert_eq!(strip.pulse_period(), 0);
        strip.hovered = false;
        strip.prepare(&base, space, 1., false, false);
        let tx = strip.transition.as_ref().unwrap();
        assert_eq!((tx.from, tx.start_height), visible);
        let end = tx.start + std::time::Duration::from_millis(400);
        strip.paint_at(&mut output.as_mut(), end).unwrap();
        assert!(!strip.transitioning());
        assert_eq!(strip.displayed.unwrap().0.width, HANDLE);
        assert_eq!(strip.pulse_period(), 0);
    }
}
