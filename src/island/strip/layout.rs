//! 所有距离均为逻辑像素。准备帧时测量文字，动画帧只按可见轮廓排列，不再请求字体或系统状态。
use super::{fraction, Controls, Part, Span, Summary, HEIGHT, IDLE};

pub(super) const LABEL_X: f32 = 29.;
// 预留左右内边距、按压收窄量和至少一个完整汉字加省略号。
pub(super) const STATUS_MIN: f32 = 46.;
pub(super) const STATUS_PAD: f32 = 8.;
const POINT_SLOT: f32 = 18.;
const WAVE_SLOT: f32 = 24.;
const ALARM_SLOT: f32 = 28.;
const NARROW_ALARM: f32 = 22.;
pub(super) const WEATHER_ICON: f32 = 20.;
const TEMP_GAP: f32 = 5.;
const CONDITION_GAP: f32 = 7.;
const WEATHER_PAD: f32 = 8.;

/// 温度必须作为一个整体显示，正负号、数字和单位都使用本次实际栅格化的宽度。
#[derive(Clone, Copy)]
pub(super) struct WeatherMetrics {
    pub temperature: f32,
    pub condition: f32,
}

impl WeatherMetrics {
    fn core(self) -> f32 {
        WEATHER_ICON + TEMP_GAP + self.temperature
    }

