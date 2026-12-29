//! 顶栏是半透明的分层窗口。只利用自身底色及 WinDock 的五项材质参数生成局部边光，
//! 不采集桌面，也不会对封面、标题和角标做任何折射。
use super::{fraction, gfx, Frame, Instant, PixmapMut, Spring, Summary, BAR};
use crate::island::{motion::STYLE_MS, theme::Palette};
use tiny_skia::{
    Color, FillRule, GradientStop, LinearGradient, Paint, Point, RadialGradient, SpreadMode, Stroke,
    Transform,
};

pub(super) type Rgb = [u8; 3];

pub(super) fn color(rgb: Rgb, alpha: f32) -> Color {
    // Win32 Surface 存储 BGRA。所有材质计算统一用 RGB，落笔时再交换通道。
    Color::from_rgba8(rgb[2], rgb[1], rgb[0], alpha.clamp(0., 255.).round() as u8)
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t.clamp(0., 1.)).round() as u8)
}

/// 深浅翻转时背景继续平滑过渡。文字短暂提高对比度，避免两种颜色在中间相遇。
fn label_ink(surface: Rgb, light: f32, warning: f32) -> Rgb {
    let [r, g, b] = surface.map(f32::from);
    let bright = 0.213 * r + 0.715 * g + 0.072 * b >= 117.;
    let (normal, urgent, limit) = if bright {
        ([22, 34, 49], [133, 67, 8], [0; 3])
    } else {
        ([245, 248, 253], [255, 220, 147], [255; 3])
    };
    mix(mix(normal, urgent, warning), limit, inversion(light))
}

fn inversion(light: f32) -> f32 {
    (4. * light * (1. - light)).clamp(0., 1.).powi(2)
}

#[derive(Clone, Copy, Default)]
pub(super) struct Ink {
    pub text: Rgb,
    pub surface: Rgb,
    pub marker: Rgb,
    pub wave: Rgb,
    pub warning: Rgb,
    pub badge: Rgb,
    pub numeral: Rgb,
    pub alert: f32,
}

#[derive(Default)]
pub(super) struct Material {
    // 透光、背景柔和度、边缘折射、高光与指针光均继承全局数值。
    optics: [Spring; 5],
    tint: [Spring; 3],
    light: Spring,
    dark_text: Spring,
    glass: Spring,
    alert: Spring,
    hover: Spring,
    press: Spring,
    contrast: bool,
    pointer: Option<[Spring; 2]>,
}

impl Material {
    pub fn retarget(
        &mut self,
        data: &Summary,
        dark_text: bool,
        hover: bool,
        down: bool,
        at: Instant,
        instant: bool,
    ) {
        let duration = if instant { 0. } else { STYLE_MS };
        self.contrast = data.contrast;
        let amount = |v: bool| if v { 1. } else { 0. };
        self.light
            .retarget(amount(data.light.unwrap_or(dark_text)), duration, false, at);
        self.dark_text.retarget(amount(dark_text), duration, false, at);
        self.glass
            .retarget(amount(data.glass && !data.contrast), duration, false, at);
        self.alert.retarget(
            amount(data.notice_status().or(data.primary.as_ref()).is_some_and(|a| a.priority >= 80)),
            duration,
            false,
            at,
        );
        for (value, target) in self.tint.iter_mut().zip(data.tint) {
            value.retarget(target as f32, duration, false, at);
        }
        for (value, target) in self.optics.iter_mut().zip(gfx::material()) {
            value.retarget((target as f32 / 100.).clamp(0., 1.), duration, false, at);
        }
        if instant {
            self.clear_pointer();
        }
        self.interact(hover, down, at, instant);
    }

    pub fn interact(&mut self, hover: bool, down: bool, at: Instant, instant: bool) {
        self.hover.retarget(
            if hover { 1. } else { 0. },
            if instant { 0. } else { STYLE_MS },
            false,
            at,
        );
        self.press.retarget(
            if down { 1. } else { 0. },
            if instant {
                0.
            } else if down {
                85.
            } else {
                125.
            },
            false,
            at,
        );
        // 移出时沿原位置淡去。先清坐标会让最后一道指针光突然跳到胶囊中央。
        if !hover && !self.hover.running(at) {
            self.clear_pointer();
        }
    }

