//! 主循环独占跨窗口交接。临时图层没有操作目标，顶栏和面板仍分别处理自己的输入。
use super::{
    api::Page,
    metrics::{self, Lane},
    motion, settings,
    shared::{Hero, Mask, Overlay},
    strip::Summary,
    theme, tools, Event,
};
use crate::{
    flyout::{
        self,
        island_fx::{Anchor, Retiring},
        Content, FlyEv, Flyout,
    },
    menubar::Extra,
    App, Ev,
};
use std::time::Instant;
use windows::{
    core::w,
    Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{GetPropW, IsIconic},
    },
};

#[derive(Default)]
pub(crate) struct Presentation {
    retiring: [Option<Retiring>; 2],
    previous_page: Option<ClosingPage>,
    moving: Overlay,
    mask: Mask,
    source: Option<Hero>,
    window: Option<(i32, i32, f32)>,
    destination: Option<Hero>,
    visible_sources: u64,
}

/// 只保存反向开合需要的路由身份。新提醒接管胶囊后，点击应进入眼前的活动。
#[derive(Clone, Copy)]
struct ClosingPage {
    page: Page,
    entry: Page,
    primary: Option<Page>,
}

impl ClosingPage {
    fn reopen(self, entry: Page, primary: Option<Page>) -> Page {
        if matches!(self.page, Page::Home | Page::Music)
            && entry != Page::Approvals
            && entry == self.entry
            && primary == self.primary
        {
            self.page
        } else {
            entry
        }
    }
}

/// 比较实际画面，不能只看胶囊中心。待处理角标变化也会移动同一曲目的左边界。
/// 按压只会让顶栏两侧各缩进 1.35 DIP，色调随光照变化，目标面板没有这两个偏差。
fn same_endpoint(old: &Hero, current: &Hero, mask: Mask, strip_dpi: Option<f32>) -> bool {
    let near = |a: f32, b: f32| (a - b).abs() < 0.6;
    let same_x = |a: f32, b: f32| (a - b).abs() <= strip_dpi.map_or(0.6, |s| 1.35 * s + 1.);
    old.key != 0
        && old.key == current.key
        && (!mask.cover
            || old
                .cover
                .as_ref()
                .zip(current.cover.as_ref())
                .is_some_and(|(a, b)| {
                    same_x(a.x, b.x)
                        && near(a.y, b.y)
                        && near(a.side, b.side)
                        && near(a.radius, b.radius)
                        && std::sync::Arc::ptr_eq(&a.image, &b.image)
                }))
        && (!mask.title
            || old
                .title
                .as_ref()
                .zip(current.title.as_ref())
                .is_some_and(|(a, b)| {
                    same_x(a.x, b.x)
                        && near(a.cy, b.cy)
                        && near(a.px, b.px)
                        && near(a.width, b.width)
                        && a.text == b.text
                        && (strip_dpi.is_some() || a.ink == b.ink)
                }))
}

impl Presentation {
    /// 只记上一次提交的可见来源，不复制账号、标题或任何正文。向导草稿不进入这里。
    pub(super) fn sources_revoked(&mut self, values: &serde_json::Value) -> bool {
        const SOURCES: &[&str] = &[
            "enabled",
            "music",
            "lyrics",
            "music_cover",
            "media_browser",
            "agents",
            "approvals",
            "ai_usage",
            "notifications",
            "notice_connected",
            "history",
            "messages",
            "notice_qq",
            "notice_telegram",
            "wechat",
            "wecom",
            "feishu",
            "dingtalk",
            "clipboard",
            "clipboard_rich",
            "mail",
            "mail_preview",
            "devices",
            "system_ble_battery",
            "translate",
            "weather",
        ];
        // AI 项目名在已有版本中默认显示，普通的数据来源则默认关闭。
        let titles = values["agent_titles"].as_bool().unwrap_or(true);
        let next = SOURCES.iter().fold(u64::from(titles), |mask, key| {
            (mask << 1) | u64::from(settings::flag(values, key))
        });
        let previous = std::mem::replace(&mut self.visible_sources, next);
        previous & !next != 0
    }

    pub(crate) fn awake(&self) -> bool {
        self.retiring.iter().any(Option::is_some) || self.moving.active()
    }

    fn forget(&mut self) {
        self.moving.clear();
        self.mask = Mask::default();
        self.source = None;
        self.window = None;
        self.destination = None;
    }

