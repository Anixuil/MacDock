//! 标题、图标、计数和播放状态分别过渡。歌词和未读数刷新不会重新播放封面或容器动画。
mod weather;
use super::{
    fit_text, fraction, gfx,
    layout::{Metrics, LABEL_X, STATUS_PAD},
    surface::{color, Ink, Rgb},
    Arc, Controls, Font, Frame, Hero, Instant, Mask, Page, Part, Pixmap, PixmapMut, Span, Spring, Summary,
    BAR, HEIGHT, RECT,
};
use crate::island::{
    motion::STYLE_MS,
    shared::{Cover, Title},
};
use tiny_skia::{
    FillRule, FilterQuality, LineCap, LineJoin, Paint, PathBuilder, Pattern, SpreadMode, Stroke, Transform,
};

const COVER: f32 = 16.;
const COVER_RADIUS: f32 = 4.;
const MID: f32 = BAR * 0.5;

/// 快速连续切换从上一帧的混合比例接续。只保留最多三份短时过渡素材，不积压动画。
struct Fade<T> {
    target: Option<T>,
    old: Vec<(T, f32)>,
    start: Option<Instant>,
    weight: f32,
}

impl<T> Default for Fade<T> {
    fn default() -> Self {
        Self {
            target: None,
            old: Vec::new(),
            start: None,
            weight: 1.,
        }
    }
}

impl<T: PartialEq> Fade<T> {
    fn change(&mut self, next: Option<T>, at: Instant, instant: bool) {
        if instant {
            self.target = next;
            self.finish();
            return;
        }
        if self.target == next {
            return;
        }
        for (_, amount) in &mut self.old {
            *amount *= 1. - self.weight;
        }
        self.old.retain(|(_, amount)| *amount > 0.008);
        if let Some(last) = self.target.take().filter(|_| self.weight > 0.008) {
            self.old.push((last, self.weight));
        }
        if self.old.len() > 3 {
            self.old.sort_by(|a, b| b.1.total_cmp(&a.1));
            self.old.truncate(3);
        }
        self.target = next;
        self.weight = 0.;
        self.start = Some(at);
    }

    fn finish(&mut self) {
        self.old.clear();
        self.weight = 1.;
        self.start = None;
    }

    fn advance(&mut self, at: Instant) {
        if let Some(start) = self.start {
            self.weight = fraction(
                at.saturating_duration_since(start).as_secs_f32() * 1000.,
                0.,
                STYLE_MS,
            );
            if self.weight >= 1. {
                self.finish();
            }
        }
    }

    fn samples(&self) -> impl Iterator<Item = (&T, f32)> {
        self.old
            .iter()
            .map(|(item, weight)| (item, *weight * (1. - self.weight)))
            .chain(self.target.iter().map(|item| (item, self.weight)))
            .filter(|(_, weight)| *weight > 0.001)
    }
}

/// 圆角裁切与跨窗图层一致，封面只留一份 Arc 引用。
enum Mark {
    Music,
    Message,
    Dot,
    Art(Arc<Pixmap>),
}

