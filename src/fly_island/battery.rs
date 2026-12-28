//! 电量和供电使用同一时间轴。只连接相邻有效采样，断电、休眠和关闭记录期间不补造数据。
use super::{center_text, fade, IslandPanel, Key, Page, Prop, Role, Ui};
use crate::i18n::t;

type Sample = (u16, u8, bool);
const WINDOW: u16 = 24 * 60;
const MAX_GAP: u16 = 10;

fn plot_points(samples: &[Sample], w: f32, h: f32) -> Vec<(f32, f32, bool, bool)> {
    let mut prior = None;
    let mut points = Vec::with_capacity(samples.len());
    for &(age, level, ac) in samples {
        if age > WINDOW || level > 100 {
            prior = None;
            continue;
        }
        let joined = prior.is_some_and(|old: u16| old >= age && old - age <= MAX_GAP);
        points.push((
            w * (WINDOW - age) as f32 / WINDOW as f32,
            h * (100 - level) as f32 / 100.,
            ac,
            joined,
        ));
        prior = Some(age);
    }
    points
}

impl IslandPanel {
    pub(super) fn battery_history(&mut self, ui: &mut Ui, samples: &[Sample], y: f32) -> f32 {
        let theme = self.theme;
        let w = ui.w;
        let left = 16.;
        let width = (w - 68.).max(12.);
        let top = y + 43.;
        let height = 84.;
        let h = 158.;
        let title = t("Past 24 hours");
        let power = |ac| {
            if ac {
                t("External power")
            } else {
                t("Battery power")
            }
        };
        let color = |ac| theme.icon(if ac { Page::Tasks } else { Page::Devices });
        let current = samples
            .iter()
            .rev()
            .find(|(age, level, _)| *age <= WINDOW && *level <= 100);
        let label = if let Some(&(_, level, ac)) = current {
            let mut values = samples
                .iter()
                .filter(|(a, v, _)| *a <= WINDOW && *v <= 100)
                .map(|s| s.1);
            let (lo, hi) = values
                .by_ref()
                .fold((100, 0), |(lo, hi), v| (lo.min(v), hi.max(v)));
            format!(
                "{title} · {lo}% – {hi}% · {} {level}% · {}",
                t("Latest sample"),
                power(ac)
            )
        } else {
            format!("{title} · {}", t("No samples yet"))
        };
        self.descriptions.push((y, h, label));
        // Only draw attention to a newly reported sample. Never interpolate across a sleep gap
        // or invent an intermediate charge level between the measurements.
        let signal = current.map(|&(_, level, ac)| {
            self.motion.value(
                Key::new(Role::History, (level, ac, samples.len())),
                Prop::Change,
                1.,
                0.,
                240.,
            )
        });
        if !ui.intersects_y(y, h) {
            return y + h + 8.;
        }
        ui.fill(0., y, w, h, 12., theme.shade(13));
        let mut right = w - 12.;
        for ac in [true, false] {
            let name = power(ac);
            let len = ui.text_w(name, 11.5, 500).min(w * 0.27);
            let x = right - len;
            if ac {
                ui.fill(x - 13., y + 16., 7., 7., 1., color(ac));
            } else {
                ui.circle(x - 9.5, y + 19.5, 3.6, color(ac));
            }
            ui.text_mid(x, y + 19.5, name, 11.5, 500, theme.secondary, len + 1.);
            right = x - 26.;
        }
        ui.text_mid(
            left,
            y + 19.,
            title,
            13.,
            600,
            theme.foreground,
            (right - left).max(45.),
        );
        for (n, level) in ["100%", "50%", "0%"].into_iter().enumerate() {
            let sy = top + height * n as f32 * 0.5;
            ui.line(left, sy, left + width, sy, 0.8, theme.shade(36));
            ui.text_mid(left + width + 7., sy, level, 10.5, 500, theme.secondary, 40.);
        }
        for (i, caption) in ["−24 h", "−18 h", "−12 h", "−6 h", t("Now")]
            .into_iter()
            .enumerate()
        {
            let cx = left + width * i as f32 * 0.25;
            center_text(
                ui,
                cx.max(25.),
                y + 142.,
                caption,
                10.5,
                500,
                theme.secondary,
                48.,
            );
        }
        let points = plot_points(samples, width, height);
        if points.is_empty() {
            center_text(
                ui,
                w / 2.,
                top + height * 0.5,
                t("No samples yet"),
                12.,
                500,
                theme.foreground,
                w - 60.,
            );
        }
        for (i, &(x, dy, ac, joined)) in points.iter().enumerate() {
            if joined {
                let (last, old_y, old_ac, _) = points[i - 1];
                ui.line(
                    left + last,
                    top + old_y,
                    left + x,
                    top + dy,
                    if old_ac { 2.7 } else { 1.8 },
                    color(old_ac),
                );
            }
            if !joined || points.get(i + 1).is_none_or(|p| !p.3 || p.2 != ac) {
                if ac {
                    ui.fill(left + x - 2.4, top + dy - 2.4, 4.8, 4.8, 1., color(true));
                } else {
                    ui.circle(left + x, top + dy, 2.4, color(false));
                }
            }
        }
        if let (Some(&(x, dy, ac, _)), Some(p)) = (points.last(), signal) {
            if p < 1. {
                let r = 4. + p * 7.;
                ui.outline(
                    left + x - r,
                    top + dy - r,
                    r * 2.,
                    r * 2.,
                    r,
                    1.4,
                    fade(color(ac), 1. - p),
                );
            }
        }
        y + h + 8.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sampled_curve_never_connects_gaps_or_impossible_values() {
        let data = [
            (1441, 44, false),
            (1440, 100, true),
            (1435, 99, false),
            (30, 50, false),
            (25, 255, false),
            (20, 20, false),
            (10, 10, true),
            (0, 0, false),
        ];
        let p = plot_points(&data, 288., 100.);
        assert_eq!(p.len(), 6);
        assert_eq!(p[0], (0., 0., true, false));
        assert_eq!(p[1], (1., 1., false, true));
        assert!(!p[2].3 && !p[3].3);
        assert!(p[4].3);
        assert_eq!(p[5], (288., 100., false, true));
    }
}