    fn same_source(&self, current: &Hero, dpi: f32) -> bool {
        self.source
            .as_ref()
            .is_some_and(|old| same_endpoint(old, current, self.mask, Some(dpi)))
    }
    fn may_continue(&self, summary: Option<&Summary>) -> bool {
        self.source.as_ref().zip(summary).is_some_and(|(src, s)| {
            s.track_key != 0
                && s.track_key == src.key
                && s.primary.as_ref().is_some_and(|item| item.page == Page::Music)
                && (!self.mask.title
                    || src
                        .title
                        .as_ref()
                        .is_some_and(|title| s.track_title.as_ref() == Some(&title.text)))
                && (!self.mask.cover
                    || src
                        .cover
                        .as_ref()
                        .zip(s.cover.as_ref())
                        .is_some_and(|(art, image)| std::sync::Arc::ptr_eq(&art.image, image)))
                && !s.reduce_motion
                && !s.contrast
        })
    }
}

impl App {
    fn release_hero(&mut self) {
        if !self.island.presentation.mask.any() && !self.island.presentation.moving.active() {
            return;
        }
        if let Some(f) = self.fly.as_mut().filter(|f| f.kind == Extra::Island) {
            f.island_mask(Mask::default());
        }
        if let Some(bar) = self.bar.as_mut() {
            bar.island_handoff(Mask::default());
        }
        self.island.presentation.forget();
    }

    pub(crate) fn cancel_island_transitions(&mut self) {
        self.release_hero();
        self.island.presentation.retiring = [None, None];
        self.island.presentation.previous_page = None;
    }

    pub(crate) fn check_island_transition(&mut self, summary: Option<&Summary>) {
        if self.bar_away
            || !flyout::motion()
            || theme::high_contrast()
            || settings::flag(&self.island.settings.values, "motion_off")
        {
            self.cancel_island_transitions();
            return;
        }
        let state = &self.island.presentation;
        if state.mask.any()
            && (!state.may_continue(summary) || self.island.page(false).is_some_and(|p| p != Page::Music))
        {
            self.release_hero();
        }
    }

    /// 关闭途中再次点击原胶囊，沿当前轨迹重开。新的真实审批始终优先。
    pub(super) fn reopen_target(&self) -> Page {
        let target = self.island.entry_page();
        if self.island.presentation.retiring[0].is_none() {
            return target;
        }
        self.island.presentation.previous_page.map_or(target, |last| {
            last.reopen(target, self.island.activities.first().map(|a| a.page))
        })
    }

    fn attach_hero(&mut self, f: &mut Flyout, page: Page, progress: f32) {
        let pair = if page == Page::Music && self.island.enabled() && !self.bar_away && f.island_ready() {
            self.bar
                .as_ref()
                .and_then(|b| b.island_music())
                .zip(f.island_endpoint())
        } else {
            None
        };
        let Some((source, target)) = pair else {
            self.release_hero();
            f.island_mask(Mask::default());
            return;
        };
        let state = &mut self.island.presentation;
        let same = state.moving.active()
            && self
                .bar
                .as_ref()
                .is_some_and(|b| state.same_source(&source, b.dpi() as f32))
            && state.window == Some(f.island_geometry())
            && state
                .destination
                .as_ref()
                .is_some_and(|old| same_endpoint(old, &target, state.mask, None));
        if state.moving.active() && !same {
            // 反向时任一端已被替换，就地交还绘制，不能从新位置追接旧轨迹。
            self.release_hero();
            f.island_mask(Mask::default());
            return;
        }
        if !same {
            state.source = Some(source.clone());
            state.window = Some(f.island_geometry());
            state.destination = Some(target.clone());
            state.mask = state.moving.prepare(source, target);
        } else {
            metrics::begin(Lane::Shared);
        }
        // 准备或首次提交失败时，两端都继续用原本的绘制，不能留下透明占位。
        if !state.mask.any() || !state.moving.show(progress) || same && !state.moving.front() {
            state.forget();
        }
        let mask = state.mask;
        if self.bar.as_mut().is_none_or(|bar| !bar.island_handoff(mask)) {
            self.release_hero();
            f.island_mask(Mask::default());
            return;
        }
        f.island_mask(mask);
        if !f.island_ready() {
            self.release_hero();
            f.island_mask(Mask::default());
        }
    }

