//! 灵动岛面板的原生合成。窗口保持普通命中和滚动语义，只有玻璃轮廓随开合伸缩。
//! 文本以真实 DPI 排版，动画时只平移、裁切和调节透明度。
mod composite;
mod material;
#[cfg(test)]
mod tests;

use super::{island_room, motion as global_motion, work_bottom_px, Content, Flyout, Ui, GLASS_R, MARGIN};
use crate::{
    gfx::{self, Surface},
    island::{
        accessibility,
        metrics::{self, Lane},
        motion::{self, Spring, CLOSE_MS, LAYOUT_MS, OPEN_MS, STYLE_MS},
        shared::{Hero, Mask},
        theme::{self, Material, PanelStyle},
    },
    menubar::Extra,
};
use std::time::Instant;
use tiny_skia::{Color, Pixmap};
use windows::Win32::{
    Foundation::{HWND, RECT},
    UI::WindowsAndMessaging::*,
};

#[derive(Clone, Copy, Debug, Default)]
struct Frame {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    radius: f32,
    margin: f32,
    source_radius: f32,
    previous_radius: f32,
    bottom_fade: f32,
    alpha: f32,
    body_alpha: f32,
    skin: f32,
    dx: f32,
    dy: f32,
}

impl Frame {
    fn content_edge(&self) -> f32 {
        (self.margin / 13. * 0.65).min(self.width.min(self.height) * 0.5)
    }

    #[inline]
    fn row_opacity(&self, alpha: u32, distance: f32) -> u32 {
        if self.bottom_fade > 0. && distance < self.bottom_fade {
            (alpha as f32 * smooth(distance / self.bottom_fade)).round() as u32
        } else {
            alpha
        }
    }

    fn row_visible(&self, cy: f32) -> bool {
        let bottom = self.y + self.height - self.content_edge();
        self.alpha * self.row_opacity((self.body_alpha * 255.).round() as u32, bottom - cy) as f32 >= 102.
    }

    fn contains(&self, px: f32, py: f32) -> bool {
        // 与合成器使用相同的半像素采样、内侧边线和底部淡出。
        let (px, py) = (px.floor() + 0.5, py.floor() + 0.5);
        if !self.row_visible(py) {
            return false;
        }
        let edge = self.content_edge();
        let r = (self.radius.min(self.width.min(self.height) * 0.5) - edge).max(0.);
        let dx = (px - self.x - self.width * 0.5).abs() - (self.width * 0.5 - edge - r);
        let dy = (py - self.y - self.height * 0.5).abs() - (self.height * 0.5 - edge - r);
        dx.max(0.).powi(2) + dy.max(0.).powi(2) <= r * r
    }

    fn control_bounds(&self, origin: (i32, i32)) -> Option<RECT> {
        if self.alpha * self.body_alpha < 0.4 {
            return None;
        }
        let edge = self.content_edge();
        let mut area = RECT {
            left: origin.0 + (self.x + edge).ceil() as i32,
            top: origin.1 + (self.y + edge).ceil() as i32,
            right: origin.0 + (self.x + self.width - edge).floor() as i32,
            bottom: origin.1 + (self.y + self.height - edge).floor() as i32,
        };
        while area.bottom > area.top && !self.row_visible((area.bottom - origin.1) as f32 - 0.5) {
            area.bottom -= 1;
        }
        (area.bottom > area.top && area.right > area.left).then_some(area)
    }
}

/// 胶囊中心为屏幕横坐标，宽度也以物理像素传入。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Anchor {
    pub center: f32,
    pub width: f32,
}

#[derive(Default)]
pub(super) struct Visual {
    reveal: Spring,
    width: Spring,
    height: Spring,
    corner: Spring,
    skin: Spring,
    plate_radius: f32,
    // 反向时仅移交无字的背景，复用原窗口最后一次实际提交的材质。
    resumed_plate: Option<(material::Key, Pixmap)>,
    previous: Option<Pixmap>,
    foreground: Option<Pixmap>,
    anchor: Option<Anchor>,
    frame: Frame,
    measured: f32,
    version: u64,
    started: bool,
    dirty: bool,
    measure: bool,
    explicit_scroll: bool,
    settle_layout: bool,
    mask: Mask,
    style: Option<material::Key>,
    seed: Option<std::sync::Arc<Pixmap>>,
    worker: material::Worker,
    previous_radius: f32,
    last_backdrop: Option<(i32, i32)>,
    first_submit: bool,
    failed: bool,
    sampled: Option<Instant>,
    last_animated: bool,
    live: bool,
    #[cfg(test)]
    synthetic: bool,
    light: Spring,
    pointer: Option<(f32, f32)>,
}