impl PartialEq for Mark {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Music, Self::Music) | (Self::Message, Self::Message) | (Self::Dot, Self::Dot) => true,
            (Self::Art(a), Self::Art(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

struct Label {
    font: Font,
    text: String,
    pixels: Pixmap,
}

impl PartialEq for Label {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text && self.font == other.font
    }
}

impl Label {
    fn new(text: String, font: Font) -> Option<Self> {
        let pixels = gfx::panel_text(
            &text,
            Font {
                px: font.px * 2,
                ..font
            },
            (255, 255, 255),
        )?;
        Some(Self { font, text, pixels })
    }

    /// 使用字形覆盖率重着色，深浅色切换时无需逐帧重新排版。缩窄时只在末端渐隐。
    fn paint(&self, pm: &mut PixmapMut<'_>, left: f32, cy: f32, right: f32, rgb: Rgb, alpha: f32) {
        if alpha < 0.002 || right <= left {
            return;
        }
        let left = left.round() as i32;
        let top = (cy - self.pixels.height() as f32 * 0.5).round() as i32;
        let stride = pm.width() as i32;
        let x0 = left.max(0);
        let x1 = (left + self.pixels.width() as i32)
            .min(right.floor() as i32)
            .min(stride);
        if x1 <= x0 {
            return;
        }
        let y0 = top.max(0);
        let y1 = (top + self.pixels.height() as i32).min(pm.height() as i32);
        let fade = ((left + self.pixels.width() as i32) as f32 - right)
            .max(0.)
            .min(self.font.px as f32 * 0.65);
        let opacity = (alpha.clamp(0., 1.) * 255.).round() as u32;
        let src = self.pixels.data();
        let dst = pm.data_mut();
        for y in y0..y1 {
            let at = (((y - top) * self.pixels.width() as i32 + x0 - left) * 4) as usize;
            let start = ((y * stride + x0) * 4) as usize;
            let count = ((x1 - x0) * 4) as usize;
            for (col, (a, p)) in src[at..at + count]
                .chunks_exact(4)
                .zip(dst[start..start + count].chunks_exact_mut(4))
                .enumerate()
            {
                if a[3] == 0 {
                    continue;
                }
                let mut weight = (a[3] as u32 * opacity + 127) / 255;
                if fade > 0. {
                    weight =
                        (weight as f32 * fraction(right - (x0 as f32 + col as f32), 0., fade)).round() as u32;
                }
                let remain = 255 - weight;
                for k in 0..3 {
                    p[k] = ((rgb[2 - k] as u32 * weight + p[k] as u32 * remain + 127) / 255) as u8;
                }
                p[3] = (weight + (p[3] as u32 * remain + 127) / 255) as u8;
            }
        }
    }
}

enum Badge {
    Point,
    Number(Label),
}

impl PartialEq for Badge {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Point, Self::Point) => true,
            (Self::Number(a), Self::Number(b)) => a == b,
            _ => false,
        }
    }
}

impl Badge {
    fn new(data: &Summary, dpi: f32) -> Option<Self> {
        let Some(preview) = data.compact.preview.as_ref() else {
            return (data.attention || data.unread > 0).then_some(Self::Point);
        };
        let Some(count) = preview.count_label() else {
            return preview.unknown.then_some(Self::Point);
        };
        Label::new(
            count,
            Font {
                face: gfx::ui_face(),
                px: (10.5 * dpi).round().max(1.) as i32,
                weight: 700,
            },
        )
        .map(Self::Number)
    }

    fn width(&self, dpi: f32) -> f32 {
        match self {
            Self::Point => 16.,
            Self::Number(n) => (n.pixels.width() as f32 / dpi + 8.).max(16.) + 7.,
        }
    }
}

#[derive(Default)]
pub(super) struct Content {
    metrics: Metrics,
    weather: weather::Weather,
    mark: Fade<Mark>,
    caption: Fade<Label>,
    badge: Fade<Badge>,
    wave: Spring,
    entry: Spring,
    entry_label: Option<Label>,
    playing: f32,
    open: f32,
    last: Option<Instant>,
    ink: Ink,
    track: Option<(String, f32)>,
    page: Option<Page>,
}

impl Content {
    /// 未读和活动优先占用顶栏。空闲入口与消息计数都按实际字形宽度排版。
    pub fn measure(&mut self, data: &Summary, dpi: f32, dark_text: bool, engaged: bool, at: Instant, instant: bool) {
        let idle = data.primary.is_none();
        let preview = data.compact.preview.is_some();
        let music = data.primary.as_ref().is_some_and(|a| a.page == Page::Music);
        let notice = preview && data.primary.as_ref().is_some_and(|a| a.page == Page::Notifications);
        let badge = Badge::new(data, dpi);
        let weather = if idle && badge.is_none() {
            self.weather.measure(data, dpi, dark_text)
        } else {
            None
        };
        let count = badge.as_ref().map_or(0., |b| b.width(dpi));
        self.badge.change(
            badge,
            at,
            instant || self.last.is_none() || preview || self.metrics.preview,
        );
        self.metrics = Metrics {
            count,
            idle,
            preview,
            notice,
            status: data.notice_status().is_some(),
            icon_only: data.compact.preview.as_ref().is_some_and(|p| p.icon_only),
            engaged,
            music,
            wave: music && data.cover.is_some(),
            offline: data.compact.offline,
            low_battery: data.compact.low_battery,
            weather,
        };
    }

