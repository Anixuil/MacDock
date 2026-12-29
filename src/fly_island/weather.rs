//! 实况卡只绘制日历模块已经授权的快照。图片缓存不保存地点和用户数据。
use super::{center_text, limited, IslandPanel, Key, Palette, Prop, Rgba, Ui};
use crate::flyout::rgba;
use crate::i18n::{fill, t};
use crate::island::{api::WeatherCard, weather_icon};
use tiny_skia::{GradientStop, LinearGradient, Paint, Pixmap, Point, Rect, SpreadMode, Transform};

const HEIGHT: f32 = 172.;
const DIVIDER: f32 = 108.;
const ICON: f32 = 72.;
const PAD: f32 = 18.;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Appearance {
    code: Option<u32>,
    day: bool,
    light: bool,
    contrast: bool,
    pixels: u32,
}

/// 温度刷新和面板过渡复用图层，只有天气、昼夜、主题或缩放变化才重新绘制图形。
#[derive(Default)]
pub(super) struct WeatherArt {
    appearance: Option<Appearance>,
    sky: Option<Pixmap>,
    symbol: Option<Pixmap>,
}

impl WeatherArt {
    fn prepare(&mut self, card: &WeatherCard, theme: Palette, dpi: f32) {
        let appearance = Appearance {
            code: card.now.code,
            day: card.now.is_day,
            light: theme.light,
            contrast: theme.contrast,
            pixels: (ICON * dpi).round().clamp(16., 512.) as u32,
        };
        if self.appearance == Some(appearance) {
            return;
        }
        self.appearance = Some(appearance);
        self.sky = sky(appearance);
        self.symbol = weather_icon::render(
            appearance.code,
            appearance.day,
            appearance.pixels,
            theme.light,
            theme.contrast,
        );
    }
}

