//! 使用隐藏窗口和固定时钟验证与生产路径相同的合成过程。绝不显示、激活、录屏或访问真实应用。
use super::*;
use crate::{
    fly_island::IslandPanel,
    flyout::FlyEv,
    island::{
        api::{Activity, Page},
        media,
        motion::with_time,
        preview::sample_artwork,
        settings::Settings,
        shared::Overlay,
        state::{self, Opening, View},
        strip::{Space, Strip, Summary},
    },
    menubar::MenuBar,
};
use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};
mod cadence;
mod lifecycle;
mod preview;

fn at(t: Instant, ms: u64) -> Instant {
    t + Duration::from_millis(ms)
}

fn view_for(page: Page, art: &Arc<Pixmap>, material: u8) -> Rc<RefCell<View>> {
    let mut v = View::new(page, Opening::Manual, false);
    v.options = serde_json::json!({"enabled":true,"music":true,"lyrics":false,"music_cover":true,
        "look":"dark","panel_material":material,"tint":0});
    v.tools = state::tool_order(&v.options);
    if page == Page::Music {
        v.rows = media::sample_rows(art.clone(), &v.options);
    }
    Rc::new(RefCell::new(v))
}

fn opening(view: Rc<RefCell<View>>, dpi: f32, anchor: Anchor, before: Option<&mut Retiring>) -> Flyout {
    let panel = IslandPanel::new(view);
    let mut window = Flyout::prepare_island(
        Extra::Island,
        Box::new(panel),
        anchor.center.round() as i32,
        (30. * dpi).round() as i32,
        dpi as f64,
        Some((anchor, Mask::default())),
        before,
    );
    window.start_island_animation(motion::now());
    assert!(!unsafe { IsWindowVisible(window.hwnd).as_bool() });
    assert!(window.island_ready());
    window
}

struct Bar {
    strip: Strip,
    base: Pixmap,
    space: Space,
    summary: Summary,
    dpi: f32,
}
impl Bar {
    fn new(width: f32, dpi: f32, image: &Arc<Pixmap>) -> Self {
        let (base, space) = MenuBar::motion_background(width as f64, dpi as f64);
        let mut prefs = Settings::default();
        prefs.values = serde_json::json!({"look":"dark","panel_material":3});
        let mut summary = state::summarize(
            &prefs,
            &[Activity::new(Page::Music, 20, "海边散步  ·  示例艺人", 1)],
            false,
        );
        summary.track_key = 7;
        summary.track_title = Some("海边散步".into());
        summary.cover = Some(image.clone());
        let mut bar = Self {
            base,
            space,
            dpi,
            summary,
            strip: Strip::default(),
        };
        bar.update(false, Mask::default());
        bar.pixels();
        bar
    }
    fn update(&mut self, open: bool, mask: Mask) {
        self.summary.open = open;
        self.summary.music_open = open;
        self.strip.update(Some(self.summary.clone()));
        self.strip.set_handoff(mask);
        self.strip.prepare(&self.base, self.space, self.dpi, false, false);
    }
    fn anchor(&self) -> Anchor {
        let s = self.strip.visual_span().expect("the menu has room");
        Anchor {
            center: s.center * self.dpi,
            width: s.width * self.dpi,
        }
    }
    fn pixels(&mut self) -> Pixmap {
        let mut bar = self.base.clone();
        self.strip.paint(&mut bar.as_mut()).expect("island is visible");
        bar
    }
}

