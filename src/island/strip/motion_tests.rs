//! 离屏时间由测试显式推进。所有画面都使用人工数据，无需前台窗口、真实媒体或屏幕。
use super::*;
use crate::island::{motion::with_time, settings::Settings, state};
use std::time::Duration;
use tiny_skia::Color;

fn prefs() -> Summary {
    let mut summary = state::summarize(&Settings::default(), &[], false);
    summary.light = Some(false);
    summary.contrast = false;
    summary.glass = true;
    summary
}

fn music(key: u64, title: &str, red: u8) -> Summary {
    let mut data = prefs();
    let mut art = Pixmap::new(32, 24).unwrap();
    art.fill(Color::from_rgba8(red, 40, 120, 255));
    data.cover = Some(Arc::new(art));
    data.track_key = key;
    data.track_title = Some(title.to_owned());
    data.primary = Some(Activity::new(Page::Music, 20, format!("{title}  ·  Demo"), 1));
    data.playing = true;
    data
}

struct Screen {
    base: Pixmap,
    pixels: Pixmap,
    space: Space,
    at: Instant,
    dpi: f32,
    strip: Strip,
}

impl Screen {
    fn new(dpi: f32, initial: Summary) -> Self {
        let base = Pixmap::new((960. * dpi) as u32, (BAR * dpi).round() as u32).unwrap();
        let mut screen = Self {
            pixels: base.clone(),
            base,
            space: Space {
                screen: 960.,
                left: 226.,
                right: 770.,
            },
            at: now(),
            dpi,
            strip: Strip::default(),
        };
        screen.update(initial);
        screen
    }
    fn update(&mut self, data: Summary) {
        self.strip.update(Some(data));
        self.prepare();
    }
    fn prepare(&mut self) {
        self.pixels = self.base.clone();
        with_time(self.at, || {
            self.strip.prepare(&self.base, self.space, self.dpi, false, false);
            self.strip.paint(&mut self.pixels.as_mut());
        });
    }
    fn step(&mut self, ms: u64) {
        self.at += Duration::from_millis(ms);
        with_time(self.at, || {
            self.strip.paint(&mut self.pixels.as_mut()).unwrap();
        });
    }
    fn pixel(&self, x: f32, y: f32) -> [u8; 4] {
        let start = ((self.pixels.width() * (y * self.dpi).floor() as u32 + (x * self.dpi).floor() as u32)
            * 4) as usize;
        self.pixels.data()[start..start + 4].try_into().unwrap()
    }
}

#[test]
fn reversing_a_hover_keeps_the_presented_position_and_speed_then_sleeps() {
    let mut s = Screen::new(2., prefs());
    s.strip.hovered = true;
    s.prepare();
    s.step(52);
    let width = s.strip.visual_span().unwrap().width;
    let velocity = s.strip.velocity.width;
    assert!(width > HANDLE && width < IDLE && velocity > 0.);
    let image = s.pixels.clone();
    s.strip.reset_pointer();
    s.prepare();
    assert_eq!(s.strip.visual_span().unwrap().width, width);
    assert_eq!(s.strip.velocity.width, velocity);
    assert_eq!(s.pixels.data(), image.data());
    s.step(50);
    assert!(s.strip.velocity.width < 0.);
    s.step(300);
    assert!(!s.strip.transitioning());
    assert_eq!(s.strip.visual_span().unwrap().width, HANDLE);
    assert_eq!(s.strip.pulse_period(), 0);
}

#[test]
fn pressing_and_releasing_preserves_the_click_zone_and_continues_from_current_radius() {
    let mut summary = prefs();
    summary.rest = 1;
    let mut s = Screen::new(2., summary);
    let width = s.strip.visual_span().unwrap().width;
    let original = s.strip.zone().unwrap();
    s.strip.pressed = true;
    s.step(0);
    assert!(s.strip.transitioning());
    s.step(32);
    let pressed = s.strip.frame.unwrap();
    assert!(pressed.span.width < width && pressed.radius < HEIGHT / 2.);
    assert_eq!(s.strip.zone().unwrap(), original);
    s.strip.pressed = false;
    s.step(0);
    assert_eq!(s.strip.frame.unwrap().radius, pressed.radius);
    s.step(170);
    assert_eq!(s.strip.visual_span().unwrap().width, width);
    assert!(!s.strip.transitioning());
}