    pub fn preferred_width(&self, data: &Summary, title: &str, font: Font, dpi: f32) -> f32 {
        let text = if title.is_empty() {
            0.
        } else {
            gfx::smooth_text_width(title, font) as f32 / dpi
        };
        self.metrics.preferred_width(data, text)
    }

    pub fn notice_width(&self) -> Option<f32> {
        self.metrics.notice_width()
    }

    pub fn weather_width(&self) -> Option<f32> {
        self.metrics.weather_width()
    }

    pub fn controls(&self, width: f32, height: f32) -> Controls {
        // 字形不可用或标题被裁掉时，不向鼠标、键盘和读屏发布隐藏操作。
        if self.metrics.status && self.caption.target.is_none() {
            return Controls::default();
        }
        self.metrics.controls(width, height)
    }

    pub fn prepare(
        &mut self,
        data: &Summary,
        title: &str,
        width: f32,
        font: Font,
        dpi: f32,
        at: Instant,
        instant: bool,
    ) {
        // 撤权后只保留几何过渡，第一帧就画新的可见内容，避免旧字退场或空白。
        let instant = instant || self.last.is_none();
        let page = data.primary.as_ref().map(|item| item.page);
        let music = page == Some(Page::Music);
        let controls = self.metrics.controls(width, HEIGHT);
        let row = self.metrics.place(
            Span {
                center: width * 0.5,
                width,
            },
            controls,
        );
        let start = controls.status_offset.map_or(LABEL_X, |offset| offset + STATUS_PAD);
        let mut capped = fit_text(title, font, (row.title_end - start) * dpi);
        if self.metrics.status && capped.trim() == "…" {
            capped.clear();
        }
        self.track = data
            .track_title
            .as_ref()
            .filter(|track| {
                music
                    && data.track_key != 0
                    && !track.trim().is_empty()
                    && !track.chars().any(char::is_control)
                    && title
                        .strip_prefix(track.as_str())
                        .is_some_and(|s| s.is_empty() || s.trim_start().starts_with('·'))
                    && capped.starts_with(track.as_str())
            })
            .map(|s| (s.clone(), gfx::smooth_text_width(s, font) as f32));

        // 如用户关闭了封面或音乐来源，缓存中的图像必须在这次提交里一起失效。
        let clear_art = data.cover.is_none() || data.track_key == 0;
        let mark = if let Some(preview) = &data.compact.preview {
            Some(preview.icon.clone().map_or(Mark::Message, Mark::Art))
        } else {
            match page {
                None => None,
                Some(Page::Music) => Some(data.cover.clone().map_or(Mark::Music, Mark::Art)),
                _ => Some(Mark::Dot),
            }
        };
        let had_art = matches!(self.mark.target, Some(Mark::Art(_)))
            || self.mark.old.iter().any(|(v, _)| matches!(v, Mark::Art(_)));
        let private = |p| matches!(p, Some(Page::Notifications | Page::Mail));
        let replace_now = instant || private(self.page) || private(page);
        self.mark.change(mark, at, replace_now || clear_art && had_art);

        // 旧的个人信息不可在页面切换或授权撤销后继续作为幽灵文字出现。
        // 只有具有有效身份的音乐和不含私人内容的计时信息允许退场。
        if self.page.is_some_and(|p| {
            !matches!(p, Page::Music | Page::Focus) || p == Page::Music && data.track_key == 0
        }) && (page != self.page || self.caption.target.as_ref().is_some_and(|old| old.text != capped))
        {
            self.caption = Fade::default();
        }
        // 同一倒计时每秒直接换字，避免整行从透明重新淡入。
        let countdown_tick = page == Some(Page::Countdown) && self.page == page;
        self.page = page;
        if replace_now {
            self.caption.finish();
        }
        if self
            .caption
            .target
            .as_ref()
            .is_none_or(|old| old.text != capped || old.font != font)
        {
            self.caption.change(Label::new(capped, font), at, replace_now || countdown_tick);
        }
        let expanded = music && data.music_open;
        let ms = if instant { 0. } else { STYLE_MS };
        self.wave
            .retarget(if data.playing && music { 1. } else { 0. }, ms, false, at);
        self.entry.retarget(if expanded { 1. } else { 0. }, ms, false, at);
        if music {
            let label = if data.playing {
                Page::Music.label()
            } else {
                crate::i18n::t("Paused")
            };
            if self
                .entry_label
                .as_ref()
                .is_none_or(|old| old.text != label || old.font != font)
            {
                self.entry_label = Label::new(label.into(), font);
            }
        } else {
            self.entry_label = None;
        }
        if instant {
            self.mark.finish();
            self.caption.finish();
            self.badge.finish();
        }
        self.last = Some(at);
    }