    pub fn pressure(&self, at: Instant) -> f32 {
        self.press.value(at).clamp(0., 1.)
    }
    pub fn clear_pointer(&mut self) {
        self.pointer = None;
    }

    pub fn pointer(&mut self, x: f32, y: f32, at: Instant) -> bool {
        if self.contrast || self.optics[4].target() == 0. {
            return false;
        }
        let Some(point) = self.pointer.as_mut() else {
            self.pointer = Some([Spring::new(x), Spring::new(y)]);
            return true;
        };
        if point[0].target() == x && point[1].target() == y {
            return false;
        }
        point[0].retarget(x, 90., false, at);
        point[1].retarget(y, 90., false, at);
        true
    }

    fn springs(&self) -> impl Iterator<Item = &Spring> {
        self.optics
            .iter()
            .chain(&self.tint)
            .chain([
                &self.light,
                &self.dark_text,
                &self.glass,
                &self.alert,
                &self.hover,
                &self.press,
            ])
            .chain(self.pointer.iter().flatten())
    }

    pub fn running(&self, at: Instant) -> bool {
        self.springs().any(|v| v.running(at))
    }

    pub fn deadline(&self, sampled: Instant) -> Option<Instant> {
        self.springs()
            .filter_map(Spring::end)
            .filter(|&end| end > sampled)
            .min()
    }

    fn ink(&self, at: Instant) -> Ink {
        if self.contrast {
            let palette = Palette::from_options(&serde_json::Value::Null);
            let [ink, bg, selected, on_selected] = if palette.contrast {
                [
                    palette.foreground,
                    palette.background,
                    palette.accent,
                    palette.on_accent,
                ]
                .map(|(r, g, b, _)| [r, g, b])
            } else {
                [[255; 3], [0; 3], [255; 3], [0; 3]]
            };
            return Ink {
                text: ink,
                surface: bg,
                marker: ink,
                wave: ink,
                warning: ink,
                badge: selected,
                numeral: on_selected,
                alert: self.alert.value(at),
            };
        }
        let light = self.light.value(at);
        let warning = self.alert.value(at).clamp(0., 1.);
        let hover = self.hover.value(at).clamp(0., 1.);
        let glass = self.glass.value(at).clamp(0., 1.);
        let tint = self.tint.map(|v| v.value(at).round() as u8);
        let dark = mix([9, 13, 19], [28, 39, 54], glass);
        let surface = mix(mix(dark, [246, 248, 253], light), tint, 0.06 * hover);
        let mint = mix([86, 245, 206], [2, 107, 91], light);
        Ink {
            text: label_ink(surface, light, warning),
            surface,
            marker: mix(
                mix(tint, mix(tint, [13, 33, 54], 0.40), light),
                mix([255, 185, 76], [155, 72, 2], light),
                warning,
            ),
            wave: mint,
            warning: mix([255, 197, 113], [149, 67, 0], light),
            badge: mix(surface, mint, 0.13),
            numeral: mint,
            alert: warning,
        }
    }