#[test]
fn real_layout_shares_only_one_cover_then_releases_both_endpoints() {
    let t = Instant::now();
    let art = sample_artwork();
    let mut bar = with_time(t, || Bar::new(1560., 1., &art));
    let start = at(t, 600);
    let mut player = with_time(start, || {
        bar.pixels();
        opening(view_for(Page::Music, &art, 0), 1., bar.anchor(), None)
    });
    let handle = player.hwnd;
    let source = bar.strip.music_anchor().expect("strip endpoint");
    let target = player.island_endpoint().expect("player endpoint");
    assert_eq!(source.key, target.key);
    let mut overlay = Overlay::default();
    let mask = overlay.prepare_offscreen(source, target);
    assert_eq!(
        mask,
        Mask {
            cover: true,
            title: true
        }
    );
    with_time(start, || {
        player.island_mask(mask);
        bar.update(true, mask);
    });
    let mut image = Pixmap::new(1560, 640).unwrap();
    let mut peak = 0f32;
    let mut surface = None;
    for ms in [16, 70, 95, 120, 145, 180, 220, 290, 350, 410, 475] {
        let sample = at(start, ms);
        with_time(sample, || {
            bar.pixels();
            player.anim_tick();
            let fx = player.island_fx.as_ref().unwrap();
            assert!(fx.frame.alpha >= 0.0 && fx.frame.alpha <= 1.0);
            assert!(fx.frame.radius <= fx.frame.height * 0.5);
            peak = peak.max(fx.frame.width / fx.width.target());
            let ptr = fx.foreground.as_ref().unwrap().data().as_ptr();
            assert_eq!(
                *surface.get_or_insert(ptr),
                ptr,
                "the opening must reuse its text surface"
            );
            image.data_mut().fill(0);
            assert!(overlay.paint_at(&mut image.as_mut(), player.island_progress(sample), (0, 0)));
            assert!(image.data().chunks_exact(4).any(|c| c[3] > 220));
            assert!(!unsafe { IsWindowVisible(handle).as_bool() });
        });
    }
    assert!(peak > 1.005 && peak <= 1.023);
    with_time(at(start, 480), || {
        player.island_mask(Mask::default());
        bar.strip.set_handoff(Mask::default());
        overlay.clear();
        assert!(player.island_endpoint().is_some());
        assert!(bar.strip.music_anchor().is_some());
        assert!(player.island_zone().is_some());
        assert!(
            !player.animating(),
            "resting surface should not request another frame"
        );
    });
    let close = at(start, 600);
    let mut exit = with_time(close, || player.retire_island(close, true).unwrap());
    assert!(exit.tick(at(close, 90)));
    assert!(!exit.tick(at(close, 330)));
    drop(exit);
    assert!(!unsafe { IsWindow(handle).as_bool() });
}

#[test]
fn close_and_immediate_reopen_keep_the_velocity_and_disarm_the_old_window() {
    let t = Instant::now();
    let cover = sample_artwork();
    let anchor = Anchor {
        center: 600.,
        width: 173.,
    };
    for split in [102u64, 205, 307] {
        let start = at(t, split * 10);
        let view = view_for(Page::Music, &cover, 0);
        let mut window = with_time(start, || opening(view.clone(), 1., anchor, None));
        let turn = at(start, split);
        with_time(turn, || window.anim_tick());
        let initial = window.island_fx.as_ref().unwrap().reveal.sample(turn);
        let old = window.hwnd;
        let mut exit = with_time(turn, || window.retire_island(turn, true).unwrap());
        assert_eq!(exit.visual.reveal.sample(turn), initial);
        assert_ne!(
            unsafe { GetWindowLongW(old, GWL_EXSTYLE) } & WS_EX_TRANSPARENT.0 as i32,
            0
        );
        let reverse = at(turn, 43);
        assert!(exit.tick(reverse));
        let current = exit.visual.reveal.sample(reverse);
        let background = exit.plate.as_ref().unwrap().data().as_ptr();
        let mut reopened = with_time(reverse, || opening(view, 1., anchor, Some(&mut exit)));
        assert_eq!(
            reopened.island_fx.as_ref().unwrap().reveal.sample(reverse),
            current
        );
        assert_eq!(
            reopened.glass.as_ref().unwrap().data().as_ptr(),
            background,
            "reversal must not replace finished glass with a solid blank"
        );
        assert_ne!(old, reopened.hwnd);
        drop(exit);
        assert!(!unsafe { IsWindow(old).as_bool() });
        with_time(at(reverse, 480), || reopened.anim_tick());
        assert!(!reopened.animating());
        assert!(unsafe { IsWindow(reopened.hwnd).as_bool() });
        reopened.close();
    }
}