    pub fn running(&self) -> bool {
        self.mark.start.is_some()
            || self.caption.start.is_some()
            || self.badge.start.is_some()
            || self
                .last
                .is_some_and(|at| self.wave.running(at) || self.entry.running(at))
    }

    /// 标题、角标、封面和播放状态独立推进。已采样过的终点不再参与唤醒。
    pub fn deadline(&self, sampled: Instant) -> Option<Instant> {
        let fade = std::time::Duration::from_millis(STYLE_MS as u64);
        [self.mark.start, self.caption.start, self.badge.start]
            .into_iter()
            .flatten()
            .map(|start| start + fade)
            .chain(self.wave.end())
            .chain(self.entry.end())
            .filter(|&end| end > sampled)
            .min()
    }

    pub fn advance(&mut self, at: Instant) {
        self.mark.advance(at);
        self.caption.advance(at);
        self.badge.advance(at);
        self.playing = self.wave.value(at).clamp(0., 1.);
        self.open = self.entry.value(at).clamp(0., 1.);
        self.last = Some(at);
    }

    /// 当前轮廓实际能展示来源图标时，主体才可以打开活动或消息。
    pub fn source_visible(&self, frame: Frame, controls: Controls) -> bool {
        frame.height >= 20. && (frame.span.width >= 44. || self.metrics.notice)
            && self.metrics.place(frame.span, controls).mark
    }

    /// 被窄顶栏裁掉的动效无需继续请求下一帧。
    pub fn pulse_period(&self, frame: Frame, controls: Controls) -> u32 {
        let row = self.metrics.place(frame.span, controls);
        let lead_wave = row.mark && self.open < 0.53 && matches!(self.mark.target, Some(Mark::Music));
        if self.playing > 0. && (row.wave_end.is_some() || lead_wave) {
            90
        } else if row.badge_end.is_some() && matches!(self.badge.target, Some(Badge::Point)) {
            120
        } else {
            0
        }
    }

    /// 保持播放器打开时的折叠端点，收起沿当前轨迹返回。歌词与被截短的曲名不参加共享。
    pub fn anchor(&self, data: &Summary, frame: Frame, dpi: f32, controls: Controls) -> Option<Hero> {
        let row = self.metrics.place(frame.span, controls);
        if self.page != Some(Page::Music)
            || data.track_key == 0
            || frame.height < 21.
            || frame.span.width < 76.
            || !row.mark
        {
            return None;
        }
        let left = frame.span.left();
        let cover = match &self.mark.target {
            Some(Mark::Art(image)) if self.mark.weight >= 0.99 => Some(Cover {
                image: image.clone(),
                x: (left + 8.) * dpi,
                y: (MID - COVER * 0.5) * dpi,
                side: COVER * dpi,
                radius: COVER_RADIUS * dpi,
            }),
            _ => None,
        };
        let title =
            self.caption
                .target
                .as_ref()
                .zip(self.track.as_ref())
                .and_then(|(label, (title, width))| {
                    let x = ((left + LABEL_X) * dpi).round();
                    if frame.span.width < 103.
                        || self.caption.weight < 0.99
                        || x + width.ceil() > row.title_end * dpi + 0.5
                    {
                        return None;
                    }
                    Some(Title {
                        text: title.clone(),
                        x,
                        cy: MID * dpi,
                        px: label.font.px as f32,
                        width: width.ceil(),
                        ink: self.ink.text,
                    })
                });
        (cover.is_some() || title.is_some()).then_some(Hero {
            key: data.track_key,
            cover,
            title,
        })
    }