    pub(super) fn present_island(
        &mut self,
        kind: Extra,
        panel: Box<dyn Content>,
        page: Page,
        center: i32,
        top: i32,
        dpi: f64,
    ) -> Option<Flyout> {
        let extra = kind == Extra::IslandWindow;
        let mut old = self.island.presentation.retiring[extra as usize].take();
        let source = if extra {
            None
        } else {
            self.island.presentation.previous_page = None;
            let anchor = self
                .bar
                .as_ref()
                .and_then(|b| b.island_anchor())
                .unwrap_or(Anchor {
                    center: center as f32,
                    width: 46. * dpi as f32,
                });
            let mut mask = Mask::default();
            if page == Page::Music
                && self.island.enabled()
                && !self.bar_away
                && flyout::motion()
                && panel.motion()
                && !theme::high_contrast()
            {
                if let Some(visible) = self.bar.as_ref().and_then(|b| b.island_music()) {
                    mask = Mask {
                        cover: visible.cover.is_some(),
                        title: visible.title.is_some(),
                    };
                }
            }
            Some((anchor, mask))
        };
        let at = motion::now();
        let mut prepared = motion::with_time(at, || {
            Flyout::prepare_island(kind, panel, center, top, dpi, source, old.as_mut())
        });
        if !prepared.island_ready() {
            prepared.close();
            if !extra {
                self.release_hero();
            }
            return None;
        }
        // 反向重开时，先在隐藏的目标窗口扣掉移动中的图文，避免出现一帧重复封面。
        if !extra {
            motion::with_time(at, || {
                let p = prepared.island_progress(at);
                if prepared.island_moving() {
                    self.attach_hero(&mut prepared, page, p)
                } else {
                    self.release_hero();
                    prepared.island_mask(Mask::default());
                }
            });
        }
        if !prepared.island_ready() {
            prepared.close();
            if !extra {
                self.release_hero();
            }
            return None;
        }
        #[cfg(not(test))]
        prepared.show_prepared();
        if !extra && self.island.presentation.moving.active() && !self.island.presentation.moving.front() {
            self.release_hero();
            prepared.island_mask(Mask::default());
        }
        drop(old);
        prepared.start_island_animation(motion::now());
        Some(prepared)
    }

    pub(super) fn retire_panel(&mut self, mut panel: Flyout, extra: bool) {
        let page = self.island.page(extra).unwrap_or(Page::Home);
        let at = motion::now();
        if self.island.exit.waiting
            || self.bar_away && !extra
            || !self.island.enabled() && !page.is_setting()
            || self.island.detaching
            || self.island.fullscreen && self.island.quiet()
        {
            if !extra {
                self.release_hero();
            }
            panel.close();
            return;
        }
        if !extra {
            self.island.presentation.previous_page = Some(ClosingPage {
                page,
                entry: self.island.entry_page(),
                primary: self.island.activities.first().map(|a| a.page),
            });
            let progress = panel.island_progress(at);
            motion::with_time(at, || self.attach_hero(&mut panel, page, progress));
        }
        // 撤权、剪贴板内容、审批命令和正文不作为退场动效的纹理保留。
        let keep = matches!(
            page,
            Page::Music
                | Page::Appearance
                | Page::Wizard
                | Page::Settings
                | Page::Focus
                | Page::Countdown
                | Page::Diagnostics
        ) || page == Page::Home && self.island.activities.is_empty();
        self.island.presentation.retiring[extra as usize] = panel.retire_island(at, keep);
        if !extra && self.island.presentation.retiring[0].is_none() {
            self.release_hero();
        }
    }

    /// 共享层不用自己的定时器。跟随所属面板的实际提交机会，避免两次独立限频产生逐帧错位。
    pub(crate) fn step_island(&mut self, frames: &mut crate::frame_pacing::Frames, at: Instant) {
        if self.island.page(false) == Some(Page::Approvals) {
            self.sync_approval_visibility();
        }
        let mut progress = None;
        let mut completed = false;
        for (i, slot) in self.island.presentation.retiring.iter_mut().enumerate() {
            let Some(exit) = slot else { continue };
            if !exit.frame_due(frames) {
                continue;
            }
            let p = exit.progress(at);
            let active = exit.tick(at);
            if i == 0 {
                progress = Some(p);
                completed = !active;
            }
            if !active {
                *slot = None;
            }
        }
        let Some(flight) = self
            .island
            .presentation
            .moving
            .active()
            .then_some(self.island.presentation.window)
        else {
            self.publish_shelf_zone(at);
            return;
        };
        if let Some(f) = self.fly.as_ref().filter(|f| f.kind == Extra::Island) {
            if !f.island_ready()
                || flight != Some(f.island_geometry())
                || unsafe { IsIconic(f.hwnd).as_bool() }
            {
                completed = true;
            } else if f.island_sampled(at) {
                progress = Some(f.island_progress(at));
                let state = &self.island.presentation;
                completed = !f.island_moving()
                    || state
                        .destination
                        .as_ref()
                        .zip(f.island_endpoint())
                        .is_none_or(|(old, current)| !same_endpoint(old, &current, state.mask, None));
            } else if !f.animating() {
                completed = true;
            }
        } else if self.island.presentation.retiring[0].is_none() {
            completed = true;
        }
        let state = &self.island.presentation;
        completed |= self.bar.as_ref().is_none_or(|bar| {
            bar.island_music()
                .is_none_or(|now| !state.same_source(&now, bar.dpi() as f32))
        });
        if completed || progress.is_some_and(|p| !self.island.presentation.moving.show(p)) {
            self.release_hero();
        }
        self.publish_shelf_zone(at);
    }