#[test]
fn pending_resizes_reuse_only_the_unlettered_plate_and_corners_change_smoothly() {
    let t = Instant::now();
    let anchor = Anchor {
        center: 560.,
        width: 144.,
    };
    let v = view_for(Page::Music, &sample_artwork(), 0);
    let mut w = with_time(t, || opening(v.clone(), 1., anchor, None));
    with_time(at(t, 500), || w.anim_tick());
    let plate = w.glass.as_ref().unwrap().data().as_ptr();
    let old_h = w.glass.as_ref().unwrap().height();
    let old_radius = w.island_fx.as_ref().unwrap().frame.radius;
    v.borrow_mut().rows.truncate(1);
    v.borrow_mut().options["panel_material"] = 2.into();
    with_time(at(t, 550), || w.refresh_island(560, 30, 1., None, true));
    let fx = w.island_fx.as_ref().unwrap();
    assert_ne!(fx.foreground.as_ref().unwrap().height(), old_h);
    assert_eq!(fx.frame.radius, old_radius);
    assert_eq!(fx.frame.source_radius, old_radius);
    assert_eq!(w.glass.as_ref().unwrap().data().as_ptr(), plate);
    with_time(at(t, 596), || w.anim_tick());
    let mid = w.island_fx.as_ref().unwrap().frame.radius;
    assert!(mid > old_radius && mid < GLASS_R);
    with_time(at(t, 1020), || w.anim_tick());
    assert_eq!(w.island_fx.as_ref().unwrap().frame.radius, GLASS_R);
    assert!(!w.animating());
    w.close();
}

#[test]
fn fading_rows_have_the_same_mouse_and_accessibility_threshold_as_the_compositor() {
    let f = Frame {
        x: 13.,
        y: 13.,
        width: 204.,
        height: 120.,
        margin: 13.,
        radius: 18.,
        source_radius: 18.,
        alpha: 1.,
        body_alpha: 0.8,
        bottom_fade: 45.,
        ..Frame::default()
    };
    let glass = Pixmap::new(230, 146).unwrap();
    let mut body = glass.clone();
    body.fill(Color::WHITE);
    let mut pixels = glass.clone();
    assert!(composite::paint(
        &mut pixels.as_mut(),
        &glass,
        None,
        Some(&body),
        f
    ));
    let area = f.control_bounds((-26, 100)).unwrap();
    for y in 20..133 {
        let gain = pixels.data()[(y * 230 + 100) * 4 + 3];
        assert_eq!(f.contains(100., y as f32), gain >= 102, "row {y}");
        assert_eq!(y as i32 + 100 < area.bottom, gain >= 102);
    }
    assert!(!f.contains(100., 131.));
    let settled = Frame {
        height: 174.,
        body_alpha: 1.,
        bottom_fade: 0.,
        ..f
    };
    assert!(settled.contains(100., 131.));
    assert!(!settled.contains(13., 90.));
    assert!(!settled.contains(16., 16.));
}

#[test]
fn reduced_motion_and_hidden_or_cropped_tracks_have_no_moving_copy() {
    let art = sample_artwork();
    let anchor = Anchor {
        center: 500.,
        width: 110.,
    };
    let v = view_for(Page::Music, &art, 0);
    v.borrow_mut().options["motion_off"] = true.into();
    let window = opening(v.clone(), 1., anchor, None);
    assert!(!window.animating());
    assert!(window.island_endpoint().is_none());
    let h = window.hwnd;
    assert!(window.retire_island(motion::now(), true).is_none());
    assert!(!unsafe { IsWindow(h).as_bool() });
    v.borrow_mut().options["motion_off"] = false.into();
    let mut w = opening(v, 1., anchor, None);
    assert!(w.island_endpoint().is_some());
    w.scroll = 260.;
    assert!(w.island_endpoint().is_none());
    w.close();
}

