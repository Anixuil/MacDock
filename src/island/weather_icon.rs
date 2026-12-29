//! 灵动岛天气图标。与桌面小组件共用天气码分类，在 100 × 100 的画布内保留约 4% 的安全边距。
use crate::{gfx, widget_data};
use tiny_skia::{
    BlendMode, Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, Path, PathBuilder,
    Pixmap, Point, RadialGradient, SpreadMode, Stroke, Transform,
};

type Rgb = (u8, u8, u8);

/// 设计色使用 RGB。Win32 分层窗口读取预乘 BGRA，只在交给 tiny-skia 时交换通道。
fn color((r, g, b): Rgb, alpha: u8) -> Color {
    Color::from_rgba8(b, g, r, alpha)
}

fn solid(rgb: Rgb, alpha: u8) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color(color(rgb, alpha));
    paint
}

fn stops([top, mid, bottom]: [Rgb; 3]) -> Vec<GradientStop> {
    vec![
        GradientStop::new(0., color(top, 255)),
        GradientStop::new(0.58, color(mid, 255)),
        GradientStop::new(1., color(bottom, 255)),
    ]
}

/// 顶栏小图减少纹理并加粗线条。高对比度以系统前景色绘制，通过镂空区分重叠的轮廓。
struct Icon {
    image: Pixmap,
    scale: Transform,
    compact: bool,
    day: bool,
    light: bool,
    monochrome: Option<Rgb>,
}

impl Icon {
    fn ink(&self, dark_bg: Rgb, light_bg: Rgb) -> Rgb {
        self.monochrome
            .unwrap_or(if self.light { light_bg } else { dark_bg })
    }

    fn fill(&mut self, path: &Path, paint: &Paint<'_>) {
        self.image
            .fill_path(path, paint, FillRule::Winding, self.scale, None);
    }

