//! 空闲胶囊只接收当前天气快照。图标和文字在快照或显示参数变化时更新，动画只合成缓存。
use super::super::layout::{Row, WeatherMetrics, WEATHER_ICON};
use super::{Canvas, Font, Label, Summary, MID};
use crate::{gfx, island::weather_icon};
use tiny_skia::{Pixmap, PixmapPaint, Transform};

#[derive(Clone, Copy, PartialEq)]
struct IconKey {
    code: Option<u32>,
    day: bool,
    size: u32,
    light: bool,
    contrast: bool,
}

/// 图标按天气码、昼夜和实际像素尺寸缓存，切换语言只需替换说明文字。
#[derive(Default)]
pub(super) struct Weather {
    icon: Option<(IconKey, Option<Pixmap>)>,
    degrees: Option<f64>,
    temperature: Option<Label>,
    condition: Option<Label>,
    stale: bool,
}

impl Weather {
    pub(super) fn measure(&mut self, data: &Summary, dpi: f32, dark_text: bool) -> Option<WeatherMetrics> {
        let now = data.compact.weather.as_ref();
        let key = IconKey {
            code: now.and_then(|current| current.code),
            day: now.is_none_or(|current| current.is_day),
            size: (WEATHER_ICON * dpi).round().max(1.) as u32,
            light: data.light.unwrap_or(dark_text),
            contrast: data.contrast,
        };
        if self.icon.as_ref().is_none_or(|(old, _)| *old != key) {
            let image = weather_icon::render(key.code, key.day, key.size, key.light, key.contrast);
            self.icon = Some((key, image));
        }
        self.stale = now.is_some_and(|current| current.stale);
        if now.is_none() && !data.compact.weather_pending {
            self.degrees = None;
            self.temperature = None;
            self.condition = None;
            return None;
        }

        let font = Font {
            face: gfx::ui_face(),
            px: (13. * dpi).round().max(1.) as i32,
            weight: 600,
        };
        let degrees = now.map(|reading| reading.temperature);
        if self.degrees != degrees || self.temperature.as_ref().is_none_or(|label| label.font != font) {
            self.degrees = degrees;
            let value = now.map_or_else(|| "--°C".to_owned(), |reading| reading.temperature_label());
            self.temperature = Label::new(value, font);
        }
        let detail_font = Font {
            px: (11.5 * dpi).round().max(1.) as i32,
            weight: 500,
            ..font
        };
        let condition = now.map_or("", |reading| reading.condition.trim());
        if condition.is_empty() || condition.chars().any(char::is_control) {
            self.condition = None;
        } else if self
            .condition
            .as_ref()
            .is_none_or(|label| label.text != condition || label.font != detail_font)
        {
            self.condition = Label::new(condition.to_owned(), detail_font);
        }

        let width = |label: &Label| label.pixels.width() as f32 / dpi;
        Some(WeatherMetrics {
            temperature: width(self.temperature.as_ref()?),
            condition: self.condition.as_ref().map_or(0., width),
        })
    }

    /// 图标与文字共享视觉中线，温度保留完整字形，说明只在空间足够时出现。
    pub(super) fn paint(&self, canvas: &mut Canvas<'_, '_>, row: &Row, alpha: f32) {
        let dpi = canvas.dpi;
        if let (Some(x), Some((_, Some(icon)))) = (row.idle_center, self.icon.as_ref()) {
            canvas.pm.draw_pixmap(
                (x * dpi - icon.width() as f32 * 0.5).round() as i32,
                (MID * dpi - icon.height() as f32 * 0.5).round() as i32,
                icon.as_ref(),
                &PixmapPaint {
                    opacity: alpha,
                    ..Default::default()
                },
                Transform::identity(),
                None,
            );
        }
        let mut draw = |left: Option<f32>, text: Option<&Label>, opacity: f32| {
            if let (Some(left), Some(label)) = (left, text) {
                let x = left * dpi;
                let end = x + label.pixels.width() as f32 + 1.;
                label.paint(canvas.pm, x, MID * dpi, end, canvas.ink.text, alpha * opacity);
            }
        };
        let contrast = self.icon.as_ref().is_some_and(|(key, _)| key.contrast);
        draw(
            row.temperature,
            self.temperature.as_ref(),
            if self.stale && !contrast { 0.84 } else { 1. },
        );
        let detail = if contrast { 1. } else { 0.78 };
        draw(row.condition, self.condition.as_ref(), detail * row.condition_alpha);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::island::{api::WeatherNow, settings::Settings, state};

    #[test]
    fn temperature_and_sky_refresh_independently_and_never_keep_an_old_value_after_disconnect() {
        let mut summary = state::summarize(&Settings::default(), &[], false);
        summary.light = Some(false);
        summary.contrast = false;
        let mut weather = Weather::default();
        assert!(weather.measure(&summary, 1., false).is_none());
        summary.compact.weather_pending = true;
        weather.measure(&summary, 1., false).unwrap();
        assert_eq!(weather.temperature.as_ref().unwrap().text, "--°C");
        assert!(weather.condition.is_none());
        summary.compact.weather_pending = false;
        summary.compact.weather = Some(WeatherNow {
            temperature: 12.3,
            code: Some(0),
            is_day: true,
            condition: "晴".into(),
            stale: false,
        });
        let icon = |weather: &Weather| weather.icon.as_ref().unwrap().1.as_ref().unwrap().data().as_ptr();
        let text = |weather: &Weather| weather.temperature.as_ref().unwrap().pixels.data().as_ptr();
        let first = weather.measure(&summary, 1.25, false).unwrap();
        let day = icon(&weather);
        let digits = text(&weather);
        assert_eq!(weather.temperature.as_ref().unwrap().text, "12°C");
        weather.measure(&summary, 1.25, false).unwrap();
        assert_eq!((icon(&weather), text(&weather)), (day, digits));
        summary.compact.weather.as_mut().unwrap().temperature = -12.1;
        let frost = weather.measure(&summary, 1.25, false).unwrap();
        assert!(frost.temperature > first.temperature);
        assert_eq!(icon(&weather), day);
        assert_eq!(weather.temperature.as_ref().unwrap().text, "-12°C");
        let pixels = weather.icon.as_ref().unwrap().1.as_ref().unwrap().clone();
        let cold = text(&weather);
        summary.compact.weather.as_mut().unwrap().is_day = false;
        weather.measure(&summary, 1.25, false).unwrap();
        assert_eq!(text(&weather), cold);
        assert_ne!(
            weather.icon.as_ref().unwrap().1.as_ref().unwrap().data(),
            pixels.data()
        );
        summary.compact.weather = None;
        assert!(weather.measure(&summary, 1.25, false).is_none());
        assert!(weather.temperature.is_none() && weather.condition.is_none());
    }
}