#[test]
fn a_lost_mouse_capture_never_arms_the_next_control() {
    let art = sample_artwork();
    let t = Instant::now();
    let view = view_for(Page::Music, &art, 0);
    let mut w = with_time(t, || {
        opening(
            view.clone(),
            1.,
            Anchor {
                center: 640.,
                width: 138.,
            },
            None,
        )
    });
    with_time(at(t, 700), || {
        w.anim_tick();
        let spot = *w.spots.first().unwrap();
        let (s, x, y) = w.view;
        let (px, py) = (
            ((x + spot.x + spot.w / 2.) * s) as i32,
            ((y + spot.y + spot.h / 2.) * s) as i32,
        );
        let _ = w.handle(FlyEv::Down(px, py));
        assert_eq!(w.press, Some(spot.id));
        let _ = w.handle(FlyEv::CancelPointer);
        assert!(w.press.is_none());
        let _ = w.handle(FlyEv::Up(px, py));
        assert!(view.borrow().intent.is_none());
    });
    w.close();
}

#[test]
fn a_private_page_can_only_keep_its_unscrolled_toolbar_while_closing() {
    let anchor = Anchor {
        center: 620.,
        width: 175.,
    };
    for scroll in [0., 44.] {
        let v = view_for(Page::Approvals, &sample_artwork(), 0);
        v.borrow_mut().rows = (0..50)
            .map(|_| crate::island::api::Row::text("Synthetic request details"))
            .collect();
        let t = Instant::now();
        let mut w = with_time(t, || opening(v, 1., anchor, None));
        with_time(at(t, 520), || w.refresh_island(620, 30, 1., Some(scroll), true));
        let pm = w.island_fx.as_ref().unwrap().foreground.as_ref().unwrap();
        let first_private = ((MARGIN + w.content.padding().1 + crate::fly_island::PUBLIC_HEADER_HEIGHT)
            * w.dpi)
            .floor() as usize;
        let offset = first_private * pm.width() as usize * 4;
        assert!(pm.data()[offset..].iter().any(|&c| c != 0));
        let exit = w.retire_island(at(t, 550), false).unwrap();
        if scroll > 0. {
            assert!(exit.visual.foreground.is_none());
        } else {
            let bytes = exit.visual.foreground.as_ref().unwrap().data();
            assert!(bytes[..offset].iter().any(|&c| c != 0));
            assert!(bytes[offset..].iter().all(|&c| c == 0));
        }
    }
}

#[test]
fn preparing_shared_art_avoids_two_player_paints_and_can_fall_back_before_showing() {
    let start = Instant::now();
    let view = view_for(Page::Music, &sample_artwork(), 0);
    let anchor = Anchor {
        center: 620.,
        width: 158.,
    };
    let mask = Mask {
        cover: true,
        title: true,
    };
    let mut window = with_time(start, || {
        Flyout::prepare_island(
            Extra::Island,
            Box::new(IslandPanel::new(view)),
            620,
            30,
            1.,
            Some((anchor, mask)),
            None,
        )
    });
    let hero = window.island_endpoint().unwrap();
    assert!(hero.cover.is_some() && hero.title.is_some());
    let pixels = |w: &Flyout| w.island_fx.as_ref().unwrap().foreground.as_ref().unwrap().clone();
    let before = pixels(&window);
    with_time(at(start, 4), || window.island_mask(mask));
    assert!(window.island_sampled(start));
    with_time(at(start, 6), || window.island_mask(Mask::default()));
    assert!(window.island_sampled(at(start, 6)));
    assert!(pixels(&window).data() != before.data());
    assert!(!unsafe { IsWindowVisible(window.hwnd).as_bool() });
    window.close();
}