#[cfg(test)]
fn synthetic_background(pos: (i32, i32), w: u32, h: u32) -> Option<Pixmap> {
    let mut pm = Pixmap::new(w, h)?;
    for (i, c) in pm.data_mut().chunks_exact_mut(4).enumerate() {
        let x = (pos.0 as f32 + (i % w as usize) as f32) / 1560.;
        let y = (pos.1 as f32 + (i / w as usize) as f32) / 720.;
        let mut source = [80. + x * 111., 66. + y * 41., 172. + x * 38.];
        let mut arc = |cx: f32, cy: f32, rx: f32, ry: f32, body: [f32; 3], rim: [f32; 3]| {
            let r = (((x - cx) / rx).powi(2) + ((y - cy) / ry).powi(2)).sqrt();
            let border = r.powi(9).clamp(0., 1.);
            let mix = (0.5 + (1. - r) * 110.).clamp(0., 1.);
            for i in 0..3 {
                source[i] = source[i] * (1. - mix) + (body[i] + (rim[i] - body[i]) * border) * mix;
            }
        };
        arc(1., 1.6, 0.67, 1., [48., 22., 103.], [233., 136., 210.]);
        arc(0.02, -0.13, 0.48, 0.96, [19., 38., 89.], [103., 194., 255.]);
        arc(0.09, 1.55, 0.88, 0.82, [12., 28., 80.], [80., 156., 253.]);
        let glow = (1. - (((x - 0.97) * 1.4).powi(2) + y.powi(2)) * 1.32)
            .max(0.)
            .powi(4);
        c.copy_from_slice(&[
            (source[2] + 54. * glow) as u8,
            (source[1] + 93. * glow) as u8,
            (source[0] - 72. * glow) as u8,
            255,
        ]);
    }
    Some(pm)
}

fn paint_rows(
    content: &mut dyn Content,
    pm: &mut Pixmap,
    spots: &mut Vec<super::Spot>,
    s: f32,
    offset: (f32, f32),
    mouse: Option<(f32, f32)>,
    press: Option<u32>,
    width: f32,
) -> f32 {
    spots.clear();
    let mut ui = Ui {
        pm: pm.as_mut(),
        s,
        ox: offset.0,
        oy: offset.1,
        mouse,
        pressed: press,
        spots,
        w: width,
        fs: s,
        still: true,
    };
    content.draw(&mut ui)
}

/// 长列表只需要渐隐上下各一小条，避免在高 DPI 下为每个滚动帧分配完整蒙版。
fn scroll_edges(pm: &mut Pixmap, s: f32, scroll: f32, overflow: f32) {
    let stride = pm.width() as usize * 4;
    let h = pm.height() as usize;
    let cut = (((MARGIN + 1.) * s).round() as usize).min(h / 2);
    for below in [false, true] {
        let more = if below {
            scroll < overflow - 0.5
        } else {
            scroll > 0.5
        };
        let fade = if more { (18. * s).round() as usize } else { 0 };
        for i in 0..(cut + fade).min(h / 2) {
            let row = if below { h - 1 - i } else { i };
            let bytes = &mut pm.data_mut()[row * stride..(row + 1) * stride];
            if i < cut {
                bytes.fill(0);
                continue;
            }
            let gain = (256 * (i - cut) / fade.max(1)) as u16;
            for c in bytes {
                *c = ((*c as u16 * gain) >> 8) as u8
            }
        }
    }
}

fn smooth(x: f32) -> f32 {
    let x = x.clamp(0., 1.);
    x * x * (3. - 2. * x)
}

fn lane(kind: Extra) -> Lane {
    if kind == Extra::IslandWindow {
        Lane::Detached
    } else {
        Lane::Panel
    }
}