    pub fn paint(
        &mut self,
        pm: &mut PixmapMut<'_>,
        frame: Frame,
        dpi: f32,
        ink: Ink,
        mask: Mask,
        time: f32,
        controls: Controls,
        hot: Option<Part>,
    ) {
        self.ink = ink;
        let show = fraction(frame.height, 12., 21.);
        if show <= 0. {
            return;
        }
        let mut canvas = Canvas {
            pm,
            dpi,
            ink,
            time,
            playing: self.playing,
            tf: Transform::from_scale(dpi, dpi),
        };
        let width = frame.span.width;
        let left = frame.span.left();
        let row = self.metrics.place(frame.span, controls);
        let weather = self.metrics.idle && self.metrics.count == 0.;
        if (width < 44. && !self.metrics.notice && !weather)
            || (!row.mark && row.idle_center.is_none() && row.temperature.is_none())
        {
            canvas.dot(frame.span.center, MID, 3.4, ink.marker, show);
            return;
        }
        let alpha = if self.metrics.notice || weather { show } else { show * fraction(width, 38., 63.) };
        if weather {
            self.weather.paint(&mut canvas, &row, fraction(frame.height, 16., 22.));
        } else if let Some(center) = row.idle_center {
            canvas.message(center, alpha);
        }
        canvas.controls(controls, frame.span.right(), hot, self.wave.target() > 0., alpha);
        if row.offline.is_some() || row.low_battery.is_some() {
            canvas.alerts(row.offline, row.low_battery, alpha);
        }
        if let Some(cursor) = row.badge_end {
            for (badge, weight) in self.badge.samples() {
                canvas.badge(badge, cursor, alpha * weight);
            }
        }
        if !row.mark {
            return;
        }
        let entry = if self.page == Some(Page::Music) {
            self.open
        } else {
            0.
        };
        // 留出曲名飞离的距离后再显示“正在播放”。没有共享图层时也先淡出原标签。
        let compact = 1. - fraction(entry, 0., 0.53);
        let status = fraction(entry, 0.46, 1.);
        // 只放得下来源时使图标居中，保留可打开列表的单一点击区。
        let first = if self.metrics.notice && row.badge_end.is_none() && self.metrics.count > 0. {
            frame.span.center
        } else {
            left + 16.
        };
        if compact > 0. {
            for (mark, weight) in self.mark.samples() {
                if !mask.cover || self.page != Some(Page::Music) || !matches!(mark, Mark::Art(_)) {
                    canvas.mark(mark, first, alpha * weight * compact);
                }
            }
        }
        if let Some(right) = row.wave_end {
            canvas.wave(right, alpha);
        }
        let start = if let Some(offset) = controls.status_offset {
            let split = left + offset;
            canvas.status(split, row.title_end + STATUS_PAD, hot == Some(Part::Status), alpha);
            split + STATUS_PAD
        } else if self.metrics.status {
            return;
        } else {
            left + LABEL_X
        };
        let x = start * dpi;
        let end = row.title_end * dpi;
        if status > 0. {
            let a = alpha * status;
            canvas.chevron(first, a);
            if let Some(label) = &self.entry_label {
                if x + label.pixels.width() as f32 <= end + 1. {
                    label.paint(canvas.pm, x, MID * dpi, end, ink.text, a);
                }
            }
        }
        if compact > 0. && (!mask.title || self.page != Some(Page::Music)) {
            let visibility = if self.metrics.notice { 1. } else { fraction(width, 75., 103.) };
            for (label, weight) in self.caption.samples() {
                label.paint(
                    canvas.pm,
                    x,
                    MID * dpi,
                    end,
                    ink.text,
                    alpha * weight * visibility * compact,
                );
            }
        }
    }
}