#[test]
fn palette_and_edge_light_interpolate_but_reduced_motion_and_high_contrast_snap() {
    let mut summary = prefs();
    summary.rest = 1;
    let mut s = Screen::new(2., summary.clone());
    let before = s.pixel(458., 15.);
    summary.light = Some(true);
    summary.tint = [190, 118, 250];
    s.update(summary.clone());
    assert_eq!(s.pixel(458., 15.), before);
    s.step(27);
    let mid = s.pixel(458., 15.);
    s.step(175);
    let end = s.pixel(458., 15.);
    assert!(before[0] < mid[0] && mid[0] < end[0]);
    assert!(!s.strip.transitioning());
    s.strip.hovered = true;
    s.prepare();
    with_time(s.at, || s.strip.pointer(458., 12.));
    s.step(180);
    assert!(!s.strip.transitioning());
    let glow = s.pixels.clone();
    s.strip.reset_pointer();
    s.prepare();
    assert_eq!(s.pixels.data(), glow.data());
    summary.contrast = true;
    s.update(summary.clone());
    assert_eq!(s.pixel(458., 15.)[3], 255);
    assert!(!s.strip.transitioning());
    summary.contrast = false;
    summary.reduce_motion = true;
    summary.rest = 0;
    s.update(summary);
    assert_eq!(s.strip.visual_span().unwrap().width, HANDLE);
    assert!(!s.strip.transitioning());
}

#[test]
fn cover_and_title_have_separate_masks_and_real_pixel_anchors() {
    for dpi in [1., 1.25, 1.5, 2.] {
        let mut model = music(17, "Example", 232);
        model.unread = 3;
        let mut s = Screen::new(dpi, model.clone());
        let hero = s.strip.music_anchor().unwrap();
        assert_eq!(hero.key, 17);
        let cover = hero.cover.unwrap();
        let title = hero.title.unwrap();
        assert_eq!(cover.side, 16. * dpi);
        assert_eq!(cover.radius, 4. * dpi);
        assert_eq!(title.text, "Example");
        assert!((title.cy - 15. * dpi).abs() < 0.001);
        let cx = (cover.x + cover.side / 2.) / dpi;
        let original = s.pixel(cx, 15.);
        assert!(original[0].abs_diff(232) <= 1 && original[3] == 255);
        assert!(s.strip.set_handoff(Mask {
            cover: true,
            title: false
        }));
        s.step(0);
        assert_ne!(s.pixel(cx, 15.), original);
        let text_only = s.pixels.clone();
        assert!(s.strip.set_handoff(Mask {
            cover: true,
            title: true
        }));
        s.step(0);
        let masked = s.strip.music_anchor().unwrap();
        assert_eq!(masked.cover.unwrap().x, cover.x);
        assert_eq!(masked.title.unwrap().x, title.x);
        assert_ne!(text_only.data(), s.pixels.data());
        assert!(!s.strip.set_handoff(Mask {
            cover: true,
            title: true
        }));
        assert!(s.strip.set_handoff(Mask {
            cover: false,
            title: true
        }));
        s.step(0);
        assert_eq!(s.pixel(cx, 15.), original);
        s.strip.set_handoff(Mask::default());
        s.step(0);
        let closed = s.strip.visual_span().unwrap();
        model.open = true;
        model.music_open = true;
        s.update(model);
        s.step(250);
        assert_ne!(s.pixel(cx, 15.), original);
        assert_eq!(s.strip.visual_span(), Some(closed));
        assert!(s.strip.hit((closed.center * dpi).round() as i32));
        assert_eq!(s.strip.music_anchor().unwrap().cover.unwrap().x, cover.x);
        assert_eq!(s.strip.label(), Some(Page::Music.label()));
        assert_eq!(s.strip.pulse_period(), 90);
    }
}