fn exit_lane(kind: Extra) -> Lane {
    if kind == Extra::IslandWindow {
        Lane::DetachedExit
    } else {
        Lane::Exit
    }
}

#[test]
fn panel_deadline_skips_only_already_painted_endpoints() {
    let mut fx = Visual::default();
    let start = Instant::now();
    fx.reveal.retarget(1., OPEN_MS, true, start);
    fx.skin.retarget(1., STYLE_MS, false, start);
    fx.sampled = Some(start);
    let first = fx.skin.end().unwrap();
    let end = fx.reveal.end().unwrap();
    assert_eq!(fx.deadline(), Some(first));
    fx.sampled = Some(first);
    assert_eq!(fx.deadline(), Some(end));
    fx.sampled = Some(end);
    assert_eq!(fx.deadline(), None);
}

impl Visual {
    pub(super) fn deadline(&self) -> Option<Instant> {
        [
            self.reveal,
            self.width,
            self.height,
            self.corner,
            self.skin,
            self.light,
        ]
        .into_iter()
        .filter_map(|item| item.end())
        .filter(|&end| self.sampled.is_none_or(|at| end > at))
        .min()
    }
    pub(super) fn changed(&mut self, scroll: bool, redraw: bool) {
        self.explicit_scroll |= scroll;
        self.measure |= redraw;
        self.dirty |= redraw;
    }
    pub(super) fn invalidate_content(&mut self) {
        self.dirty = true;
    }
    pub(super) fn zone(&self, origin: (i32, i32)) -> Option<RECT> {
        let f = self.frame;
        if self.failed || f.alpha <= 0.01 || f.width <= 0. || f.height <= 0. {
            return None;
        }
        Some(RECT {
            left: origin.0 + f.x.ceil() as i32,
            top: origin.1 + f.y.ceil() as i32,
            right: origin.0 + (f.x + f.width).floor() as i32,
            bottom: origin.1 + (f.y + f.height).floor() as i32,
        })
    }
    pub(super) fn accepts(&self, x: f32, y: f32) -> bool {
        !self.failed && self.frame.contains(x, y)
    }
    fn active(&self, at: Instant) -> bool {
        self.reveal.running(at)
            || self.width.running(at)
            || self.height.running(at)
            || self.corner.running(at)
            || self.skin.running(at)
            || self.light.running(at)
    }
    fn begin(&mut self, s: f32, w: f32, h: f32, at: Instant, animate: bool) {
        let fresh = !self.started;
        let snap = !animate || fresh || self.settle_layout;
        let radius = self.style.map_or(17. * s, material::Key::radius);
        self.settle_layout = false;
        if snap {
            self.corner.jump(radius);
            self.width.jump(w * s);
            self.height.jump(h * s);
        } else {
            self.corner.retarget(radius, STYLE_MS, false, at);
            self.width.retarget(w * s, LAYOUT_MS, false, at);
            self.height.retarget(h * s, LAYOUT_MS, false, at);
        }
        if !animate {
            self.reveal.jump(1.);
            self.skin.jump(1.);
            self.previous = None;
        } else if fresh {
            self.reveal.retarget(1., OPEN_MS, true, at);
        }
        self.started = true;
    }

