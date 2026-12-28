//! 所有距离均为逻辑像素。准备帧时测量文字，动画帧只按可见轮廓排列，不再请求字体或系统状态。
use super::{Controls, Span, Summary, IDLE};

pub(super) const LABEL_X: f32 = 29.;
const POINT_SLOT: f32 = 18.;
const WAVE_SLOT: f32 = 24.;
const ALARM_SLOT: f32 = 28.;
const NARROW_ALARM: f32 = 22.;

#[derive(Clone, Copy, Default)]
pub(super) struct Metrics {
    pub clock: f32,
    pub count: f32,
    pub idle: bool,
    pub preview: bool,
    pub wave: bool,
    pub offline: bool,
    pub low_battery: bool,
}

/// 左端是封面或来源图标，右端依次保留时钟和操作区，中间的标题最先让出空间。
#[derive(Default)]
pub(super) struct Row {
    pub clock: Option<f32>,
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

    pub fn preferred_width(self, data: &Summary, title: f32) -> f32 {
        let limit = data.width_limit.clamp(144., 480.);
        if self.idle {
            let normal = IDLE.max(self.clock + 65.);
            return (normal + self.alerts_width()).min(limit);
        }
        let controls = Controls::for_frame(data, limit, super::HEIGHT, self.clock);
        let badge = if self.preview { self.count } else { POINT_SLOT };
        let wave = if self.wave { WAVE_SLOT } else { 0. };
        let text = LABEL_X + title.ceil() + 7.;
        let width = text + badge + wave + self.clock + 6. + controls.width();
        let minimum = if self.preview {
            if title == 0. {
                138.
            } else {
                168.
            }
        } else if controls.playback {
            190.
        } else {
            144.
        };
        width.max(minimum).min(limit)
    }

    pub fn place(self, span: Span, controls: Controls) -> Row {
        let left = span.left();
        let right = span.right() - controls.width();
        let mut row = Row::default();
        if self.idle {
            let mut room = right - left - self.clock;
            // 留出时间和未读点的位置。窄屏先压缩图标间隔，仍然不足时优先低电量。
            let slot = if room >= self.alerts_width() + 24. {
                ALARM_SLOT
            } else {
                NARROW_ALARM
            };
            let mut cursor = right;
            if self.low_battery && room >= slot + 24. {
                row.low_battery = Some(cursor - slot * 0.5);
                cursor -= slot;
                room -= slot;
            }
            if self.offline && room >= slot + 24. {
                row.offline = Some(cursor - slot * 0.5);
                room -= slot;
            }
            if room >= 8. {
                let x = left + (room * 0.5 + 8.).min(room - 4.).min(LABEL_X);
                row.clock = Some(x);
                if x - left >= 19. {
                    row.badge_end = Some(x - 7.);
                }
            }
            return row;
        }

        let mut cursor = right - 6.;
        if cursor - left >= self.clock + 6. {
            cursor -= self.clock;
            row.clock = Some(cursor);
        }
        if cursor - left < LABEL_X {
            return row;
        }
        row.mark = true;
        let room = |x| x - left - LABEL_X;
        let badge = if self.preview { self.count } else { POINT_SLOT };
        if badge > 0. && room(cursor) >= badge {
            row.badge_end = Some(cursor - 4.);
            cursor -= badge;
        }
        if self.wave && room(cursor) >= WAVE_SLOT + 30. {
            row.wave_end = Some(cursor - 4.);
            cursor -= WAVE_SLOT;
        }
        row.title_end = cursor - 6.;
        row
    }
}