#[test]
fn hidden_clipped_and_lyric_labels_never_handoff_the_wrong_title() {
    let mut model = music(5, "Sequence", 199);
    model.primary.as_mut().unwrap().title = "Local text".into();
    model.track_title = None;
    let s = Screen::new(1., model);
    let hero = s.strip.music_anchor().unwrap();
    assert!(hero.cover.is_some() && hero.title.is_none());
    let mut long = music(7, &"W".repeat(100), 217);
    long.width_limit = 144.;
    let mut s = Screen::new(2., long);
    assert!(s.strip.music_anchor().unwrap().title.is_none());
    s.space = Space {
        screen: 960.,
        left: 449.,
        right: 511.,
    };
    s.prepare();
    for _ in 0..15 {
        s.step(16);
        let span = s.strip.visual_span().unwrap();
        assert!(span.left() >= 455. && span.right() <= 505.);
        for (i, pixel) in s.pixels.data().chunks_exact(4).enumerate() {
            let x = i % s.pixels.width() as usize;
            if pixel[3] > 0 {
                assert!((910..1010).contains(&x), "pixel outside reserved space: {x}");
            }
        }
    }
    assert_eq!(s.strip.visual_span().unwrap().width, ICON);
    assert!(s.strip.music_anchor().is_none());
    assert!(!s.strip.transitioning());
    s.space.right = 480.;
    s.prepare();
    assert!(s.strip.zone().is_none() && s.strip.visual_span().is_none());
    assert!(!s.strip.hit(960));
}

#[test]
fn revoking_lyrics_replaces_the_text_on_the_same_frame_without_a_crossfade() {
    let song = music(44, "Daylight", 226);
    let mut lyric = song.clone();
    lyric.primary.as_mut().unwrap().title = "A long synthetic lyric line".into();
    lyric.track_title = None;
    let mut s = Screen::new(1.5, lyric);
    assert!(s.strip.music_anchor().unwrap().title.is_none());
    s.strip.clear_history();
    s.update(song);
    let first = s.strip.music_anchor().unwrap();
    assert_eq!(first.title.unwrap().text, "Daylight");
    assert!(!s.strip.content.running());
    assert!(s.strip.transitioning(), "the width still eases into place");
}

#[test]
fn latest_media_and_count_take_over_without_restarting_or_replaying_revoked_art() {
    let mut first = music(11, "Track A", 210);
    first.unread = 1;
    let saved = Arc::downgrade(first.cover.as_ref().unwrap());
    let mut s = Screen::new(1., first);
    let before = s.pixels.clone();
    let mut second = music(12, "Track B", 18);
    second.unread = 3;
    s.update(second.clone());
    assert_eq!(before.data(), s.pixels.data());
    assert!(s.strip.transitioning() && s.strip.music_anchor().is_none());
    s.step(65);
    let halfway = s.pixels.clone();
    assert_ne!(before.data(), halfway.data());
    s.update(second.clone());
    assert_eq!(halfway.data(), s.pixels.data());
    s.step(200);
    assert!(saved.upgrade().is_none());
    assert_eq!(s.strip.music_anchor().unwrap().key, 12);
    assert!(!s.strip.transitioning());
    second.unread = 4;
    s.update(second.clone());
    assert!(
        !s.strip.transitioning(),
        "the same unread point must not animate on every count change"
    );
    assert_eq!(s.strip.music_anchor().unwrap().key, 12);
    let newer = Arc::downgrade(second.cover.as_ref().unwrap());
    drop(second);
    let third = music(13, "Track C", 240);
    let latest = Arc::downgrade(third.cover.as_ref().unwrap());
    s.update(third);
    assert!(newer.upgrade().is_some());
    s.strip.clear_history();
    assert!(s.strip.music_anchor().is_none());
    assert!(newer.upgrade().is_none());
    s.strip.update(None);
    assert!(!s.strip.transitioning() && s.strip.music_anchor().is_none());
    assert!(latest.upgrade().is_none());
}