    fn geometry(&self, origin: (i32, i32), size: (u32, u32), s: f32, at: Instant) -> Frame {
        let margin = MARGIN * s;
        let q = self.reveal.value(at).clamp(0., 1.023);
        let target_w = self.width.value(at).max(1.);
        let target_h = self.height.value(at).max(1.);
        let (sw, sh) = (size.0 as f32, size.1 as f32);
        let detached = self.anchor.is_none();
        let (start_w, start_h) = self.anchor.map_or((target_w * 0.95, target_h * 0.95), |a| {
            (a.width.clamp(28. * s, target_w.max(28. * s)), 24. * s)
        });
        // 先为首行和两侧按钮让出宽度，再揭示正文。过冲只施加于外形，不变形文字。
        let remaining = (1. - q).max(0.);
        let wider = if detached {
            q
        } else {
            q + remaining * smooth(q / 0.70) * 0.90
        };
        let taller = if detached {
            q
        } else {
            q + remaining * smooth(q / 0.85) * 0.53
        };
        let w = (start_w + (target_w - start_w) * wider).clamp(1., (sw - 2.).max(1.));
        let h = (start_h + (target_h - start_h) * taller).clamp(1., (sh - margin - 1.).max(1.));
        let cx = sw * 0.5;
        let ax = self.anchor.map_or(cx, |a| a.center - origin.0 as f32);
        let x = (cx + (ax - cx) * (1. - q) - w * 0.5).clamp(0., (sw - w).max(0.));
        let y = if detached {
            margin + (target_h - h) * 0.35
        } else {
            margin - 5. * s * (1. - q)
        };
        let end_radius = self.corner.value(at);
        let radius = (14. * s + (end_radius - 14. * s) * q).min(w * 0.5).min(h * 0.5);
        let alpha = smooth(q / 0.52);
        let body_alpha = if detached {
            smooth(q / 0.9)
        } else {
            smooth((q - 0.63) / 0.31)
        };
        // 不拉伸字形。轮廓先从胶囊下方长出，再逐渐揭开已排版的文字。
        let dx = ((sw - 2. * margin - self.width.target()) * 0.5).round();
        let dy = if detached {
            (y - margin).round()
        } else {
            (-18. * s * (1. - q)).round()
        };
        let bottom_fade = ((self.height.target() - h).max(0.) * 1.85).min(45. * s);
        Frame {
            x,
            y,
            width: w,
            height: h,
            radius,
            margin,
            source_radius: self.plate_radius,
            bottom_fade,
            previous_radius: self.previous_radius,
            alpha,
            body_alpha,
            skin: self.skin.value(at).clamp(0., 1.),
            dx,
            dy,
        }
    }
}

/// 退场只保留画面与几何。业务视图、输入控件和可点击对象都已释放。
pub(crate) struct Retiring {
    pub(crate) hwnd: HWND,
    visual: Box<Visual>,
    surface: Surface,
    plate: Option<Pixmap>,
    under: Option<std::sync::Arc<Pixmap>>,
    pos: (i32, i32),
    dpi: f32,
    kind: Extra,
}