/// 保持焦点环在可见轮廓内，窄屏/折叠中的热区有时比实际绘制区域更宽。
pub(super) fn focus_ring(pm: &mut PixmapMut<'_>, frame: Frame, dpi: f32, bounds: RECT, ink: Ink) {
    if frame.height < 20. {
        return;
    }
    let inset = 1.8 * dpi;
    let left = (bounds.left as f32).max(frame.span.left() * dpi) + inset;
    let right = (bounds.right as f32).min(frame.span.right() * dpi) - inset;
    let height = frame.height * dpi - 2. * inset;
    let y = MID * dpi - height * 0.5;
    let Some(ring) = gfx::rrect(left, y, right - left, height, height * 0.5) else {
        return;
    };
    let mut pen = Paint::default();
    pen.set_color(color(ink.wave, 255.));
    let stroke = Stroke {
        width: 1.4 * dpi,
        ..Default::default()
    };
    pm.stroke_path(&ring, &pen, &stroke, Transform::identity(), None);
}

struct Canvas<'a, 'b> {
    pm: &'a mut PixmapMut<'b>,
    dpi: f32,
    ink: Ink,
    time: f32,
    playing: f32,
    tf: Transform,
}

impl Canvas<'_, '_> {
    /// 分隔线与轻微悬停底色提示两个独立操作，使用现有主题的文字色以适配高对比模式。
    fn status(&mut self, left: f32, right: f32, hot: bool, a: f32) {
        if hot {
            if let Some(area) = gfx::rrect(left + 2., MID - 9., right - left - 4., 18., 8.) {
                let mut pen = Paint::default();
                pen.set_color(color(self.ink.text, 26. * a));
                self.pm.fill_path(&area, &pen, FillRule::Winding, self.tf, None);
            }
        }
        let mut divider = PathBuilder::new();
        divider.move_to(left, MID - 6.);
        divider.line_to(left, MID + 6.);
        self.lines(divider, 1., self.ink.text, 0.36 * a);
    }

    fn dot(&mut self, x: f32, y: f32, r: f32, ink: Rgb, opacity: f32) {
        if opacity <= 0.001 {
            return;
        }
        let Some(path) = PathBuilder::from_circle(x, y, r) else {
            return;
        };
        let mut pen = Paint {
            anti_alias: true,
            ..Default::default()
        };
        pen.set_color(color(ink, 255. * opacity));
        self.pm.fill_path(&path, &pen, FillRule::Winding, self.tf, None);
    }