#[test]
fn the_player_status_waits_for_the_flying_title_to_clear_the_strip() {
    let mut data = music(33, "Daylight", 211);
    let mut s = Screen::new(2., data.clone());
    let title = s.strip.music_anchor().unwrap().title.unwrap();
    let left = title.x as i32;
    let top = (title.cy - title.px * 0.6) as i32;
    let crop = IntRect::from_xywh(left, top, title.width as u32, (title.px * 1.2) as u32).unwrap();
    let text_pixels = |s: &Screen| s.pixels.clone_rect(crop).unwrap();
    s.strip.set_handoff(Mask {
        title: true,
        cover: true,
    });
    s.step(0);
    let empty = text_pixels(&s);
    data.open = true;
    data.music_open = true;
    s.update(data);
    s.step(17);
    assert!(
        text_pixels(&s).data() == empty.data(),
        "the two labels would overlap at lift-off"
    );
    s.step(110);
    assert!(
        text_pixels(&s).data() != empty.data(),
        "the status must appear as the artwork leaves"
    );
}

fn clock() -> Summary {
    let mut data = prefs();
    data.compact.clock = "23:40".into();
    data.compact.expanded = true;
    data
}

fn message(title: &str, count: u32, icon_only: bool) -> Summary {
    let mut model = clock();
    model.primary = Some(Activity::new(Page::Notifications, 60, title, count));
    model.compact.preview = Some(Preview {
        id: 7,
        icon: None,
        count,
        icon_only,
    });
    model
}

/// 窗口坐标左闭右开。每一个实际可点像素只能归属于一个可见操作。
fn check_targets(strip: &Strip, expected: &[Part]) {
    let zone = strip.zone().unwrap();
    let parts = strip.parts();
    assert_eq!(parts.iter().map(|p| p.0).collect::<Vec<_>>(), expected);
    let mut pos = zone.left;
    for (part, rect) in parts {
        assert_eq!((rect.left, rect.top, rect.bottom), (pos, zone.top, zone.bottom));
        assert!(rect.right > rect.left);
        for x in rect.left..rect.right {
            assert_eq!(strip.part(x), Some(part));
        }
        pos = rect.right;
    }
    assert_eq!(pos, zone.right);
    assert_eq!(strip.part(zone.left - 1), None);
    assert_eq!(strip.part(zone.right), None);
}

fn compact_samples() -> [Summary; 8] {
    let idle = clock();
    let mut unread = idle.clone();
    unread.unread = 3;
    let mut alert = unread.clone();
    alert.compact.offline = true;
    alert.compact.low_battery = true;
    let mut playing = unread.clone();
    playing.primary = Some(Activity::new(Page::Music, 20, "暮色海岸", 1));
    playing.playing = true;
    let mut cover = playing.clone();
    cover.cover = Some(crate::island::preview::sample_artwork());
    cover.track_key = 42;
    // 和主窗口相同的图标回退与摘要权限路径。数据为合成样例，不连接消息源。
    use crate::island::{
        api::{Banner, BannerKind},
        banner::Inline,
        settings::PreviewMode,
    };
    let sample = Banner {
        arrived: Instant::now(),
        page: Page::Notifications,
        id: 7,
        kind: BannerKind::WeChat,
        app_id: "sample".into(),
        window: None,
        app: "微信".into(),
        title: "林屿".into(),
        body: "会议改到三点".into(),
        count: 3,
    };
    let mut inline = Inline::default();
    let mut incoming = clock();
    inline.present(&mut incoming, &sample, PreviewMode::Hover, || None);
    inline.hold((sample.page, sample.id), false, true);
    let mut expanded = clock();
    inline.present(&mut expanded, &sample, PreviewMode::Hover, || None);
    let mut icons = clock();
    inline.present(&mut icons, &sample, PreviewMode::Icon, || None);
    [
        idle,
        unread,
        alert,
        playing,
        cover,
        incoming,
        expanded,
        icons,
    ]
}