    fn publish_shelf_zone(&self, at: Instant) {
        if self.island.page(false) == Some(Page::Shelf) {
            if let Some(f) = self
                .fly
                .as_ref()
                .filter(|f| f.kind == Extra::Island && f.island_sampled(at))
            {
                let enabled =
                    self.island.enabled() && !settings::flag(&self.island.settings.values, "tools_shelf_off");
                tools::drop_zone(f.hwnd, f.island_zone().filter(|_| enabled));
            }
        }
    }
}

/// 只给灵动岛输入计时，其他应用和控件的数据都不会进入采样。
pub(crate) fn input_lane(ev: &Ev) -> Option<Lane> {
    if crate::frame_stats::now_us() == 0 {
        return None;
    }
    match ev {
        Ev::Island(Event::Activate(_) | Event::Cycle(_) | Event::Settings | Event::Hotkey(..)) => {
            Some(Lane::Panel)
        }
        Ev::Fly(
            id,
            FlyEv::Down(..) | FlyEv::Up(..) | FlyEv::RightUp(..) | FlyEv::Wheel(_) | FlyEv::Key(_),
        ) => match unsafe { GetPropW(HWND(*id as _), w!("MacDockIsland")) }.0 as usize {
            1 => Some(Lane::Panel),
            2 => Some(Lane::Detached),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::island::shared::{Cover, Title};
    use std::sync::Arc;
    use tiny_skia::Pixmap;

    const BOTH: Mask = Mask {
        cover: true,
        title: true,
    };
    fn endpoint() -> Hero {
        Hero {
            key: 9,
            cover: Some(Cover {
                image: Arc::new(Pixmap::new(32, 32).unwrap()),
                x: -155.,
                y: 7.,
                side: 32.,
                radius: 7.,
            }),
            title: Some(Title {
                text: "Demo".into(),
                x: -116.,
                cy: 24.,
                width: 63.,
                px: 18.,
                ink: [233; 3],
            }),
        }
    }

    #[test]
    fn strip_inset_is_allowed_but_a_wider_centered_capsule_needs_a_new_origin() {
        let original = endpoint();
        for dpi in [1., 1.25, 1.5, 2.] {
            let mut pressed = original.transform(1., 1.35 * dpi, 0.);
            pressed.title.as_mut().unwrap().ink = [228; 3];
            assert!(same_endpoint(&original, &pressed, BOTH, Some(dpi)));
            assert!(!same_endpoint(&original, &pressed, BOTH, None));
            let wider = original.transform(1., -12. * dpi, 0.);
            assert!(!same_endpoint(&original, &wider, BOTH, Some(dpi)));
        }
    }

    #[test]
    fn shared_tracks_stop_when_art_changes_a_label_is_clipped_or_the_panel_scrolls() {
        let original = endpoint();
        let no_title = Hero {
            title: None,
            ..original.clone()
        };
        assert!(!same_endpoint(&original, &no_title, BOTH, Some(2.)));
        assert!(same_endpoint(
            &original,
            &no_title,
            Mask {
                cover: true,
                title: false
            },
            Some(2.)
        ));
        assert!(!same_endpoint(&original, &endpoint(), BOTH, Some(2.)));
        assert!(!same_endpoint(
            &original,
            &original.transform(1., 0., -1.),
            BOTH,
            None
        ));
        let other = Hero {
            key: 10,
            ..original.clone()
        };
        assert!(!same_endpoint(&original, &other, BOTH, Some(2.)));
    }

    #[test]
    fn a_new_banner_or_primary_activity_owns_the_click_even_during_a_music_exit() {
        let last = ClosingPage {
            page: Page::Music,
            entry: Page::Home,
            primary: Some(Page::Music),
        };
        assert_eq!(last.reopen(Page::Home, Some(Page::Music)), Page::Music);
        assert_eq!(last.reopen(Page::Home, Some(Page::Agents)), Page::Home);
        assert_eq!(last.reopen(Page::Devices, Some(Page::Music)), Page::Devices);
        assert_eq!(
            last.reopen(Page::Notifications, Some(Page::Notifications)),
            Page::Notifications
        );
        assert_eq!(
            last.reopen(Page::Approvals, Some(Page::Approvals)),
            Page::Approvals
        );
    }

    #[test]
    fn reducing_visible_sources_invalidates_the_last_frame_even_for_the_same_track() {
        let mut p = Presentation::default();
        let mut values = serde_json::json!({"enabled":true,"lyrics":true,"music":true,"mail_preview":true});
        assert!(!p.sources_revoked(&values));
        values["tint"] = 3.into();
        assert!(!p.sources_revoked(&values));
        for key in ["lyrics", "mail_preview", "agent_titles", "music", "enabled"] {
            values[key] = false.into();
            assert!(p.sources_revoked(&values), "{key}");
            assert!(!p.sources_revoked(&values));
        }
    }
}