/// 色彩跟随天气代码。高对比度下由系统底色和文字接管，天气含义始终有文字说明。
fn sky(look: Appearance) -> Option<Pixmap> {
    if look.contrast {
        return None;
    }
    let kind = look.code.map_or(2, |code| crate::widget_data::describe(code).1);
    let (left, right) = match (look.light, look.day, kind) {
        (true, _, 6) => ((234, 231, 255, 252), (182, 181, 226, 245)),
        (true, false, _) => ((230, 236, 255, 252), (162, 183, 237, 245)),
        (true, true, 0 | 1) => ((222, 245, 255, 252), (128, 197, 249, 244)),
        (true, true, _) => ((232, 242, 252, 252), (169, 199, 226, 245)),
        (false, _, 6) => ((41, 39, 77, 246), (87, 80, 147, 225)),
        (false, false, _) => ((15, 29, 62, 246), (50, 73, 140, 225)),
        (false, true, 0 | 1) => ((20, 66, 132, 246), (46, 126, 195, 225)),
        (false, true, 4) => ((27, 49, 76, 246), (55, 97, 136, 225)),
        (false, true, _) => ((33, 58, 95, 246), (78, 120, 164, 225)),
    };
    // 这里只缓存低分辨率的连续色阶，图标与文字均按实际显示比例单独绘制。
    let mut pm = Pixmap::new(128, 48)?;
    let shader = LinearGradient::new(
        Point::from_xy(2., 42.),
        Point::from_xy(120., 4.),
        vec![
            GradientStop::new(0., rgba(left)),
            GradientStop::new(1., rgba(right)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    )?;
    pm.fill_rect(
        Rect::from_xywh(0., 0., 128., 48.)?,
        &Paint {
            shader,
            ..Default::default()
        },
        Transform::identity(),
        None,
    );
    Some(pm)
}

fn extremes(card: &WeatherCard) -> String {
    [(card.high, "High {}°"), (card.low, "Low {}°")]
        .into_iter()
        .filter_map(|(value, label)| {
            let degrees = value.filter(|n| n.is_finite())?.round() as i32;
            Some(fill(label, &degrees.to_string()))
        })
        .collect::<Vec<_>>()
        .join("    ")
}

fn measurements(card: &WeatherCard) -> [(&'static str, &str); 4] {
    [
        (t("Feels like"), &card.feels),
        (t("Humidity"), &card.humidity),
        (t("Wind"), &card.wind),
        (t("Precipitation amount"), &card.precipitation),
    ]
}

/// 卡片使用观测地点的当地时间。刷新失败时保留日期，避免把旧数据当作刚更新的天气。
fn observed(card: &WeatherCard) -> String {
    if card.now.stale {
        fill("Last reading {}", &card.checked)
    } else {
        fill(
            "Updated at {}",
            card.checked.split_whitespace().last().unwrap_or("—"),
        )
    }
}

fn details(card: &WeatherCard) -> String {
    let mut values = vec![
        limited(&card.place, 120),
        card.now.temperature_label(),
        card.now.condition.clone(),
        extremes(card),
        observed(card),
    ];
    values.extend(measurements(card).map(|(label, value)| format!("{label} {value}")));
    values.retain(|value| !value.is_empty());
    values.join(" · ")
}

/// 光晕和降水只占用图标周围的天空。指针移入时短暂变化，静止后不唤醒面板。
fn atmosphere(ui: &mut Ui, card: &WeatherCard, y: f32, theme: Palette, drift: f32) {
    if theme.contrast || ui.w < 380. {
        return;
    }
    let Some(code) = card.now.code else { return };
    let kind = crate::widget_data::describe(code).1;
    let center = (ui.w - PAD - ICON * 0.5, y + 64.);
    let glow = match (kind, card.now.is_day) {
        (0 | 1, true) => (255, 229, 155, 94),
        (6, _) => (187, 169, 255, 78),
        (_, false) => (135, 167, 255, 72),
        _ => (186, 228, 255, 55),
    };
    ui.light((0., y, ui.w, HEIGHT), 15., center, 89. + 12. * drift, glow, 0);
    let ink = if theme.light {
        (57, 102, 158, 73)
    } else {
        (206, 232, 255, 106)
    };
    let points = [
        (143., 52.),
        (122., 82.),
        (109., 38.),
        (98., 69.),
        (134., 92.),
        (14., 52.),
        (12., 86.),
    ];
    for (i, (inset, top)) in points.into_iter().enumerate() {
        let depth = if i % 2 == 0 { 1. } else { 0.6 };
        let x = ui.w - inset;
        match kind {
            4 | 6 => {
                let fall = drift * 9. * depth;
                let pos = x - fall * 0.35;
                let h = y + top + fall;
                ui.line(pos, h, pos - 2.4 * depth, h + 6. * depth, 1.1, ink);
            }
            5 => ui.circle(x + 3. * drift, y + top + drift * 7. * depth, 1.6 * depth, ink),
            0 | 1 if !card.now.is_day => ui.circle(x, y + top, depth * (1. + drift * 0.5), ink),
            _ => break,
        }
    }
}

impl IslandPanel {
    /// 展开时只让天气图标轻微上移，实测温度和指标直接落位，不显示插值温度。
    pub(super) fn weather_card(&mut self, ui: &mut Ui, card: &WeatherCard, y: f32, key: Key) -> f32 {
        self.descriptions.push((y, HEIGHT, details(card)));
        let end = y + HEIGHT + 9.;
        if !ui.intersects_y(y, HEIGHT) {
            return end;
        }
        let theme = self.theme;
        self.weather_art.prepare(card, theme, ui.island_scale());
        let reveal = self.motion.value(key, Prop::Reveal, 1., 0.25, 280.).clamp(0., 1.);
        let w = ui.w;
        let hover = self.motion.enabled
            && ui
                .pointer()
                .is_some_and(|(x, py)| (0.0..w).contains(&x) && (y..y + HEIGHT).contains(&py));
        let drift = self
            .motion
            .value(key, Prop::Hot, if hover { 1. } else { 0. }, 0., 340.);
        let rect = (0., y, w, HEIGHT);
        if let Some(sky) = &self.weather_art.sky {
            ui.island_image_rounded(sky, rect, rect, 15., 1.);
        } else {
            ui.fill(0., y, w, HEIGHT, 15., theme.background);
        }
        atmosphere(ui, card, y, theme, drift);
        let (ink, subtle, rule) = weather_ink(theme);
        ui.outline(0., y, w, HEIGHT, 15., 1., rule);

        let time = observed(card);
        let time_w = ui.text_w(&time, 11.8, 450).min(w * 0.52);
        ui.text_mid(w - PAD - time_w, y + 21., &time, 11.8, 450, subtle, time_w + 1.);
        ui.glyph(PAD + 6., y + 21., '\u{E707}', 13., subtle);
        ui.text_mid(
            PAD + 19.,
            y + 21.,
            &limited(&card.place, 100),
            14.,
            600,
            ink,
            (w - 2. * PAD - 33. - time_w).max(24.),
        );

        let icon_x = w - PAD - ICON;
        let icon_y = y + 31. + 5. * (1. - reveal) - 2. * drift;
        if let Some(symbol) = &self.weather_art.symbol {
            let frame = (icon_x, icon_y, ICON, ICON);
            ui.island_image_rounded(symbol, frame, frame, 0., reveal);
        }
        let temperature = card.now.temperature_label();
        let number = temperature.trim_end_matches("°C");
        let size = if w < 345. { 36. } else { 44. };
        let width = ui.text_mid(PAD - 1., y + 67., number, size, 550, ink, 112.);
        let unit = ui.text_mid(PAD + width, y + 57., "°C", 21., 500, ink, 42.);
        let start = PAD + width + unit + 19.;
        let available = (icon_x - start - 6.).max(16.);
        let range = extremes(card);
        ui.text_mid(
            start,
            y + if range.is_empty() { 67. } else { 55. },
            &card.now.condition,
            17.,
            600,
            ink,
            available,
        );
        if !range.is_empty() {
            ui.smooth_label_mid(start, y + 80., &range, 12.4, subtle, Some(available));
        }

        ui.line(
            PAD,
            y + DIVIDER,
            w - PAD,
            y + DIVIDER,
            1. / ui.island_scale(),
            rule,
        );
        let col = (w - 12.) / 4.;
        for (i, (label, value)) in measurements(card).into_iter().enumerate() {
            let x = 6. + i as f32 * col;
            if i > 0 {
                ui.line(x, y + 123., x, y + 157., 1. / ui.island_scale(), rule);
            }
            let limit = col - 8.;
            let size = if ui.text_w(label, 12., 400) > limit {
                11.
            } else {
                12.
            };
            center_text(ui, x + col * 0.5, y + 127., label, size, 400, subtle, limit);
            center_text(ui, x + col * 0.5, y + 149., value, 14., 600, ink, limit);
        }
        end
    }
}

fn weather_ink(theme: Palette) -> (Rgba, Rgba, Rgba) {
    if theme.contrast {
        (theme.foreground, theme.foreground, theme.foreground)
    } else if theme.light {
        ((15, 36, 68, 255), (42, 67, 96, 255), (34, 66, 106, 55))
    } else {
        ((255, 255, 255, 255), (222, 237, 253, 255), (220, 238, 255, 64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::island::{api::Row, calendar};

    fn sample() -> Box<WeatherCard> {
        let mut rows = calendar::sample_weather_rows();
        let Row::Weather(card) = rows.remove(0) else {
            panic!("missing current weather")
        };
        card
    }

    #[test]
    fn weather_readout_handles_freezing_missing_and_stale_measurements() {
        let mut card = sample();
        card.now.temperature = -12.6;
        card.high = None;
        card.low = Some(-16.2);
        card.now.stale = true;
        let label = details(&card);
        assert!(label.contains("-13°C") && label.contains("-16°"));
        assert!(label.contains(&card.checked) && label.contains(&card.humidity));
        assert_eq!(extremes(&card), fill("Low {}°", "-16"));
        card.low = None;
        assert!(extremes(&card).is_empty());
        card.now.temperature = f64::NAN;
        assert_eq!(card.now.temperature_label(), "—°C");
    }

    #[test]
    fn updating_temperature_reuses_art_while_night_and_contrast_change_it() {
        let mut card = sample();
        card.now.code = Some(0);
        let mut palette = Palette::from_options(&serde_json::json!({"look":"dark"}));
        palette.contrast = false;
        let mut art = WeatherArt::default();
        art.prepare(&card, palette, 1.5);
        let icon = art.symbol.as_ref().unwrap();
        let sun = icon.data().to_vec();
        let pixels = icon.data().as_ptr();
        card.now.temperature += 1.;
        art.prepare(&card, palette, 1.5);
        assert_eq!(pixels, art.symbol.as_ref().unwrap().data().as_ptr());
        card.now.is_day = false;
        art.prepare(&card, palette, 1.5);
        assert_ne!(sun, art.symbol.as_ref().unwrap().data());
        assert!(art.sky.is_some());
        palette.contrast = true;
        art.prepare(&card, palette, 2.);
        assert!(art.sky.is_none());
        assert_eq!(art.symbol.as_ref().unwrap().width(), 144);
    }
}