    /// 先合成玻璃表面和窄边高光，再由内容层绘制前景，防止高光覆盖文字。
    pub fn paint(&self, pm: &mut PixmapMut<'_>, frame: Frame, dpi: f32, at: Instant) -> Ink {
        let ink = self.ink(at);
        let (x, w, h) = (frame.span.left(), frame.span.width, frame.height);
        let y = (BAR - h) * 0.5;
        let Some(path) = gfx::rrect(x, y, w, h, frame.radius) else {
            return ink;
        };
        let tf = Transform::from_scale(dpi, dpi);
        let mut pen = Paint {
            anti_alias: true,
            ..Default::default()
        };
        let reveal = fraction(h, 4., 20.);
        let opacity = fraction(h, 0., 3.5);
        let line = if self.contrast {
            ink.text
        } else {
            mix([216, 232, 250], [20, 34, 49], self.dark_text.value(at))
        };
        let fill = mix(line, ink.surface, reveal);
        if self.contrast {
            pen.set_color(color(fill, 255.));
            pm.fill_path(&path, &pen, FillRule::Winding, tf, None);
            pen.set_color(color(ink.text, 255.));
            pm.stroke_path(
                &path,
                &pen,
                &Stroke {
                    width: 1.,
                    ..Default::default()
                },
                tf,
                None,
            );
            return ink;
        }
        let [transmission, softness, refraction, shine, glow] =
            self.optics.map(|s| s.value(at).clamp(0., 1.));
        let glass = self.glass.value(at).clamp(0., 1.);
        let hover = self.hover.value(at).clamp(0., 1.);
        let light = self.light.value(at).clamp(0., 1.);
        let alpha = 252. - glass * (20. + 58. * transmission - 12. * softness);
        let alpha = alpha + (255. - alpha) * inversion(light);
        let alpha = (200. + (alpha - 200.) * reveal) * opacity;
        let strength = glass * reveal * (1. - 0.50 * light);
        pen.set_color(color(fill, alpha));
        if strength > 0.001 {
            // 边缘折射在短条内只表现为明暗位置变化，不把半透明的菜单栏本身当作壁纸采样。
            let band = 0.09 + 0.17 * refraction;
            let top = mix(fill, [236, 246, 255], strength * (0.055 + 0.19 * shine));
            let bottom = mix(fill, [183, 219, 255], strength * (0.03 + 0.09 * refraction));
            if let Some(shader) = LinearGradient::new(
                Point::from_xy(x, y),
                Point::from_xy(x, y + h),
                vec![
                    GradientStop::new(0., color(top, alpha)),
                    GradientStop::new(band, color(fill, alpha)),
                    GradientStop::new(1. - band * 0.6, color(fill, alpha)),
                    GradientStop::new(1., color(bottom, alpha)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                pen.shader = shader;
            }
        }
        pm.fill_path(&path, &pen, FillRule::Winding, tf, None);
        let rim = (reveal * (glass * (0.18 + 0.27 * shine) + hover * 0.08)).min(0.48);
        if rim > 0.002 {
            gfx::plate_edge(pm, tf, (x, y, w, h), frame.radius, dpi, rim);
        }
        let highlight = hover * glow * reveal;
        if highlight > 0.002 {
            let (px, py) = self
                .pointer
                .map(|[cx, cy]| (cx.value(at), cy.value(at)))
                .unwrap_or((frame.span.center, y + 2.));
            let center = Point::from_xy(px.clamp(x, x + w), py.clamp(y, y + h));
            let rgb = mix([215, 236, 255], [46, 93, 136], light);
            let a = highlight * (48. + 20. * self.pressure(at));
            if let Some(shader) = RadialGradient::new(
                center,
                center,
                (w * 0.60).clamp(30., 87.),
                vec![
                    GradientStop::new(0., color(rgb, a)),
                    GradientStop::new(0.55, color(rgb, a * 0.43)),
                    GradientStop::new(1., color(rgb, 0.)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                pen.shader = shader;
                pm.fill_path(&path, &pen, FillRule::Winding, tf, None);
            }
        }
        ink
    }
}

#[test]
fn changing_the_color_scheme_keeps_capsule_text_distinct_even_midway() {
    let luma = |rgb: Rgb| {
        let [r, g, b] = rgb.map(f32::from);
        0.213 * r + 0.715 * g + 0.072 * b
    };
    for step in 0..=100 {
        let light = step as f32 / 100.;
        for dark in [[9, 13, 19], [28, 39, 54]] {
            let surface = mix(dark, [246, 248, 253], light);
            for warning in [0., 0.5, 1.] {
                let text = label_ink(surface, light, warning);
                assert!(
                    (luma(text) - luma(surface)).abs() > 92.,
                    "{text:?} on {surface:?}"
                );
            }
        }
    }
}
