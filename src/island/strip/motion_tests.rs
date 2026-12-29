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
fn countdown_tick_shows_the_final_text_on_the_first_frame() {
    let mut data = prefs();
    data.reduce_motion = false;
    for dpi in [1., 1.5, 2.] {
        data.primary = Some(Activity::new(Page::Countdown, 15, "距离下班 01:53:00", 1));
        let mut screen = Screen::new(dpi, data.clone());
        let before = screen.pixels.clone();
        screen.step(1000);
        data.primary = Some(Activity::new(Page::Countdown, 15, "距离下班 01:52:59", 1));
        screen.update(data.clone());
        let first = screen.pixels.clone();
        assert!(first.data() != before.data());
        assert!(!screen.strip.transitioning());
        screen.step(300);
        assert!(first.data() == screen.pixels.data());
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
    let before = s.pixel(450., 15.);
    summary.light = Some(true);
    summary.tint = [190, 118, 250];
    s.update(summary.clone());
    assert_eq!(s.pixel(450., 15.), before);
    s.step(27);
    let mid = s.pixel(450., 15.);
    s.step(175);
    let end = s.pixel(450., 15.);
    assert!(before[0] < mid[0] && mid[0] < end[0]);
    assert!(!s.strip.transitioning());
    s.strip.hovered = true;
    s.prepare();
    with_time(s.at, || s.strip.pointer(450., 12.));
    s.step(180);
    assert!(!s.strip.transitioning());
    let glow = s.pixels.clone();
    s.strip.reset_pointer();
    s.prepare();
    assert_eq!(s.pixels.data(), glow.data());
    summary.contrast = true;
    s.update(summary.clone());
    assert_eq!(s.pixel(450., 15.)[3], 255);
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

fn weather_entry() -> Summary {
    let mut data = prefs();
    data.rest = 1;
    data
}

fn forecast(temperature: f64, code: u32, is_day: bool, condition: &str) -> Summary {
    let mut data = prefs();
    data.compact.weather = Some(crate::island::api::WeatherNow {
        temperature,
        code: Some(code),
        is_day,
        condition: condition.into(),
        stale: false,
    });
    data
}

fn message(title: &str, count: u32, icon_only: bool) -> Summary {
    let mut model = prefs();
    model.primary = Some(Activity::new(Page::Notifications, 60, title, count));
    model.compact.preview = Some(Preview {
        id: 7,
        icon: None,
        count,
        unknown: count == 0,
        icon_only,
    });
    model
}

fn mail(title: &str, count: u32) -> Summary {
    let mut model = message(title, count, false);
    model.primary.as_mut().unwrap().page = Page::Mail;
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

fn compact_samples() -> [Summary; 13] {
    let idle = weather_entry();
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
        notifications::UnreadSummary,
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
    let mut totals = UnreadSummary {
        id: sample.id,
        kind: sample.kind,
        app_id: sample.app_id.clone(),
        icon: None,
        window: None,
        app: sample.app.clone(),
        count: 3,
        unknown: false,
    };
    let mut inline = Inline::default();
    let mut incoming = prefs();
    inline.present_unread(&mut incoming, &totals, None, PreviewMode::Hover, || None);
    inline.hold((sample.page, sample.id), false, true);
    let mut expanded = prefs();
    inline.present_unread(&mut expanded, &totals, Some(&sample), PreviewMode::Hover, || None);
    let mut mixed = prefs();
    totals.unknown = true;
    totals.count = 2;
    inline.present_unread(&mut mixed, &totals, None, PreviewMode::Icon, || None);
    let mut signal = prefs();
    totals.count = 0;
    inline.present_unread(&mut signal, &totals, None, PreviewMode::Icon, || None);
    let mut many = prefs();
    totals.count = 125;
    inline.present_unread(&mut many, &totals, None, PreviewMode::Icon, || None);
    let mut approval = prefs();
    totals.count = 3;
    totals.unknown = false;
    approval.primary = Some(Activity::new(Page::Approvals, 100, "Codex · 请求授权", 1));
    inline.present_unread(&mut approval, &totals, Some(&sample), PreviewMode::Direct, || None);
    [
        idle,
        unread,
        alert,
        playing,
        cover,
        incoming,
        expanded,
        mixed,
        signal,
        many,
        mail("邮件", 1),
        prefs(),
        approval,
    ]
}

/// 同一条胶囊连续接收播放、通知和悬停快照。仅显式请求录制时才导出无声 BGRA 测试帧。
#[test]
fn weather_music_and_notification_return_to_the_same_single_row() {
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
            assert!(!screen.strip.has_part(Part::Dismiss));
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
                assert_eq!(strip.frame.unwrap().height, if i == 11 { 4. } else { HEIGHT });
                match i {
                    0..=2 => check_targets(strip, &[Body, Tools]),
                    3..=4 => check_targets(strip, &[Body, Playback, Tools]),
                    10 => check_targets(strip, &[Body, Dismiss]),
                    12 => check_targets(strip, &[Body, Status]),
                    _ => check_targets(strip, &[Body]),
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

/// 走与实机相同的图标、文字、悬停和主题绘制路径。仅显式指定目录时写入合成样例。
#[test]
fn weather_capsules_at_supported_scales() {
    let export = std::env::var_os("MACDOCK_ISLAND_CAPTURE_DIR")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    if export.is_some() {
        crate::i18n::set("zh-CN");
        gfx::load_fonts();
    }
    let sample = |temp, code, day| {
        forecast(temp, code, day, crate::island::calendar::describe_weather(Some(code)))
    };
    let mut open = sample(12., 2, true);
    open.open = true;
    let mut pending = prefs();
    pending.compact.weather_pending = true;
    let cases = [
        sample(12., 2, true),
        open,
        sample(-12., 73, true),
        sample(17., 0, false),
        sample(8., 63, true),
        sample(31., 0, true),
        pending,
    ];
    for dpi in [1., 1.25, 1.5, 2.] {
        for light in [false, true] {
            let w = (220. * dpi) as u32;
            let h = (38. * dpi) as u32;
            let mut sheet = Pixmap::new(w, h * cases.len() as u32).unwrap();
            let bg = if light { [241, 236, 230] } else { [35, 30, 26] };
            sheet.fill(Color::from_rgba8(bg[0], bg[1], bg[2], 255));
            for (i, mut model) in cases.iter().cloned().enumerate() {
                model.light = Some(light);
                model.reduce_motion = true;
                let hover = !model.open;
                let mut s = Screen::new(dpi, model);
                s.strip.hovered = hover;
                s.prepare();
                check_targets(&s.strip, &[Part::Body, Part::Tools]);
                assert_eq!(s.strip.frame.unwrap().height, HEIGHT);
                assert!(s.strip.content.weather_width().is_some());
                assert!(!s.strip.transitioning());
                assert_eq!(s.strip.pulse_period(), 0);
                sheet.as_mut().draw_pixmap(
                    (w as i32 - s.pixels.width() as i32) / 2,
                    i as i32 * h as i32 + (h as i32 - s.pixels.height() as i32) / 2,
                    s.pixels.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
            }
            if let Some(dir) = &export {
                let tone = if light { "light" } else { "dark" };
                let path = dir.join(format!("weather-strip-{tone}-{}.png", (100. * dpi) as u32));
                assert!(gfx::save_png(&path.to_string_lossy(), w, sheet.height(), sheet.data()));
            }
        }
    }
}

#[test]
fn weather_appears_on_hover_and_focus_and_returns_to_the_configured_handle() {
    for dpi in [1., 1.25, 1.5, 2.] {
        for rest in [0, 2] {
            let mut data = forecast(-18., 71, false, "小雪");
            data.rest = rest;
            let mut s = Screen::new(dpi, data.clone());
            let line = s.strip.visual_span().unwrap();
            let height = if rest == 0 { 4. } else { 0. };
            assert_eq!(line.width, HANDLE);
            assert_eq!(s.strip.frame.unwrap().height, height);
            let blank = s.pixels.clone();
            s.strip.hovered = true;
            s.prepare();
            s.step(270);
            let full = s.strip.visual_span().unwrap();
            let compact = s.strip.content.weather_width().unwrap();
            assert!(full.width > compact && compact > IDLE);
            check_targets(&s.strip, &[Part::Body, Part::Tools]);
            s.strip.reset_pointer();
            s.strip.focused = Some(Part::Body);
            s.prepare();
            s.step(270);
            assert_eq!(s.strip.visual_span(), Some(full));
            s.strip.focused = None;
            data.open = true;
            s.update(data.clone());
            s.step(270);
            assert_eq!(s.strip.visual_span().unwrap().width, compact);
            check_targets(&s.strip, &[Part::Body, Part::Tools]);
            data.open = false;
            s.update(data);
            s.step(270);
            assert_eq!(s.strip.visual_span(), Some(line));
            assert_eq!(s.strip.frame.unwrap().height, height);
            assert_eq!(s.pixels.data(), blank.data());
            assert_eq!(s.strip.animation_deadline(), None);
        }
    }
}

#[test]
fn a_narrow_menu_drops_the_condition_before_the_temperature_and_keeps_activity_priority() {
    for dpi in [1., 1.25, 1.5, 2.] {
        let mut model = forecast(-23., 75, true, "Heavy snow");
        model.reduce_motion = true;
        let mut s = Screen::new(dpi, model.clone());
        s.strip.hovered = true;
        s.prepare();
        let compact = s.strip.content.weather_width().unwrap();
        assert!(s.strip.visual_span().unwrap().width > compact);
        let half = compact * 0.5 + CLEARANCE + 1.;
        s.space.left = 480. - half;
        s.space.right = 480. + half;
        s.prepare();
        assert_eq!(s.strip.visual_span().unwrap().width, compact);
        check_targets(&s.strip, &[Part::Body, Part::Tools]);
        let image = s.pixels.clone();
        model.compact.weather.as_mut().unwrap().condition.clear();
        s.update(model.clone());
        assert_eq!(s.pixels.data(), image.data());
        // 图标和天气码保持不变时，改变温度必须单独更新数字。
        model.compact.weather.as_mut().unwrap().temperature = -24.;
        s.update(model.clone());
        assert_ne!(s.pixels.data(), image.data());
        for mut active in [message("未读", 3, true), music(42, "Morning", 170)] {
            let before = Screen::new(dpi, active.clone());
            active.compact.weather.clone_from(&model.compact.weather);
            let with_weather = Screen::new(dpi, active);
            assert_eq!(before.pixels.data(), with_weather.pixels.data());
            assert!(with_weather.strip.content.weather_width().is_none());
        }
    }
}

#[test]
fn fallback_pulse_never_exposes_a_historical_count() {
    let mut data = weather_entry();
    let mut s = Screen::new(2., data.clone());
    let original = s.pixels.clone();
    let span = s.strip.visual_span().unwrap();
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
    let mut s = Screen::new(1.25, weather_entry());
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
    assert!(s.strip.source_visible());
    assert_eq!(s.strip.visual_span().unwrap().width, 44.);
    s.space.left = 470.;
    s.prepare();
    assert!(s.strip.parts().is_empty());
}

#[test]
fn mail_cannot_be_dismissed_before_its_source_is_visible() {
    for dpi in [1., 1.25, 1.5, 2.] {
        let mut s = Screen::new(dpi, mail("Sample", 1));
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
fn compact_unread_counts_fit_and_remain_visible_when_pressed() {
    for dpi in [1., 1.25, 1.5, 2.] {
        for (count, unknown, expected) in [
            (0, true, None),
            (1, false, Some("1")),
            (2, true, Some("2+")),
            (99, false, Some("99")),
            (99, true, Some("99+")),
            (100, false, Some("99+")),
            (u32::MAX, true, Some("99+")),
        ] {
            let mut data = message("微信 · 共计未读", count, true);
            let preview = data.compact.preview.as_mut().unwrap();
            preview.unknown = unknown;
            assert_eq!(preview.count_label().as_deref(), expected);
            let mut s = Screen::new(dpi, data);
            let span = s.strip.visual_span().unwrap();
            assert!(span.width < IDLE && span.width > HANDLE);
            assert_eq!(s.strip.content.notice_width(), Some(span.width));
            assert!(s.strip.source_visible());
            assert!(s.strip.label().is_none());
            assert_eq!(s.strip.pulse_period(), if count == 0 { 120 } else { 0 });
            let before = s.pixels.clone();
            let zone = s.strip.zone().unwrap();
            s.step(60_000);
            assert_eq!(s.strip.visual_span(), Some(span));
            if count > 0 {
                assert_eq!(before.data(), s.pixels.data());
            }
            s.strip.pressed = true;
            s.step(0);
            s.step(90);
            check_targets(&s.strip, &[Part::Body]);
            assert_eq!(s.strip.zone(), Some(zone));
            assert!(s.strip.source_visible());
            let frame = s.strip.frame.unwrap();
            // 角标位于图标右侧。按压时仍能从右半区读到数字或提示点的前景色。
            let x0 = ((frame.span.left() + 26.) * dpi).ceil() as usize;
            let x1 = (frame.span.right() * dpi).floor() as usize;
            let visible = ((10. * dpi) as usize..(20. * dpi) as usize).any(|y| {
                (x0..x1).any(|x| {
                    let idx = 4 * (y * s.pixels.width() as usize + x);
                    let bgr = &s.pixels.data()[idx..idx + 3];
                    bgr[1] > 125 && bgr[1] > bgr[2].saturating_add(30)
                })
            });
            assert!(visible, "{expected:?} at {dpi}x");
        }
    }
}

#[test]
fn hover_and_keyboard_reveal_the_same_tools_then_restore_the_unread_icon() {
    for dpi in [1., 1.25, 1.5, 2.] {
        let mut s = Screen::new(dpi, message("微信 · 共计未读", 3, true));
        let compact = s.strip.visual_span().unwrap();
        check_targets(&s.strip, &[Part::Body]);
        s.strip.hovered = true;
        s.prepare();
        s.step(250);
        check_targets(&s.strip, &[Part::Body, Part::Tools]);
        assert_eq!(s.strip.label(), Some("微信 · 共计未读"));
        let expanded = s.strip.visual_span().unwrap();
        assert!(expanded.width > compact.width);
        s.strip.focused = Some(Part::Body);
        s.strip.reset_pointer();
        s.prepare();
        s.step(250);
        assert_eq!(s.strip.visual_span(), Some(expanded));
        check_targets(&s.strip, &[Part::Body, Part::Tools]);
        s.strip.focused = None;
        s.prepare();
        s.step(250);
        assert_eq!(s.strip.visual_span(), Some(compact));
        assert!(s.strip.label().is_none());
        check_targets(&s.strip, &[Part::Body]);
        s.update(prefs());
        s.step(250);
        assert_eq!(s.strip.visual_span().unwrap().width, HANDLE);
        assert_eq!(s.strip.frame.unwrap().height, 4.);
        assert!(!s.strip.transitioning());
    }
}

#[test]
fn unread_priority_keeps_the_count_in_an_asymmetric_menu_gap() {
    let mut s = Screen::new(1.25, message("微信", 125, true));
    let compact = s.strip.visual_span().unwrap();
    s.space.left = 472.;
    s.space.right = 576.;
    s.prepare();
    s.step(250);
    let shifted = s.strip.visual_span().unwrap();
    assert!(shifted.left() >= s.space.left + CLEARANCE);
    assert!(shifted.right() <= s.space.right - CLEARANCE);
    assert_eq!(shifted.width, compact.width);
    s.strip.hovered = true;
    s.prepare();
    s.step(250);
    check_targets(&s.strip, &[Part::Body]);
    assert_eq!(s.strip.visual_span(), Some(shifted));
    s.space.right = s.space.left + 2. * CLEARANCE + ICON;
    s.prepare();
    s.step(250);
    assert_eq!(s.strip.visual_span().unwrap().width, ICON);
    assert!(s.strip.source_visible());
    check_targets(&s.strip, &[Part::Body]);
}

#[test]
fn unread_and_status_have_independent_focus_and_keep_private_text_off_the_strip() {
    use Part::*;
    for dpi in [1., 1.25, 1.5, 2.] {
        let mut data = message("不应显示的通知正文", 2, true);
        data.compact.preview.as_mut().unwrap().unknown = true;
        data.compact.status = Some(Activity::new(Page::Approvals, 100, "Codex · 请求授权", 1));
        let mut s = Screen::new(dpi, data.clone());
        check_targets(&s.strip, &[Body, Status]);
        assert!(s.strip.label().is_none());
        let body = s.strip.parts()[0].1;
        let compact = s.strip.content.notice_width().unwrap();
        assert_eq!(body.right - body.left, (compact * dpi).round() as i32);
        s.strip.focused = Some(Status);
        s.prepare();
        s.step(250);
        check_targets(&s.strip, &[Body, Status, Tools]);
        let targets = s.strip.parts();
        assert!(s.strip.label().is_none());
        let focused = s.pixels.clone();
        // 即使上游错误地同时传入短时预览，正文也不能取代右侧活动标题。
        data.primary.as_mut().unwrap().title = "Another private message".into();
        data.compact.preview.as_mut().unwrap().icon_only = false;
        s.update(data.clone());
        assert_eq!(s.pixels.data(), focused.data());
        s.strip.pressed = true;
        s.step(0);
        s.step(90);
        assert_eq!(s.strip.parts(), targets);
        s.strip.pressed = false;
        s.step(0);
        s.step(160);
        s.strip.focused = Some(Body);
        s.prepare();
        assert_ne!(s.pixels.data(), focused.data());
        data.compact.status = Some(Activity::new(Page::Capture, 85, "正在录屏", 1));
        s.update(data);
        s.step(250);
        check_targets(&s.strip, &[Body, Status, Tools]);
        assert!(s.strip.label().is_none());
    }
}

#[test]
fn an_invisible_status_has_no_hit_target_during_resize_or_while_closing() {
    for dpi in [1., 1.25, 1.5, 2.] {
        for count in [0, 3, 125] {
            let mut data = message("通知来源", count, true);
            data.compact.status = Some(Activity::new(Page::Agents, 80, "等待输入".repeat(20), 1));
            let mut s = Screen::new(dpi, data.clone());
            let compact = s.strip.content.notice_width().unwrap();
            check_targets(&s.strip, &[Part::Body, Part::Status]);
            s.strip.hovered = true;
            s.space.left = 434.;
            s.space.right = 526.;
            s.prepare();
            check_targets(&s.strip, &[Part::Body]);
            s.step(250);
            assert_eq!(s.strip.visual_span().unwrap().width, compact);
            assert!(s.strip.source_visible());
            assert_eq!(s.strip.pulse_period(), if count == 0 { 120 } else { 0 });
            s.space.left = 260.;
            s.space.right = 700.;
            s.prepare();
            check_targets(&s.strip, &[Part::Body]);
            s.step(250);
            check_targets(&s.strip, &[Part::Body, Part::Status, Part::Tools]);
            data.compact.status = None;
            s.strip.reset_pointer();
            s.update(data);
            check_targets(&s.strip, &[Part::Body]);
            s.step(250);
            assert_eq!(s.strip.visual_span().unwrap().width, compact);
        }
    }
}

#[test]
fn closing_an_idle_panel_shrinks_to_the_short_handle_even_after_interrupting_a_transition() {
    for reduced in [false, true] {
        let mut data = prefs();
        data.reduce_motion = reduced;
        data.open = true;
        let mut s = Screen::new(1.5, data.clone());
        check_targets(&s.strip, &[Part::Body, Part::Tools]);
        data.open = false;
        s.update(data.clone());
        s.step(45);
        s.update(message("微信", 2, true));
        s.step(60);
        s.update(data);
        if !reduced {
            s.step(250);
        }
        assert_eq!(s.strip.frame.unwrap().height, 4.);
        assert_eq!(s.strip.visual_span().unwrap().width, HANDLE);
        check_targets(&s.strip, &[Part::Body]);
        assert_eq!(s.strip.pulse_period(), 0);
        assert_eq!(s.strip.animation_deadline(), None);
    }
}

#[test]
fn shrinking_an_expanded_mail_keeps_the_dismiss_button_out_of_its_title() {
    let mut preview = mail(&"长标题和摘要".repeat(30), 125);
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
