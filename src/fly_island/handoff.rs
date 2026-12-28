//! 只让工具名在紧凑菜单和详情页标题之间移动，图标在靠近详情页时出现。
//! The player handoff is independent. Its text and artwork are borrowed from the current model.
use super::{
    animation::{fade, mix, Motion},
    Page, Palette, Ui, MARGIN, PAD_Y, TOOL_TEXT_SIZE,
};
use crate::{
    i18n::t,
    island::{
        api::TrackCard,
        motion::{Spring, LAYOUT_MS},
        shared::{Cover, Hero, Mask, Title},
    },
};
use std::collections::HashMap;

pub(super) fn name(page: Page) -> &'static str {
    match page {
        Page::Weather => t("Weather"),
        Page::Quotas => t("Quotas"),
        Page::Countdown => t("Countdown"),
        Page::Storage => t("Storage"),
        Page::Topmost => t("Pin window"),
        Page::Music => t("Music"),
        _ => page.label(),
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Anchor {
    pub icon: (f32, f32),
    pub title: (f32, f32),
    pub width: f32,
    pub pane: f32,
}

impl Anchor {
    /// 以胶囊中心换算两页坐标。收窄的首帧仍保留旧画布，标题可暂时伸入菜单左侧内边距。
    fn in_pane(mut self, width: f32) -> Self {
        let dx = (width - self.pane) * 0.5;
        self.icon.0 += dx;
        self.title.0 += dx;
        self
    }
}

struct Flight {
    page: Page,
    grid: Anchor,
    header: Anchor,
    progress: Spring,
}

/// Reserve the two ends of the same spring for revealing the destination. During
/// travel there is only one caption, even when the tile uses an abbreviated name.
const LANDING: f32 = 0.18;

fn phase(value: f32, start: f32, end: f32) -> f32 {
    let t = ((value - start) / (end - start)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

#[derive(Clone, Copy)]
struct Pose {
    icon: (f32, f32),
    title: (f32, f32),
    label: &'static str,
    width: f32,
    progress: f32,
}

impl Flight {
    fn reveal(&self, progress: f32) -> f32 {
        let remaining = (self.progress.target() - progress).abs();
        1. - phase(remaining, 0.004, LANDING)
    }

    fn pose(&self, progress: f32, scroll: f32, width: f32) -> Pose {
        let p = phase(progress, LANDING, 1. - LANDING);
        let (a, b) = (self.grid.in_pane(width), self.header.in_pane(width));
        let icon = (mix(a.icon.0, b.icon.0, p), mix(a.icon.1, b.icon.1 + scroll, p));
        let title = (
            mix(a.title.0, b.title.0, p),
            mix(a.title.1, b.title.1 + scroll, p),
        );
        Pose {
            icon,
            title,
            label: if p < 0.47 {
                name(self.page)
            } else {
                self.page.label()
            },
            width: mix(a.width, b.width, p).min((width - title.0 - 3.).max(1.)),
            progress: p,
        }
    }
}

#[derive(Default)]
pub(super) struct Navigation {
    pub pending: Option<Page>,
    pub returning: Option<Page>,
    pub restore: Option<Page>,
    tiles: HashMap<Page, Anchor>,
    flight: Option<Flight>,
    header: Option<Anchor>,
    viewport: (f32, f32),
}

impl Navigation {
    pub fn begin(&mut self, motion: &Motion, page: Page, ui: &Ui) {
        self.viewport = ui.island_viewport();
        if !motion.enabled || motion.invalidate {
            self.flight = None;
            self.tiles.clear();
        }
        let Some(previous) = motion.previous else { return };
        if self
            .flight
            .as_ref()
            .is_some_and(|f| !f.progress.running(motion.at))
        {
            self.flight = None;
        }
        if motion.entered && previous.page != page {
            let opening = previous.page == Page::Home && self.pending.take() == Some(page);
            if opening {
                self.returning = Some(page);
            }
            if page == Page::Home {
                self.restore = self.returning.take();
            }
            let closing = page == Page::Home && self.restore == Some(previous.page);
            let tool = if closing { previous.page } else { page };
            if (opening || closing) && motion.enabled && !motion.invalidate && motion.transitioning() {
                if self.flight.as_ref().is_none_or(|f| f.page != tool) {
                    self.flight = self.tiles.get(&tool).copied().map(|grid| Flight {
                        page: tool,
                        grid,
                        header: self.header.unwrap_or(grid),
                        progress: Spring::new(if opening { 0. } else { 1. }),
                    });
                }
                if let Some(f) = &mut self.flight {
                    f.progress
                        .retarget(if opening { 1. } else { 0. }, LAYOUT_MS, false, motion.at);
                }
            } else {
                self.flight = None;
            }
        }
        if page == Page::Home {
            self.tiles.clear();
        }
    }

    pub fn header(&mut self, page: Page, point: Anchor) -> bool {
        self.header = Some(point);
        if let Some(f) = self
            .flight
            .as_mut()
            .filter(|f| f.page == page && f.progress.target() == 1.)
        {
            f.header = point;
            return true;
        }
        false
    }

    pub fn tile(&mut self, page: Page, point: Anchor) -> bool {
        let (top, bottom) = self.viewport;
        if point.title.1 + 8. >= top && point.icon.1 - 10. <= bottom {
            let mut relative = point;
            // The header starts at scroll zero. Carry the tile in visible content coordinates.
            let scroll = (top + MARGIN + PAD_Y).max(0.);
            relative.icon.1 -= scroll;
            relative.title.1 -= scroll;
            self.tiles.insert(page, relative);
        }
        if let Some(f) = self
            .flight
            .as_mut()
            .filter(|f| f.page == page && f.progress.target() == 0.)
        {
            f.grid = point;
            return true;
        }
        false
    }

    pub fn active(&self) -> bool {
        self.flight.is_some()
    }

    pub fn reveal(&self, motion: &Motion) -> f32 {
        self.flight
            .as_ref()
            .map_or(1., |f| f.reveal(f.progress.value(motion.at).clamp(0., 1.)))
    }

    /// Controls below the complete trajectory can appear immediately. Reserve the upper
    /// group until the label has arrived, then fade that whole group in together.
    pub fn clearance(&self, start: f32) -> f32 {
        let Some(f) = &self.flight else { return start };
        let bottom = f.grid.title.1 + 20.;
        if f.progress.target() == 1. && f.page == Page::Music {
            bottom.max(start + 139.)
        } else if f.progress.target() == 0. {
            bottom.max((self.viewport.0 + MARGIN + PAD_Y).max(0.) + 54.)
        } else {
            bottom
        }
    }

    pub fn deadline(&self) -> Option<std::time::Instant> {
        self.flight.as_ref()?.progress.end()
    }

    pub fn finish_menu(&mut self, visible: &[Page]) {
        if self.restore.take().is_some_and(|page| !visible.contains(&page)) {
            // 详情打开期间入口可能被移除，不能把标题交接到其它工具上。
            self.flight = None;
        }
    }

    pub fn paint(&self, ui: &mut Ui, motion: &Motion, theme: Palette) {
        let Some(f) = &self.flight else { return };
        let p = f.progress.value(motion.at).clamp(0., 1.);
        let top = if f.progress.target() == 0. {
            (ui.island_viewport().0 + MARGIN + PAD_Y).max(0.)
        } else {
            0.
        };
        let pose = f.pose(p, top, ui.w);
        let amount = pose.progress;
        ui.glyph(
            pose.icon.0,
            pose.icon.1,
            f.page.glyph(),
            18.,
            fade(
                theme.icon(f.page),
                phase(amount, 0.25, 0.9) * phase(pose.icon.0, 4., 10.),
            ),
        );
        ui.text_mid(
            pose.title.0,
            pose.title.1,
            pose.label,
            mix(TOOL_TEXT_SIZE, 16., amount),
            if amount < 0.5 { 500 } else { 600 },
            theme.foreground,
            pose.width,
        );
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct TrackPlacement {
    pub key: u64,
    pub y: f32,
    pub width: f32,
}

impl TrackPlacement {
    pub const LEFT: f32 = 134.;
    pub const SIDE: f32 = 106.;
    pub fn endpoint(self, card: &TrackCard, theme: Palette) -> Option<Hero> {
        if card.key == 0 || card.key != self.key {
            return None;
        }
        let (r, g, b, _) = theme.foreground;
        Some(Hero {
            key: card.key,
            cover: card.art.as_ref().map(|image| Cover {
                image: image.clone(),
                x: 12.,
                y: self.y + 12.,
                side: Self::SIDE,
                radius: 11.,
            }),
            title: (!card.title.trim().is_empty()).then(|| Title {
                text: card.title.clone(),
                x: Self::LEFT,
                cy: self.y + 29.,
                width: self.width,
                px: 17.,
                ink: [r, g, b],
            }),
        })
    }
}

#[derive(Default)]
pub(super) struct PlayerHandoff {
    pub placement: Option<TrackPlacement>,
    hidden: Option<(u64, Mask)>,
}

impl PlayerHandoff {
    pub fn apply(&mut self, key: Option<u64>, mask: Mask) {
        self.hidden = key.filter(|&key| key != 0 && mask.any()).map(|key| (key, mask));
    }
    pub fn mask(&mut self, p: TrackPlacement) -> Mask {
        self.placement = Some(p);
        if self.hidden.is_some_and(|(key, _)| key != p.key) {
            self.hidden = None;
        }
        self.hidden.map_or_else(Mask::default, |(_, mask)| mask)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_caption_clears_the_icon_and_lands_before_either_destination_appears() {
        for page in [Page::Music, Page::Translate, Page::Weather, Page::Quotas] {
            for (x, y) in [(6., 59.), (85., 59.), (162., 96.), (238., 207.)] {
                for entering in [true, false] {
                    let flight = Flight {
                        page,
                        grid: Anchor {
                            icon: (x - 18., y),
                            title: (x, y),
                            width: 65.,
                            pane: 304.,
                        },
                        header: Anchor {
                            icon: (49., 17.),
                            title: (67., 17.),
                            width: 254.,
                            pane: 464.,
                        },
                        progress: Spring::new(if entering { 1. } else { 0. }),
                    };
                    for i in 0..=100 {
                        let p = i as f32 / 100.;
                        let pane = if entering { 464. } else { 304. };
                        let pose = flight.pose(p, 0., pane);
                        let dx = pose.title.0 - pose.icon.0;
                        let dy = pose.title.1 - pose.icon.1;
                        assert!(dx >= 17.99 || dy >= 24.9, "caption collision at {p} on {page:?}");
                        assert!(pose.title.0 + super::super::INSET >= 0.);
                        assert!(pose.title.0 + pose.width <= pane);
                        // 同一进度下反向切换窗口尺寸，标题相对屏幕中心的位置应连续。
                        let other = if entering { 304. } else { 464. };
                        let reversed = flight.pose(p, 0., other);
                        let shift = (pose.title.0 - pane * 0.5) - (reversed.title.0 - other * 0.5);
                        assert!(shift.abs() < 0.01, "caption jumped by {shift} at {p}");
                        if i == 0 {
                            assert_eq!(pose.title.0, if entering { x + 80. } else { x });
                        }
                        if flight.reveal(p) > 0. {
                            assert_eq!(pose.progress, flight.progress.target());
                            assert_eq!(pose.label, if entering { page.label() } else { name(page) });
                        }
                    }
                }
            }
        }
    }
}