    fn stroke(&mut self, path: &Path, paint: &Paint<'_>, width: f32) {
        let pen = Stroke {
            width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        self.image.stroke_path(path, paint, &pen, self.scale, None);
    }

    fn line(&mut self, a: (f32, f32), b: (f32, f32), width: f32, rgb: Rgb) {
        let mut line = PathBuilder::new();
        line.move_to(a.0, a.1);
        line.line_to(b.0, b.1);
        self.stroke(&line.finish().unwrap(), &solid(rgb, 255), width);
    }

    /// 复用小组件从左上方照亮的渐变。浅色背景需要更深的外沿，夜间则保留冷色亮部。
    fn shape(&mut self, path: &Path, shades: [Rgb; 3], overlap: bool) {
        if let Some(ink) = self.monochrome {
            if overlap {
                let erase = Paint {
                    blend_mode: BlendMode::Clear,
                    ..Default::default()
                };
                self.stroke(path, &erase, if self.compact { 10. } else { 6. });
            }
            self.fill(path, &solid(ink, 255));
            return;
        }
        let b = path.bounds();
        let mut paint = solid(shades[1], 255);
        if let Some(shader) = LinearGradient::new(
            Point::from_xy(b.left() + b.width() * 0.34, b.top()),
            Point::from_xy(b.left() + b.width() * 0.62, b.bottom()),
            stops(shades),
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            paint.shader = shader;
        }
        if overlap || self.light {
            let alpha = if self.light { 130 } else { 75 };
            self.stroke(path, &solid(shades[2], alpha), if self.compact { 4. } else { 2. });
        }
        self.fill(path, &paint);
    }

    fn sun(&mut self, x: f32, y: f32, r: f32) {
        let mut rays = PathBuilder::new();
        for n in 0..8 {
            let (dy, dx) = (n as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
            rays.move_to(x + dx * r * 1.39, y + dy * r * 1.39);
            rays.line_to(x + dx * r * 1.72, y + dy * r * 1.72);
        }
        let ray = self.ink((255, 193, 51), (225, 119, 9));
        let thickness = if self.compact {
            (r * 0.35).max(6.5)
        } else {
            r * 0.29
        };
        self.stroke(&rays.finish().unwrap(), &solid(ray, 255), thickness);
        let disc = PathBuilder::from_circle(x, y, r).unwrap();
        let mut paint = solid(ray, 255);
        if self.monochrome.is_none() {
            let shades = if self.light {
                [(255, 233, 121), (255, 181, 13), (231, 106, 5)]
            } else {
                [(255, 248, 180), (255, 206, 53), (255, 148, 10)]
            };
            if let Some(shader) = RadialGradient::new(
                Point::from_xy(x - r * 0.32, y - r * 0.44),
                Point::from_xy(x, y),
                r * 1.08,
                stops(shades),
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                paint.shader = shader;
            }
        }
        self.fill(&disc, &paint);
    }

    fn star(&mut self, x: f32, y: f32, r: f32) {
        let mut p = PathBuilder::new();
        p.move_to(x, y - r);
        for (dx, dy) in [(0.88, 0.), (0., 1.), (-0.88, 0.), (0., -1.)] {
            p.quad_to(x, y, x + dx * r, y + dy * r);
        }
        p.close();
        let ink = self.ink((255, 234, 157), (96, 88, 184));
        self.fill(&p.finish().unwrap(), &solid(ink, 255));
    }

    /// 月牙本身为闭合路径，让圆弧内侧透出实际的面板或胶囊底色。
    fn moon(&mut self, x: f32, y: f32, r: f32) {
        let mut p = PathBuilder::new();
        p.move_to(x, y - r);
        p.cubic_to(x - r * 0.55, y - r, x - r, y - r * 0.55, x - r, y);
        p.cubic_to(x - r, y + r * 0.56, x - r * 0.55, y + r, x, y + r);
        p.cubic_to(
            x + r * 0.46,
            y + r,
            x + r * 0.87,
            y + r * 0.69,
            x + r * 0.98,
            y + r * 0.28,
        );
        p.quad_to(x + r, y + r * 0.18, x + r * 0.89, y + r * 0.22);
        p.cubic_to(
            x + r * 0.22,
            y + r * 0.4,
            x - r * 0.32,
            y - r * 0.3,
            x + r * 0.08,
            y - r * 0.89,
        );
        p.quad_to(x + r * 0.15, y - r, x, y - r);
        p.close();
        let shades = if self.light {
            [(188, 209, 255), (118, 144, 224), (67, 83, 173)]
        } else {
            [(255, 253, 231), (221, 231, 255), (151, 173, 244)]
        };
        self.shape(&p.finish().unwrap(), shades, false);
        self.star(
            x + r * 0.58,
            y - r * 0.43,
            r * if self.compact { 0.4 } else { 0.32 },
        );
        if !self.compact {
            self.star(x + r * 0.99, y - r * 0.92, r * 0.13);
        }
    }

    /// 云底与三段云冠共用一条曲线，不会在缩放后露出拼接缝。
    fn cloud(&mut self, bounds: (f32, f32, f32, f32), shaded: bool, overlap: bool, outline: bool) {
        let (x, y, w, h) = bounds;
        let mut p = PathBuilder::new();
        p.move_to(x + 0.24 * w, y + h);
        p.cubic_to(x + 0.1 * w, y + h, x, y + 0.85 * h, x, y + 0.65 * h);
        p.cubic_to(
            x,
            y + 0.46 * h,
            x + 0.09 * w,
            y + 0.31 * h,
            x + 0.23 * w,
            y + 0.30 * h,
        );
        p.cubic_to(
            x + 0.34 * w,
            y - 0.15 * h,
            x + 0.73 * w,
            y - 0.08 * h,
            x + 0.79 * w,
            y + 0.38 * h,
        );
        p.cubic_to(
            x + 1.055 * w,
            y + 0.4 * h,
            x + 1.09 * w,
            y + h,
            x + 0.79 * w,
            y + h,
        );
        p.close();
        let cloud = p.finish().unwrap();
        if outline {
            let ink = self.ink((201, 216, 238), (65, 86, 123));
            self.stroke(&cloud, &solid(ink, 255), if self.compact { 8. } else { 5. });
            return;
        }
        let shades = match (self.light, shaded, self.day) {
            (true, true, _) => [(174, 190, 216), (111, 132, 170), (59, 79, 128)],
            (true, false, true) => [(222, 238, 255), (162, 196, 236), (90, 133, 186)],
            (true, false, false) => [(211, 221, 254), (148, 167, 217), (80, 101, 164)],
            (false, true, _) => [(207, 217, 244), (150, 166, 213), (98, 110, 171)],
            (false, false, true) => [(255, 255, 255), (230, 243, 255), (169, 198, 230)],
            (false, false, false) => [(234, 239, 255), (194, 207, 242), (135, 159, 217)],
        };
        self.shape(&cloud, shades, overlap);
    }

    fn rain(&mut self, code: u32) {
        let blue = self.ink((97, 204, 255), (14, 110, 201));
        let weight = if self.compact { 8. } else { 6. };
        let (length, count) = match code {
            51..=57 => (7., 3),
            65 | 67 | 82 => (17., if self.compact { 3 } else { 5 }),
            _ => (13., 3),
        };
        for i in 0..count {
            let x = 29. + 48. * i as f32 / (count - 1) as f32;
            let h = length + if i % 2 == 1 { 4. } else { 0. };
            self.line((x, 70.), (x - h * 0.36, 70. + h), weight, blue);
        }
    }

    fn snow(&mut self) {
        let ice = self.ink((177, 232, 255), (32, 122, 186));
        for (x, y) in [(25., 75.), (50., 84.), (75., 75.)] {
            if self.compact {
                self.fill(&PathBuilder::from_circle(x, y, 5.8).unwrap(), &solid(ice, 255));
            } else {
                for (dx, dy) in [(0., 8.5), (7.36, 4.25), (-7.36, 4.25)] {
                    self.line((x - dx, y - dy), (x + dx, y + dy), 3.8, ice);
                }
            }
        }
    }

    fn storm(&mut self) {
        let blue = self.ink((110, 201, 255), (40, 114, 195));
        for x in [23., 80.] {
            self.line((x, 69.), (x - 4., 80.), if self.compact { 7. } else { 5. }, blue);
        }
        let mut bolt = PathBuilder::new();
        bolt.move_to(49., 43.);
        for (x, y) in [
            (69., 43.),
            (54., 62.),
            (68., 62.),
            (36., 94.),
            (45., 71.),
            (32., 71.),
        ] {
            bolt.line_to(x, y);
        }
        bolt.close();
        let base = self.ink((255, 149, 17), (221, 97, 2));
        self.shape(
            &bolt.finish().unwrap(),
            [(255, 249, 157), (255, 206, 36), base],
            true,
        );
    }

    fn draw(&mut self, code: Option<u32>) {
        let Some(code) = code else {
            self.cloud((10., 20., 80., 57.), false, false, true);
            return;
        };
        match widget_data::describe(code).1 {
            0 if self.day => self.sun(50., 50., 24.),
            0 => self.moon(48., 50., 40.),
            1 => {
                let clear = code == 1;
                match (self.day, clear) {
                    (true, true) => self.sun(41., 40., 18.),
                    (true, false) => self.sun(35., 35., 15.),
                    (false, true) => self.moon(38., 38., 31.),
                    (false, false) => self.moon(34., 35., 27.),
                }
                let bounds = if clear {
                    (28., 44., 65., 42.)
                } else {
                    (12., 36., 81., 52.)
                };
                self.cloud(bounds, false, true, false);
            }
            2 if code == 3 => {
                self.cloud((7., 14., 69., 45.), true, false, false);
                self.cloud((13., 32., 80., 52.), false, true, false);
            }
            3 => {
                self.cloud((9., 8., 82., 49.), false, false, false);
                let ink = self.ink((192, 213, 237), (75, 105, 148));
                for (x, y) in [(15., 71.), (25., 86.)] {
                    self.line((x, y), (x + 60., y), if self.compact { 8. } else { 6. }, ink);
                }
            }
            kind @ (4 | 5 | 6) => {
                let showers = matches!(code, 80..=82 | 85 | 86);
                if showers {
                    if self.day {
                        self.sun(29., 28., 11.5)
                    } else {
                        self.moon(28., 27., 20.)
                    }
                    self.cloud((13., 16., 79., 44.), false, true, false);
                } else {
                    self.cloud((8., 8., 84., 51.), kind == 6, false, false);
                }
                match kind {
                    4 => self.rain(code),
                    5 => self.snow(),
                    _ => self.storm(),
                }
            }
            _ => self.cloud((10., 20., 80., 57.), false, false, true),
        }
    }
}

/// 生成指定物理像素大小的透明图标。小图先超采样再按面积缩小，兼顾斜线与亚像素边缘。
pub(crate) fn render(
    code: Option<u32>,
    is_day: bool,
    size: u32,
    light: bool,
    contrast: bool,
) -> Option<Pixmap> {
    let samples = match size {
        0 => return None,
        1..=32 => 4,
        33..=128 => 2,
        _ => 1,
    };
    let pixels = size * samples;
    let scale = pixels as f32 / 100.;
    let monochrome = contrast.then(|| {
        let theme = super::theme::Palette::from_options(&serde_json::Value::Null);
        if theme.contrast && theme.light == light {
            let (r, g, b, _) = theme.foreground;
            (r, g, b)
        } else if light {
            (0, 0, 0)
        } else {
            (255, 255, 255)
        }
    });
    let mut icon = Icon {
        image: Pixmap::new(pixels, pixels)?,
        scale: Transform::from_scale(scale, scale),
        compact: size < 32,
        light,
        day: is_day,
        monochrome,
    };
    icon.draw(code);
    if samples == 1 {
        Some(icon.image)
    } else {
        gfx::resize_area(&icon.image, size, size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::{PixmapPaint, Rect};

    const CODES: [Option<u32>; 12] = [
        None,
        Some(0),
        Some(1),
        Some(2),
        Some(3),
        Some(45),
        Some(51),
        Some(61),
        Some(65),
        Some(80),
        Some(71),
        Some(95),
    ];

    #[test]
    fn weather_icons_keep_premultiplied_edges_and_match_the_requested_size() {
        assert!(render(Some(0), true, 0, false, false).is_none());
        for size in [16, 19, 22, 51, 65, 130] {
            for code in CODES {
                let icon = render(code, true, size, false, false).unwrap();
                assert_eq!((icon.width(), icon.height()), (size, size));
                let mut covered = 0;
                for (index, px) in icon.data().chunks_exact(4).enumerate() {
                    let (x, y) = (index as u32 % size, index as u32 / size);
                    assert!(px[..3].iter().all(|&c| c <= px[3]));
                    if size >= 51 && (x == 0 || x == size - 1 || y == 0 || y == size - 1) {
                        assert_eq!(px[3], 0, "weather icon clipped at {code:?} {size}px");
                    }
                    covered += u32::from(px[3] > 70);
                }
                assert!(covered > size * size / 15, "faint icon {code:?} at {size}px");
            }
        }
    }

    #[test]
    fn clear_weather_changes_at_night_and_missing_data_has_a_neutral_outline() {
        for light in [false, true] {
            let clear = render(Some(0), true, 20, light, false).unwrap();
            let night = render(Some(0), false, 20, light, false).unwrap();
            let missing = render(None, true, 20, light, false).unwrap();
            let center = (20 * 10 + 10) * 4;
            let sun = &clear.data()[center..center + 4];
            assert!(sun[2] > sun[0] && sun[3] == 255);
            assert_ne!(clear.data(), night.data());
            assert_eq!(missing.data()[center + 3], 0);
            assert_eq!(
                missing.data(),
                render(Some(999), false, 20, light, false).unwrap().data()
            );
        }
    }

    /// 自上而下为深色昼夜、浅色昼夜、黑底高对比和白底高对比。每格为 64、16、22 像素。
    #[test]
    fn weather_icon_matrix() {
        let rows = [
            (true, false, false, (24, 26, 31)),
            (false, false, false, (24, 26, 31)),
            (true, true, false, (246, 248, 252)),
            (false, true, false, (246, 248, 252)),
            (true, false, true, (0, 0, 0)),
            (false, true, true, (255, 255, 255)),
        ];
        let width = CODES.len() as u32 * 96;
        let mut sheet = Pixmap::new(width, rows.len() as u32 * 112).unwrap();
        for (row, (day, light, contrast, bg)) in rows.into_iter().enumerate() {
            let y = row as i32 * 112;
            sheet.fill_rect(
                Rect::from_xywh(0., y as f32, width as f32, 112.).unwrap(),
                &solid(bg, 255),
                Transform::identity(),
                None,
            );
            for (column, code) in CODES.into_iter().enumerate() {
                let x = column as i32 * 96;
                for (size, dx, dy) in [(64, 16, 9), (16, 22, 84), (22, 51, 81)] {
                    let icon = render(code, day, size, light, contrast).unwrap();
                    assert!(icon.pixels().iter().any(|p| p.alpha() > 190));
                    sheet.draw_pixmap(
                        x + dx,
                        y + dy,
                        icon.as_ref(),
                        &PixmapPaint::default(),
                        Transform::identity(),
                        None,
                    );
                }
            }
        }
        if let Some(dir) = std::env::var_os("MACDOCK_ISLAND_CAPTURE_DIR").filter(|p| !p.is_empty()) {
            let dir = std::path::PathBuf::from(dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("weather-icons.png");
            assert!(gfx::save_png(
                &path.to_string_lossy(),
                width,
                sheet.height(),
                sheet.data()
            ));
        }
    }
}