    fn width(self, alerts: f32) -> f32 {
        self.core() + 2. * WEATHER_PAD + alerts + Controls::END
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Metrics {
    pub count: f32,
    pub idle: bool,
    pub preview: bool,
    pub notice: bool,
    pub status: bool,
    pub icon_only: bool,
    pub engaged: bool,
    pub music: bool,
    pub wave: bool,
    pub offline: bool,
    pub low_battery: bool,
    pub weather: Option<WeatherMetrics>,
}

/// 左端是封面或来源图标，右端优先保留计数。紧凑通知没有标题、时间与关闭键占位。
#[derive(Default)]
pub(super) struct Row {
    pub idle_center: Option<f32>,
    pub temperature: Option<f32>,
    pub condition: Option<f32>,
    pub condition_alpha: f32,
    pub mark: bool,
    pub title_end: f32,
    pub wave_end: Option<f32>,
    pub badge_end: Option<f32>,
    pub offline: Option<f32>,
    pub low_battery: Option<f32>,
}

impl Metrics {
    fn alerts_width(self) -> f32 {
        (u8::from(self.offline) + u8::from(self.low_battery)) as f32 * ALARM_SLOT
    }

    /// 按压会把轮廓两端各收窄约 1.35 DIP。即使按下也要能读到完整的 99+。
    fn preview_width(self) -> f32 {
        LABEL_X + self.count + 4.
    }

    pub fn notice_width(self) -> Option<f32> {
        self.notice.then_some(self.preview_width())
    }

    pub fn weather_width(self) -> Option<f32> {
        self.weather.map(|weather| weather.width(self.alerts_width()))
    }

    /// 控件必须在当前帧有实际空间时才接受输入。常驻通知只在悬停或聚焦时提供工具入口。
    pub fn controls(self, width: f32, height: f32) -> Controls {
        if let Some(weather) = self.weather {
            // 温度优先于工具。按下时会内缩约 3 DIP，提前预留，避免数字和按钮在按压时消失。
            let alarms = (u8::from(self.offline) + u8::from(self.low_battery)) as f32;
            let minimum = weather.core() + WEATHER_PAD + 3. + alarms * NARROW_ALARM;
            let tools = height >= 20. && width >= minimum + Controls::END;
            return Controls { end: tools.then_some(Part::Tools), ..Default::default() };
        }
        if self.status {
            let offset = self.preview_width();
            if height < 20. || width < offset + STATUS_MIN {
                return Controls::default();
            }
            let tools = self.engaged && width >= offset + STATUS_MIN + Controls::END;
            return Controls {
                status_offset: Some(offset),
                end: tools.then_some(Part::Tools),
                playback: false,
            };
        }
        let body = width - Controls::END;
        let minimum = if self.preview { self.preview_width() } else { 42. };
        if height < 20. || body < minimum || self.notice && !self.engaged {
            return Controls::default();
        }
        Controls {
            end: Some(if self.preview && !self.notice {
                Part::Dismiss
            } else {
                Part::Tools
            }),
            playback: self.music && width >= 132.,
            status_offset: None,
        }
    }

    pub fn preferred_width(self, data: &Summary, title: f32) -> f32 {
        let limit = data.width_limit.clamp(144., 480.);
        if let Some(weather) = self.weather {
            let compact = weather.width(self.alerts_width());
            let expanded = compact + CONDITION_GAP + weather.condition;
            return if self.engaged && weather.condition > 0. && expanded <= limit {
                expanded
            } else {
                compact.min(limit)
            };
        }
        if self.idle {
            return (IDLE + self.alerts_width()).min(limit);
        }
        let controls = self.controls(limit, HEIGHT);
        if self.status {
            let compact = self.preview_width();
            if title == 0. {
                return compact;
            }
            let label = (title.ceil() + 2. * STATUS_PAD + 4.).max(STATUS_MIN);
            return (compact + label + controls.width()).min(limit);
        }
        let badge = if self.preview { self.count } else { POINT_SLOT };
        let wave = if self.wave { WAVE_SLOT } else { 0. };
        let text = LABEL_X + title.ceil() + 12.;
        let width = text + badge + wave + controls.width();
        if let Some(compact) = self.notice_width() {
            return if title == 0. {
                compact + controls.width()
            } else {
                width.min(limit)
            };
        }
        let minimum = if self.preview {
            112.
        } else if controls.playback {
            152.
        } else {
            110.
        };
        width.max(minimum).min(limit)
    }

    /// 说明、工具、图标依次让位。极窄时也不把负温截成正温，整段放不下就只保留天气图标。
    fn place_weather(self, weather: WeatherMetrics, span: Span, controls: Controls) -> Row {
        let left = span.left();
        let mut cursor = span.right() - controls.width();
        let mut row = Row::default();
        let minimum = weather.temperature + WEATHER_PAD;
        let slot = if cursor - left >= self.alerts_width() + weather.core() + WEATHER_PAD {
            ALARM_SLOT
        } else {
            NARROW_ALARM
        };
        if self.low_battery && cursor - left >= slot + minimum {
            row.low_battery = Some(cursor - slot * 0.5);
            cursor -= slot;
        }
        if self.offline && cursor - left >= slot + minimum {
            row.offline = Some(cursor - slot * 0.5);
            cursor -= slot;
        }
        let room = cursor - left;
        if room < minimum {
            row.idle_center = Some((left + cursor) * 0.5);
        } else if room < weather.core() + WEATHER_PAD {
            row.temperature = Some(left + (room - weather.temperature) * 0.5);
        } else {
            let expanded = weather.core() + CONDITION_GAP + weather.condition;
            // 工具尚未占位时，短说明可能暂时放得下。等工具就位后再淡入，避免展开途中闪现两次。
            let show = self.engaged && controls.end == Some(Part::Tools)
                && weather.condition > 0. && room >= expanded + WEATHER_PAD;
            let content = if show { expanded } else { weather.core() };
            // 展开途中保持图标和温度之间的距离，不让工具出现时把整组内容突然挤向一侧。
            let start = left + ((room - content) * 0.5).min(WEATHER_PAD);
            row.idle_center = Some(start + WEATHER_ICON * 0.5);
            row.temperature = Some(start + WEATHER_ICON + TEMP_GAP);
            row.condition = show.then_some(start + weather.core() + CONDITION_GAP);
            row.condition_alpha = fraction(room - expanded, WEATHER_PAD, WEATHER_PAD + 4.);
        }
        row
    }

    pub fn place(self, span: Span, controls: Controls) -> Row {
        if let Some(weather) = self.weather {
            return self.place_weather(weather, span, controls);
        }
        let left = span.left();
        if self.status {
            // 左侧数字始终跟随来源图标，右侧活动标题和工具只能使用剩余空间。
            let body = span.width.min(self.preview_width());
            let enough = self.count > 0. && body >= LABEL_X + self.count;
            return Row {
                mark: true,
                badge_end: enough.then_some(left + body - 8.),
                title_end: controls.status_offset.map_or(0., |_| span.right() - controls.width() - STATUS_PAD),
                ..Default::default()
            };
        }
        // 展开时逐步为工具让位，收起时反向归还。按钮只在完整可见时参与命中。
        let reserved = if self.notice && (self.engaged || self.icon_only) {
            (span.width - self.preview_width()).clamp(0., Controls::END)
        } else {
            controls.width()
        };
        let right = span.right() - reserved;
        let mut row = Row::default();
        if self.idle {
            if self.count == 0. && !self.low_battery && !self.offline {
                // 从短线中央平移到天气入口，工具键出现时图标不突然向左跳。
                row.idle_center = Some(left + span.width.min(IDLE - Controls::END) * 0.5);
                return row;
            }
            // 天气入口和警告各占一格。窄屏先压缩图标间隔，仍然不足时优先低电量。
            let slot = if right - left >= self.alerts_width() + 32. {
                ALARM_SLOT
            } else {
                NARROW_ALARM
            };
            let mut cursor = right;
            if self.low_battery && cursor - left >= slot + 24. {
                row.low_battery = Some(cursor - slot * 0.5);
                cursor -= slot;
            }
            if self.offline && cursor - left >= slot + 24. {
                row.offline = Some(cursor - slot * 0.5);
                cursor -= slot;
            }
            if self.count > 0. && cursor - left >= POINT_SLOT + 24. {
                row.badge_end = Some(cursor - 4.);
                cursor -= POINT_SLOT;
            }
            row.idle_center = Some((left + cursor) * 0.5);
            return row;
        }

        let mut cursor = right;
        if cursor - left < LABEL_X && !self.notice {
            return row;
        }
        row.mark = true;
        let room = |x| x - left - LABEL_X;
        let badge = if self.preview { self.count } else { POINT_SLOT };
        if badge > 0. && room(cursor) >= badge {
            row.badge_end = Some(cursor - 8.);
            cursor -= badge;
        } else if self.notice && badge > 0. {
            // 空间不足时只保留来源图标，不让标题残片与居中的图标重叠。
            return row;
        }
        if self.wave && room(cursor) >= WAVE_SLOT + 30. {
            row.wave_end = Some(cursor - 4.);
            cursor -= WAVE_SLOT;
        }
        row.title_end = cursor - 8.;
        row
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_condition_appears_once_as_the_handle_grows() {
        let layout = Metrics {
            idle: true,
            engaged: true,
            weather: Some(WeatherMetrics { temperature: 28., condition: 12. }),
            ..Default::default()
        };
        let mut alpha = 0.;
        for width in 46..=136 {
            let span = Span { center: 480., width: width as f32 };
            let controls = layout.controls(span.width, HEIGHT);
            let row = layout.place(span, controls);
            let visible = row.condition.map_or(0., |_| row.condition_alpha);
            assert!(visible >= alpha);
            if visible > 0. {
                assert_eq!(controls.end, Some(Part::Tools));
            }
            alpha = visible;
        }
        assert_eq!(alpha, 1.);
    }

    #[test]
    fn weather_text_and_controls_never_share_pixels_at_narrow_widths() {
        let text = WeatherMetrics { temperature: 39., condition: 36. };
        for (offline, low_battery) in [(false, false), (true, false), (true, true)] {
            let layout = Metrics {
                idle: true,
                weather: Some(text),
                engaged: true,
                offline,
                low_battery,
                ..Default::default()
            };
            for width in 28..=240 {
                let controls = layout.controls(width as f32, HEIGHT);
                for pressure in [0., 2.7] {
                    let span = Span { center: 480., width: width as f32 - pressure };
                    let row = layout.place(span, controls);
                    let mut end = span.right() - controls.width();
                    for center in [row.offline, row.low_battery].into_iter().flatten() {
                        end = end.min(center - 10.);
                    }
                    if let Some(x) = row.temperature {
                        assert!(x > span.left() && x + text.temperature < end);
                        if let Some(center) = row.idle_center {
                            assert!(center - WEATHER_ICON * 0.5 > span.left());
                            assert!(center + WEATHER_ICON * 0.5 < x);
                        }
                        if let Some(detail) = row.condition {
                            assert!(detail > x + text.temperature && detail + text.condition < end);
                        }
                    } else {
                        assert!(row.idle_center.is_some());
                        assert!(row.condition.is_none());
                    }
                }
            }
        }
    }
}