impl Drop for Retiring {
    fn drop(&mut self) {
        metrics::idle(exit_lane(self.kind));
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

impl Retiring {
    /// 关闭中切换减动偏好时立即撤层。正常退出以反向后真实的结束时间为准。
    pub(crate) fn frame_due(&self, frames: &mut crate::frame_pacing::Frames) -> bool {
        !global_motion()
            || theme::high_contrast()
            || self
                .visual
                .reveal
                .end()
                .is_none_or(|end| frames.due_by(self.hwnd, end))
    }

    pub(crate) fn progress(&self, at: Instant) -> f32 {
        self.visual.reveal.value(at)
    }
    pub(crate) fn tick(&mut self, at: Instant) -> bool {
        if !global_motion() || theme::high_contrast() || !self.visual.reveal.running(at) {
            return false;
        }
        let frame = self
            .visual
            .geometry(self.pos, (self.surface.w, self.surface.h), self.dpi, at);
        let Some(plate) = self.plate.as_ref() else {
            return false;
        };
        let ok = composite::paint(
            &mut self.surface.pixmap(),
            plate,
            self.visual.previous.as_ref(),
            self.visual.foreground.as_ref(),
            frame,
        ) && self
            .surface
            .try_present_alpha(self.hwnd, self.pos.0, self.pos.1, 255);
        if frame.alpha > 0.001 {
            metrics::present(exit_lane(self.kind), ok, true)
        }
        ok
    }
    fn resume(&mut self, visual: &mut Visual, at: Instant) {
        visual.reveal = self.visual.reveal;
        visual.reveal.retarget(1., OPEN_MS, true, at);
        visual.width = self.visual.width;
        visual.height = self.visual.height;
        visual.corner = self.visual.corner;
        visual.plate_radius = self.visual.plate_radius;
        visual.resumed_plate = self.visual.style.zip(self.plate.take());
        visual.skin = self.visual.skin;
        visual.previous = self.visual.previous.take();
        visual.previous_radius = self.visual.previous_radius;
        visual.started = true;
    }
}

impl Flyout {
    pub(super) fn render_island(&mut self, tick: bool) {
        let Some(mut fx) = self.island_fx.take() else {
            return;
        };
        let lane = lane(self.kind);
        let at = motion::now();
        let before = crate::frame_stats::now_us();
        let minimized = unsafe { IsIconic(self.hwnd).as_bool() };
        let result = if minimized {
            false
        } else {
            motion::with_time(at, || self.paint_island_frame(&mut fx, tick, at))
        };
        if !result {
            self.anim_timer = false;
            self.frame_clock.idle();
            accessibility::remove(self.hwnd);
            metrics::idle(lane);
            fx.dirty = true;
            fx.measure = true;
            fx.failed = true;
        }
        self.island_fx = Some(fx);
        crate::frame_stats::since(
            if self.window {
                "island_detached_work"
            } else {
                "island_panel_work"
            },
            0,
            before,
        );
    }

    fn paint_island_frame(&mut self, fx: &mut Visual, tick: bool, at: Instant) -> bool {
        let Some(style) = self.content.island_style() else {
            return false;
        };
        let animate = global_motion() && self.content.motion() && !theme::high_contrast();
        let s = self.dpi;
        let (padx, pady) = self.content.padding();
        let (ox, oy) = (MARGIN + padx, MARGIN + pady);
        let w = self.content.width() - 2. * MARGIN;
        let cw = w - 2. * padx;
        let pw = (self.content.width() * s).ceil() as u32;
        if !(0.05..=10.).contains(&s) || cw <= 0. || pw < 2 || pw > 12000 {
            return false;
        }
        let revision = self.content.island_version();
        let changed = revision != fx.version;
        let active = self.content.animating();
        let measure = changed || fx.measure || !fx.started || self.content.island_reflow();
        if changed {
            self.press = None;
            self.content.island_cancel_input();
            self.mouse = None;
            self.hot = None;
        }
        let original_scroll = self.scroll;
        if measure {
            let old = (!fx.explicit_scroll && !changed && self.scroll > 0. && self.press.is_none())
                .then(|| self.content.island_anchor(self.scroll))
                .flatten();
            let Some(mut sizing) = Pixmap::new(1, 1) else {
                return false;
            };
            fx.measured = paint_rows(
                self.content.as_mut(),
                &mut sizing,
                &mut self.spots,
                s,
                (ox, oy - self.scroll),
                self.mouse,
                self.press,
                cw,
            );
            if let Some((key, prev_y)) = old {
                if let Some(y) = self.content.island_y(key) {
                    self.scroll += y - prev_y;
                }
            }
            fx.version = revision;
            fx.explicit_scroll = false;
            fx.measure = false;
        }
        let requested = self.moved.map_or(self.top_px - (7. * s) as i32, |p| p.1);
        let (top, available) = match self.notice_area {
            Some(rect) => island_room(rect, requested, s),
            None => (
                requested,
                ((work_bottom_px() - requested) as f32 / s - 2. * MARGIN).max(160.),
            ),
        };
        let max_height = available.clamp(1., 1000.);
        let panel_h = (fx.measured + 2. * pady).clamp(1., max_height);
        let ph = ((panel_h + 2. * MARGIN) * s).ceil() as u32;
        if ph < 2 || ph > 12000 || pw as u64 * ph as u64 > 32 * 1024 * 1024 {
            return false;
        }
        self.overflow = (fx.measured + 2. * pady - panel_h).max(0.);
        self.scroll = self.scroll.clamp(0., self.overflow);
        // 按键处理时还是旧顺序。按重新排版后的位置跟随焦点，禁用动效时也适用。
        if measure {
            if let Some(span) = self.content.island_reorder_focus() {
                self.scroll = super::focused_scroll(self.scroll, span, panel_h - 2. * pady, self.overflow);
            }
        }
        if let Some(mouse) = self.mouse.as_mut() {
            mouse.1 += self.scroll - original_scroll;
        }
        let (left, y) = if let Some(area) = self.notice_area {
            let x = self.moved.map_or_else(
                || area.left + ((area.right - area.left - pw as i32) / 2).max(0),
                |m| m.0,
            );
            let pos = (
                x.min(area.right - pw as i32).max(area.left),
                top.min(area.bottom - ph as i32).max(area.top),
            );
            if self.moved.is_some() {
                self.moved = Some(pos);
            }
            pos
        } else {
            let x = (self.right_px - pw as i32 / 2)
                .min(self.screen_w_px - pw as i32 - (4. * s) as i32)
                .max((8. * s) as i32);
            (x, top)
        };
        // 底图始终以最终布局为准。过渡时只变化裁切窗口，不重新截取每个中间尺寸。
        self.pos = (left, y);
        self.glass_h = panel_h;
        let dpi_change = fx.style.is_some_and(|skin| skin.dpi != s);
        let resized = fx
            .foreground
            .as_ref()
            .is_none_or(|pm| pm.width() != pw || pm.height() != ph);
        if !self.update_island_material(fx, style, (pw, ph), animate, at) {
            return false;
        }
        let paint = !tick || fx.dirty || resized || active || measure || fx.failed || fx.last_animated;
        if paint {
            let before = crate::frame_stats::now_us();
            if resized {
                fx.foreground = Pixmap::new(pw, ph);
            }
            let Some(pm) = fx.foreground.as_mut() else {
                return false;
            };
            pm.data_mut().fill(0);
            let actual = paint_rows(
                self.content.as_mut(),
                pm,
                &mut self.spots,
                s,
                (ox, oy - self.scroll),
                self.mouse,
                self.press,
                cw,
            );
            fx.measure = (actual - fx.measured).abs() > 0.1;
            if self.overflow > 0. {
                scroll_edges(pm, s, self.scroll, self.overflow);
            }
            fx.dirty = false;
            crate::frame_stats::since("island_content", 0, before);
        }
        let initial = !fx.started;
        fx.settle_layout |= dpi_change;
        fx.begin(s, w, panel_h, at, animate);
        // 智能调节只合并后台玻璃采样，不关闭用户启用的指针光，停驻后也能保持原有亮度。
        let optical = style.uses_backdrop() && !theme::high_contrast() && gfx::material()[4] != 0;
        if let Some(pt) = self.mouse {
            fx.pointer = Some(pt);
        }
        let glow = if optical && self.mouse.is_some() { 1. } else { 0. };
        fx.light
            .retarget(glow, if animate { 120. } else { 0. }, false, at);

        // 收缩时留出上一布局所需的像素，结束后才回收。扩张与停稳时按最终尺寸分配。
        let (mut canvas_w, mut canvas_h) = (pw, ph);
        if let Some(sf) = self.surface.as_ref().filter(|_| !dpi_change) {
            if fx.width.running(at) {
                canvas_w = sf.w.max(pw);
            }
            if fx.height.running(at) {
                canvas_h = sf.h.max(ph);
            }
        }
        if self
            .surface
            .as_ref()
            .is_none_or(|sf| sf.w != canvas_w || sf.h != canvas_h)
        {
            self.surface = Surface::new(canvas_w, canvas_h);
        }
        self.pos.0 -= (canvas_w as i32 - pw as i32) / 2;
        let (Some(sf), Some(plate)) = (self.surface.as_mut(), self.glass.as_ref()) else {
            return false;
        };
        let frame = fx.geometry(self.pos, (canvas_w, canvas_h), s, at);
        let previous = fx.frame;
        fx.frame = frame;
        self.view = (s, ox + frame.dx / s, oy - self.scroll + frame.dy / s);
        let before = crate::frame_stats::now_us();
        let visible = composite::paint(
            &mut sf.pixmap(),
            plate,
            fx.previous.as_ref(),
            fx.foreground.as_ref(),
            frame,
        );
        if !visible && frame.alpha > 0.01 {
            return false;
        }
        let intensity = fx.light.value(at) * frame.alpha;
        if let Some((x, y)) = fx.pointer.filter(|_| intensity > 0.01) {
            let (s, tx, ty) = self.view;
            let alpha = if self.press.is_some() { 39. } else { 24. };
            gfx::glass_light(
                &mut sf.pixmap(),
                tiny_skia::Transform::identity(),
                (frame.x + 1., frame.y + 1., frame.width - 2., frame.height - 2.),
                (frame.radius - 1.).max(1.),
                ((x + tx) * s, (y + ty) * s),
                122. * s,
                (188, 219, 255, (alpha * intensity) as u8),
                (100. * intensity) as u8,
            );
        }
        crate::frame_stats::since("island_compose", 0, before);
        fx.last_animated = self.content.animating();
        self.anim_timer = fx.active(at) || fx.last_animated || fx.measure;
        let ok = sf.try_present_alpha(self.hwnd, self.pos.0, self.pos.1, 255);
        if visible {
            metrics::present(lane(self.kind), ok, self.anim_timer);
            fx.first_submit |= ok;
        }
        if !ok {
            return false;
        }
        fx.sampled = Some(at);
        fx.failed = false;
        if paint
            || initial
            || previous.dx != frame.dx
            || previous.dy != frame.dy
            || previous.width != frame.width
            || previous.height != frame.height
            || previous.body_alpha != frame.body_alpha
        {
            if let Some(clip) = frame.control_bounds(self.pos) {
                let origin = (
                    self.pos.0 + (self.view.1 * s).round() as i32,
                    self.pos.1 + (self.view.2 * s).round() as i32,
                );
                self.content.placed(&self.spots, origin, s);
                self.content
                    .accessibility(self.hwnd, &self.spots, origin, s, clip);
            } else {
                accessibility::remove(self.hwnd);
            }
        }
        true
    }

    pub(crate) fn prepare_island(
        kind: Extra,
        mut content: Box<dyn Content>,
        center: i32,
        top: i32,
        dpi: f64,
        source: Option<(Anchor, Mask)>,
        mut retiring: Option<&mut Retiring>,
    ) -> Self {
        metrics::begin(lane(kind));
        // 仅在隐藏窗口中预留同曲图文。真实图层获准前，顶栏仍保留原画面。
        // 两端匹配时不必为移除一张封面再次栅格化整个播放器。
        let mask = source.map_or(Mask::default(), |(_, mask)| mask);
        if mask.any() {
            content.island_handoff(mask);
        }
        let mut fx = Box::new(Visual {
            anchor: source.map(|(anchor, _)| anchor),
            mask,
            dirty: true,
            measure: true,
            ..Default::default()
        });
        if let Some(old) = retiring.as_mut().filter(|old| old.kind == kind) {
            old.resume(&mut fx, motion::now());
            // 重新打开时不能把尚未消失的旧面板拍进自己的底图。
            fx.last_backdrop = old.visual.last_backdrop;
            fx.seed = old.under.take();
        }
        Self::prepare_base(kind, content, center, top, dpi, None, Some(fx))
    }

    pub(crate) fn island_progress(&self, at: Instant) -> f32 {
        self.island_fx.as_ref().map_or(1., |fx| fx.reveal.value(at))
    }
    pub(crate) fn start_island_animation(&mut self, at: Instant) {
        if let Some(fx) = self.island_fx.as_mut() {
            fx.reveal.begin_visible(at);
        }
    }
    pub(crate) fn island_sampled(&self, at: Instant) -> bool {
        self.island_fx.as_ref().is_some_and(|fx| fx.sampled == Some(at))
    }
    pub(crate) fn island_geometry(&self) -> (i32, i32, f32) {
        (self.pos.0, self.pos.1, self.dpi)
    }
    pub(crate) fn island_ready(&self) -> bool {
        self.island_fx.as_ref().is_some_and(|fx| !fx.failed && fx.started) && self.surface.is_some()
    }
    pub(crate) fn island_interactive(&self) -> bool {
        // 已打开的面板切入审批页时外框完全可见，但新卡片可能还在淡入。
        self.island_fx.as_ref().is_some_and(|fx| {
            !fx.failed
                && fx.first_submit
                && fx.frame.body_alpha * fx.frame.alpha * self.content.island_body_opacity() >= 0.95
        }) && unsafe { IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool() }
    }
    pub(crate) fn island_moving(&self) -> bool {
        self.island_fx
            .as_ref()
            .is_some_and(|fx| fx.reveal.running(motion::now()))
    }
    pub(crate) fn island_endpoint(&self) -> Option<Hero> {
        let fx = self.island_fx.as_ref()?;
        if fx.failed || !global_motion() || !self.content.motion() || theme::high_contrast() {
            return None;
        }
        let (padx, pady) = self.content.padding();
        let s = self.dpi;
        let mut hero = self.content.island_hero()?;
        let top = self.scroll - pady;
        let bottom = top + fx.height.target() / s;
        let right = fx.width.target() / s - padx;
        if hero.cover.as_ref().is_some_and(|art| {
            art.y < top || art.y + art.side > bottom || art.x < -padx || art.x + art.side > right
        }) {
            hero.cover = None;
        }
        if hero.title.as_ref().is_some_and(|title| {
            title.cy - title.px * 0.65 < top
                || title.cy + title.px * 0.65 > bottom
                || title.x < -padx
                || title.x + title.width > right + 0.5
        }) {
            hero.title = None;
        }
        if hero.title.is_none() && hero.cover.is_none() {
            return None;
        }
        Some(hero.transform(
            s,
            self.pos.0 as f32 + (MARGIN + padx) * s + fx.frame.dx,
            self.pos.1 as f32 + (MARGIN + pady - self.scroll) * s,
        ))
    }
    pub(crate) fn island_mask(&mut self, mask: Mask) {
        let Some(fx) = &mut self.island_fx else { return };
        if fx.mask == mask {
            return;
        }
        fx.mask = mask;
        self.content.island_handoff(mask);
        fx.invalidate_content();
        self.render();
    }
    pub(super) fn remove_island_input(&mut self) {
        accessibility::remove(self.hwnd);
        self.content.island_cancel_input();
        self.content.closing();
        self.press = None;
        self.anim_timer = false;
        self.feed = Default::default();
        unsafe {
            let _ = KillTimer(self.hwnd, crate::backdrop::PANEL_TIMER);
            let _ = KillTimer(self.hwnd, super::TIMER_TICK);
            let ex = GetWindowLongW(self.hwnd, GWL_EXSTYLE);
            SetWindowLongW(
                self.hwnd,
                GWL_EXSTYLE,
                ex | WS_EX_TRANSPARENT.0 as i32 | WS_EX_NOACTIVATE.0 as i32,
            );
        }
        metrics::idle(lane(self.kind));
    }

    pub(crate) fn retire_island(mut self, at: Instant, keep_content: bool) -> Option<Retiring> {
        if !self.island_ready()
            || !global_motion()
            || !self.content.motion()
            || theme::high_contrast()
            || unsafe { IsIconic(self.hwnd).as_bool() }
        {
            self.close();
            return None;
        }
        metrics::closing(lane(self.kind), exit_lane(self.kind));
        self.remove_island_input();
        let (Some(mut visual), Some(surface), Some(plate)) =
            (self.island_fx.take(), self.surface.take(), self.glass.take())
        else {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            return None;
        };
        if !keep_content {
            // 退出立刻抹去消息、剪贴板与命令，仅保留不含用户数据的页头参与收起。
            // 顶部已经滚出时原位置可能由别的行占据，整张前景都不能留下。
            if self.scroll > 0. {
                visual.foreground = None;
            } else if let Some(pm) = &mut visual.foreground {
                let top = MARGIN + self.content.padding().1 + crate::fly_island::PUBLIC_HEADER_HEIGHT;
                let rows = ((top * self.dpi).floor() as u32).min(pm.height());
                let offset = rows as usize * pm.width() as usize * 4;
                pm.data_mut()[offset..].fill(0);
            }
        }
        visual.reveal.retarget(0., CLOSE_MS, false, at);
        metrics::begin(exit_lane(self.kind));
        let under = visual.seed.take();
        visual.worker = Default::default();
        let mut exit = Retiring {
            hwnd: self.hwnd,
            visual,
            surface,
            plate: Some(plate),
            under,
            pos: self.pos,
            dpi: self.dpi,
            kind: self.kind,
        };
        if !keep_content && !exit.tick(at) {
            return None;
        }
        Some(exit)
    }
}