/// 同一条胶囊连续接收播放、通知和悬停快照。仅显式请求录制时才导出无声 BGRA 测试帧。
#[test]
fn clock_music_and_notification_return_to_the_same_single_row() {
    use std::io::Write;

    let mut output = std::env::var_os("MACDOCK_CAPSULE_FRAMES")
        .filter(|path| !path.is_empty())
        .map(|path| {
            gfx::load_fonts();
            std::io::BufWriter::new(std::fs::File::create_new(path).unwrap())
        });
    let mut samples = compact_samples();
    samples[3].unread = 0;
    let mut screen = Screen::new(2., samples[0].clone());
    let idle = screen.strip.visual_span().unwrap();
    let mut canvas = Pixmap::new(720, 112).unwrap();
    for (index, frames) in [(0, 25), (3, 43), (5, 30), (6, 46), (5, 18), (4, 46), (1, 42), (0, 20)] {
        screen.update(samples[index].clone());
        for _ in 0..frames {
            screen.step(40);
            let frame = screen.strip.frame.unwrap();
            assert!((frame.height - HEIGHT).abs() < 0.01);
            assert!((frame.span.center - 480.).abs() < 0.01);
            if screen.strip.has_part(Part::Dismiss) {
                assert!(screen.strip.source_visible());
                assert!(!screen.strip.has_part(Part::Playback));
            }
            if let Some(writer) = output.as_mut() {
                canvas.fill(Color::from_rgba8(35, 30, 26, 255));
                canvas.as_mut().draw_pixmap(
                    (720 - screen.pixels.width() as i32) / 2,
                    (112 - screen.pixels.height() as i32) / 2,
                    screen.pixels.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
                writer.write_all(canvas.data()).unwrap();
            } else if !screen.strip.transitioning() {
                break;
            }
        }
        assert!(!screen.strip.transitioning());
        assert_eq!(screen.strip.has_part(Part::Dismiss), matches!(index, 5 | 6));
        assert_eq!(screen.strip.has_part(Part::Playback), matches!(index, 3 | 4));
    }
    assert_eq!(screen.strip.pulse_period(), 0);
    assert_eq!(screen.strip.visual_span(), Some(idle));
}

#[test]
fn compact_states_at_supported_scales() {
    use Part::*;
    // 仅在显式指定目录时导出合成画面。每一行均经过实际的胶囊布局、材质与文字绘制路径。
    let export = std::env::var_os("MACDOCK_ISLAND_CAPTURE_DIR")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    if export.is_some() {
        gfx::load_fonts();
    }
    let cases = compact_samples();

    for dpi in [1., 1.25, 1.5, 2.] {
        for light in [false, true] {
            let w = (360. * dpi) as u32;
            let h = (42. * dpi) as u32;
            let mut sheet = Pixmap::new(w, h * cases.len() as u32).unwrap();
            let bg = if light { [241, 236, 230] } else { [35, 30, 26] };
            sheet.fill(Color::from_rgba8(bg[0], bg[1], bg[2], 255));
            for (i, mut model) in cases.iter().cloned().enumerate() {
                model.light = Some(light);
                let screen = Screen::new(dpi, model);
                let strip = &screen.strip;
                assert_eq!(strip.frame.unwrap().height, HEIGHT);
                match i {
                    0..=2 => check_targets(strip, &[Body, Tools]),
                    3..=4 => check_targets(strip, &[Body, Playback, Tools]),
                    _ => check_targets(strip, &[Body, Dismiss]),
                }
                assert!(strip.visual_span().unwrap().width <= 320.);
                sheet.as_mut().draw_pixmap(
                    (w as i32 - screen.pixels.width() as i32) / 2,
                    i as i32 * h as i32 + (h as i32 - screen.pixels.height() as i32) / 2,
                    screen.pixels.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
            }
            if let Some(dir) = &export {
                let tone = if light { "light" } else { "dark" };
                let path = dir.join(format!("compact-{tone}-{}.png", (100. * dpi) as u32));
                assert!(gfx::save_png(
                    &path.to_string_lossy(),
                    w,
                    sheet.height(),
                    sheet.data()
                ));
            }
        }
    }
}

#[test]
fn unread_pulse_never_moves_the_clock_or_exposes_a_historical_count() {
    let mut data = clock();
    let mut s = Screen::new(2., data.clone());
    let original = s.pixels.clone();
    let span = s.strip.visual_span().unwrap();
    let region = IntRect::from_xywh(((span.left() + 24.) * s.dpi).round() as i32, 0, 146, 60).unwrap();
    let text = original.clone_rect(region).unwrap();
    assert_eq!(s.strip.pulse_period(), 0);
    data.unread = 1;
    s.update(data.clone());
    s.step(300);
    let first = s.pixels.clone();
    assert_ne!(first.data(), original.data());
    assert!(s.strip.pulse_period() > 0);
    data.unread = 205;
    s.update(data.clone());
    assert_eq!(first.data(), s.pixels.data());
    s.step(1400);
    assert_ne!(first.data(), s.pixels.data());
    assert_eq!(text.data(), s.pixels.clone_rect(region).unwrap().data());
    assert_eq!(s.strip.visual_span(), Some(span));
    data.reduce_motion = true;
    s.update(data.clone());
    assert_eq!(s.strip.pulse_period(), 0);
    let stable = s.pixels.clone();
    s.step(1000);
    assert_eq!(s.pixels.data(), stable.data());
    data.unread = 0;
    s.update(data);
    assert_eq!(s.pixels.data(), original.data());
}

#[test]
fn removing_preview_details_discards_text_and_icon_on_the_first_frame() {
    let mut data = message("合成消息", 3, false);
    let icon = crate::island::preview::sample_artwork();
    let weak = Arc::downgrade(&icon);
    data.compact.preview.as_mut().unwrap().icon = Some(icon);
    let mut s = Screen::new(1.5, data);
    assert_eq!(s.strip.label(), Some("合成消息"));
    let fixed = message("不应显示", 3, true);
    let mut reference = Screen::new(1.5, message("合成消息", 3, false));
    reference.update(message("", 3, true));
    s.update(fixed);
    assert!(weak.upgrade().is_none());
    assert!(s.strip.label().is_none());
    assert_eq!(s.pixels.data(), reference.pixels.data());
    s.step(250);
    let mut signal = message("应用", 0, false);
    signal.compact.preview.as_mut().unwrap().id += 1;
    s.update(signal);
    assert!(!s.strip.content.running());
    assert_eq!(s.strip.label(), Some("应用"));
}

#[test]
fn focused_part_tracks_the_visible_bounds_during_resizing() {
    let mut s = Screen::new(1.25, clock());
    let original = s.pixels.clone();
    s.strip.focused = Some(Part::Tools);
    s.step(0);
    assert_ne!(s.pixels.data(), original.data());
    let tools = s.strip.parts().pop().unwrap().1;
    let body = IntRect::from_xywh(0, 0, tools.left as u32, original.height()).unwrap();
    assert_eq!(
        original.clone_rect(body).unwrap().data(),
        s.pixels.clone_rect(body).unwrap().data()
    );
    s.strip.focused = None;
    s.space.left = 452.;
    s.space.right = 508.;
    s.update(message("长消息", 2, false));
    s.step(320);
    check_targets(&s.strip, &[Part::Body]);
    assert_eq!(s.strip.visual_span().unwrap().width, ICON);
    s.space.left = 470.;
    s.prepare();
    assert!(s.strip.parts().is_empty());
}

#[test]
fn a_notification_cannot_be_dismissed_before_its_source_is_visible() {
    for dpi in [1., 1.25, 1.5, 2.] {
        let mut s = Screen::new(dpi, message("Sample", 1, false));
        for available in [56., 72., 84., 90., 96., 115., 145.] {
            s.space.left = 480. - available * 0.5 - CLEARANCE;
            s.space.right = 480. + available * 0.5 + CLEARANCE;
            s.prepare();
            for _ in 0..16 {
                s.step(16);
                if s.strip.has_part(Part::Dismiss) {
                    assert!(s.strip.source_visible(), "{available} DIP at {dpi}x");
                }
            }
        }
        assert!(s.strip.has_part(Part::Dismiss));
    }
}

#[test]
fn localized_clocks_keep_their_full_width_as_other_slots_fall_away() {
    for dpi in [1., 1.25, 1.5, 2.] {
        for value in ["23:40", "11:40 PM", "下午 11:40"] {
            let mut data = clock();
            data.compact.clock = value.into();
            data.compact.offline = true;
            data.compact.low_battery = true;
            data.glass = false;
            data.width_limit = 144.;
            let mut s = Screen::new(dpi, data);
            let digits = Font {
                face: gfx::ui_face(),
                px: (14. * dpi).round() as i32,
                weight: 600,
            };
            let expected = gfx::smooth_text_width(value, digits) as f32 / dpi;
            assert!(s.strip.target().unwrap().width <= 144.);
            for available in [144., 110., 92., 80.] {
                if expected + 12. > available {
                    continue;
                }
                s.space.left = 480. - available * 0.5 - CLEARANCE;
                s.space.right = 480. + available * 0.5 + CLEARANCE;
                s.prepare();
                s.step(300);
                let area = s.strip.parts()[0].1;
                let mut left = area.right;
                let mut right = area.left;
                // 深色不透明底板上只统计中性亮字，橙色状态图标不能替代时间。
                for y in (7. * dpi) as usize..(23. * dpi) as usize {
                    for x in area.left..area.right {
                        let i = 4 * (y * s.pixels.width() as usize + x as usize);
                        if s.pixels.data()[i..i + 3].iter().all(|v| *v > 163) {
                            left = left.min(x);
                            right = right.max(x);
                        }
                    }
                }
                let actual = (right - left + 1) as f32 / dpi;
                assert!(
                    actual >= expected - 6.,
                    "{value} at {dpi}x: {actual} of {expected}"
                );
            }
        }
    }
}

#[test]
fn shrinking_an_expanded_message_keeps_the_dismiss_button_out_of_its_title() {
    let mut preview = message(&"长标题和摘要".repeat(30), 125, false);
    preview.compact.clock = "11:59 PM".into();
    let mut s = Screen::new(1.5, preview.clone());
    assert!(s.strip.has_part(Part::Dismiss));
    let original = s.strip.visual_span().unwrap().width;
    preview.width_limit = 144.;
    preview.primary.as_mut().unwrap().title = "微信".into();
    s.update(preview.clone());
    for ms in [0, 16, 32, 48, 64, 90] {
        s.step(ms);
        check_targets(&s.strip, &[Part::Body, Part::Dismiss]);
        let area = s.strip.parts().pop().unwrap().1;
        assert_eq!(area.right - area.left, 45);
        assert_eq!(s.strip.part(area.right - 1), Some(Part::Dismiss));
    }
    assert!(s.strip.visual_span().unwrap().width < original);
    let area = s.strip.parts().pop().unwrap().1;
    let close = IntRect::from_xywh(area.left, 0, 45, s.pixels.height()).unwrap();
    let shown = s.pixels.clone_rect(close).unwrap();
    preview.primary.as_mut().unwrap().title = "另一条完全不同的标题".into();
    s.update(preview);
    assert_eq!(s.pixels.clone_rect(close).unwrap().data(), shown.data());
}