    fn lines(&mut self, path: PathBuilder, width: f32, ink: Rgb, opacity: f32) {
        let Some(path) = path.finish() else { return };
        let mut pen = Paint::default();
        pen.set_color(color(ink, 255. * opacity));
        let line = Stroke {
            width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        self.pm.stroke_path(&path, &pen, &line, self.tf, None);
    }

    /// 图标处于各自命中区的中心，保留整个顶栏高度用于点击。
    fn controls(&mut self, controls: Controls, right: f32, hot: Option<Part>, playing: bool, a: f32) {
        let Some(end) = controls.end else { return };
        let x = right - Controls::END * 0.5;
        let ink = self.ink.text;
        if hot == Some(end) {
            self.dot(x, MID, 10., ink, a * 0.12);
        }
        if end == Part::Dismiss {
            let mut path = PathBuilder::new();
            for y in [-4., 4.] {
                path.move_to(x - 4., MID + y);
                path.line_to(x + 4., MID - y);
            }
            self.lines(path, 1.4, ink, a * 0.9);
        } else {
            for dx in [-5., 0., 5.] {
                self.dot(x + dx, MID, 1.35, ink, a * 0.9);
            }
        }
        if !controls.playback {
            return;
        }
        let x = right - Controls::END - Controls::PLAY * 0.5;
        if hot == Some(Part::Playback) {
            self.dot(x, MID, 10., ink, a * 0.12);
        }
        let mut pen = Paint::default();
        pen.set_color(color(ink, 255. * a));
        if playing {
            for dx in [-3.8, 1.] {
                if let Some(bar) = gfx::rrect(x + dx, MID - 4.7, 2.8, 9.4, 0.8) {
                    self.pm.fill_path(&bar, &pen, FillRule::Winding, self.tf, None);
                }
            }
        } else {
            let mut path = PathBuilder::new();
            path.move_to(x - 3.6, MID - 5.);
            path.line_to(x + 5.2, MID);
            path.line_to(x - 3.6, MID + 5.);
            path.close();
            if let Some(path) = path.finish() {
                self.pm.fill_path(&path, &pen, FillRule::Winding, self.tf, None);
            }
        }
    }

    fn alerts(&mut self, offline: Option<f32>, low_battery: Option<f32>, a: f32) {
        let ink = self.ink.warning;
        if let Some(x) = offline {
            let mut path = PathBuilder::new();
            path.move_to(x - 7., MID - 7.);
            path.line_to(x + 7., MID + 7.);
            path.move_to(x - 1., MID - 5.);
            path.quad_to(x + 3., MID - 5.6, x + 7.7, MID - 2.8);
            path.move_to(x - 7.7, MID - 2.8);
            path.line_to(x - 6.7, MID - 3.5);
            path.move_to(x - 5.2, MID + 0.2);
            path.line_to(x - 3.8, MID - 0.65);
            path.move_to(x + 3., MID - 1.);
            path.line_to(x + 5.2, MID + 0.2);
            path.move_to(x - 2.5, MID + 3.);
            path.quad_to(x - 1., MID + 1.6, x + 0.6, MID + 1.9);
            self.lines(path, 1.45, ink, a);
            self.dot(x, MID + 5.9, 1.1, ink, a);
        }
        if let Some(center) = low_battery {
            let x = center - 1.;
            let mut path = PathBuilder::new();
            if let Some(body) = gfx::rrect(x - 8., MID - 4.6, 16., 9.2, 2.1) {
                path.push_path(&body);
            }
            path.move_to(x + 10., MID - 1.5);
            path.line_to(x + 10., MID + 1.5);
            self.lines(path, 1.3, ink, a);
            let mut bar = PathBuilder::new();
            bar.move_to(x - 4.6, MID - 1.6);
            bar.line_to(x - 4.6, MID + 1.6);
            self.lines(bar, 2.6, ink, a);
        }
    }

    /// 应用图标暂不可用时，用简短的消息符号代替，不补画未授权的文字。
    fn message(&mut self, x: f32, a: f32) {
        let mut path = PathBuilder::new();
        path.move_to(x - 5., MID + 3.);
        path.quad_to(x - 8., MID, x - 6.5, MID - 3.5);
        path.cubic_to(x - 3., MID - 9., x + 7.6, MID - 7., x + 7.6, MID);
        path.quad_to(x + 7., MID + 6., x - 1., MID + 5.3);
        path.line_to(x - 5.6, MID + 7.);
        path.close();
        if let Some(shape) = path.finish() {
            let mut pen = Paint::default();
            pen.set_color(color(self.ink.wave, 255. * a));
            self.pm.fill_path(&shape, &pen, FillRule::Winding, self.tf, None);
        }
        let mut line = PathBuilder::new();
        for (dy, end) in [(-2., 3.5), (0.9, 1.1)] {
            line.move_to(x - 3.1, MID + dy);
            line.line_to(x + end, MID + dy);
        }
        self.lines(line, 1.35, self.ink.surface, a);
    }

    fn mark(&mut self, mark: &Mark, x: f32, opacity: f32) {
        let ink = self.ink;
        match mark {
            Mark::Music => self.wave(x + 8., opacity),
            Mark::Message => self.message(x, opacity),
            Mark::Dot => {
                self.dot(x, MID, 6.3, ink.marker, opacity);
                let alert = ink.alert * opacity;
                if alert > 0.001 {
                    self.dot(x, MID, 4.9, ink.surface, alert);
                    self.dot(x, MID + 2.8, 0.85, ink.marker, alert);
                    let mut pen = Paint {
                        anti_alias: true,
                        ..Default::default()
                    };
                    pen.set_color(color(ink.marker, 255. * alert));
                    if let Some(shape) = gfx::rrect(x - 0.8, MID - 3.7, 1.6, 4.5, 0.8) {
                        self.pm.fill_path(&shape, &pen, FillRule::Winding, self.tf, None);
                    }
                }
            }
            Mark::Art(art) => {
                let side = COVER * self.dpi;
                let (w, h) = (art.width() as f32, art.height() as f32);
                let k = side / w.min(h);
                let (cx, cy) = (x * self.dpi, MID * self.dpi);
                let Some(shape) = gfx::rrect(
                    cx - side / 2.,
                    cy - side / 2.,
                    side,
                    side,
                    COVER_RADIUS * self.dpi,
                ) else {
                    return;
                };
                let tf = Transform::from_row(k, 0., 0., k, cx - k * w / 2., cy - k * h / 2.);
                let pen = Paint {
                    shader: Pattern::new(
                        art.as_ref().as_ref(),
                        SpreadMode::Pad,
                        FilterQuality::Bicubic,
                        opacity,
                        tf,
                    ),
                    anti_alias: true,
                    ..Default::default()
                };
                self.pm
                    .fill_path(&shape, &pen, FillRule::Winding, Transform::identity(), None);
            }
        }
    }

    fn chevron(&mut self, x: f32, a: f32) {
        let mut path = PathBuilder::new();
        path.move_to(x - 4., MID + 1.6);
        path.line_to(x, MID - 2.);
        path.line_to(x + 4., MID + 1.6);
        let mut pen = Paint {
            anti_alias: true,
            ..Default::default()
        };
        pen.set_color(color(self.ink.marker, 255. * a));
        if let Some(path) = path.finish() {
            self.pm.stroke_path(
                &path,
                &pen,
                &Stroke {
                    width: 1.8,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Default::default()
                },
                self.tf,
                None,
            );
        }
    }

    fn wave(&mut self, cursor: f32, a: f32) {
        if a <= 0.001 {
            return;
        }
        let mut pen = Paint {
            anti_alias: true,
            ..Default::default()
        };
        pen.set_color(color(self.ink.wave, 255. * a));
        for i in 0..5 {
            let height = 3. + 10. * self.playing * (self.time * 5. + i as f32 * 1.18).sin().abs();
            if let Some(shape) = gfx::rrect(
                cursor - 2. - i as f32 * 3.6,
                MID - height * 0.5,
                1.9,
                height,
                0.95,
            ) {
                self.pm.fill_path(&shape, &pen, FillRule::Winding, self.tf, None);
            }
        }
    }

    fn badge(&mut self, badge: &Badge, cursor: f32, a: f32) {
        if a <= 0.001 {
            return;
        }
        match badge {
            Badge::Point => {
                let glow = 0.5 + 0.5 * (self.time * std::f32::consts::TAU / 3.4).cos();
                let x = cursor - 6.;
                let mint = self.ink.wave;
                self.dot(x, MID, 6.1, mint, a * 0.055 * glow);
                self.dot(x, MID, 4.2, mint, a * 0.13 * glow);
                self.dot(x, MID, 2.2 + 0.5 * glow, mint, a * (0.70 + 0.3 * glow));
            }
            Badge::Number(n) => {
                let width = badge.width(self.dpi) - 7.;
                let mut pen = Paint {
                    anti_alias: true,
                    ..Default::default()
                };
                pen.set_color(color(self.ink.badge, 255. * a));
                if let Some(shape) = gfx::rrect(cursor - width, MID - 8., width, 16., 8.) {
                    self.pm.fill_path(&shape, &pen, FillRule::Winding, self.tf, None);
                }
                let left = (cursor - width / 2.) * self.dpi - n.pixels.width() as f32 / 2.;
                n.paint(
                    self.pm,
                    left,
                    MID * self.dpi,
                    cursor * self.dpi,
                    self.ink.numeral,
                    a,
                );
            }
        }
    }
}
