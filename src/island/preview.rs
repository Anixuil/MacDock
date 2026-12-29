//! 与真实 AppBar 共用的离屏绘制验收。数据全部为合成样例，不启动桌面程序，也不接触会话或剪贴板。
use super::{
    api::{Activity, Page, Quota, Row},
    settings::Settings,
    state::{self, Opening, View},
};
use crate::{fly_island::IslandPanel, flyout, menubar::MenuBar};
use std::{cell::RefCell, rc::Rc};
use tiny_skia::{Color, Pixmap, PixmapPaint, Transform};

#[test]
fn repeated_hidden_windows_release_handles_and_reveal_keyboard_targets() {
    use super::{api::Row, state::Target};
    use windows::Win32::{
        System::Threading::{GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS, GR_USEROBJECTS},
        UI::WindowsAndMessaging::{IsWindow, IsWindowVisible},
    };
    let resources = || unsafe {
        let process = GetCurrentProcess();
        (
            GetGuiResources(process, GR_GDIOBJECTS),
            GetGuiResources(process, GR_USEROBJECTS),
        )
    };
    let exercise = |long: bool| {
        let mut view = View::new(Page::Tasks, Opening::Manual, false);
        view.options = serde_json::json!({"motion_off":true,"panel_material":0});
        view.rows = (0..if long { 35 } else { 2 })
            .map(|id| Row::item(id, "Example", "Preview"))
            .collect();
        let content = Rc::new(RefCell::new(view));
        let mut panel = flyout::Flyout::hidden_island(Box::new(IslandPanel::new(content.clone())), 1.);
        let hwnd = panel.hwnd;
        assert!(!unsafe { IsWindowVisible(hwnd).as_bool() });
        if long {
            let _ = panel.handle(flyout::FlyEv::Key(9));
            let _ = panel.handle(flyout::FlyEv::Key(13));
            assert!(matches!(
                content.borrow_mut().intent.take(),
                Some(Target::Invoke(super::api::Action::Click(0)))
            ));
            let _ = panel.handle(flyout::FlyEv::Key(0x25));
            let _ = panel.handle(flyout::FlyEv::Key(0x25));
            let _ = panel.handle(flyout::FlyEv::Key(0x25));
            let _ = panel.handle(flyout::FlyEv::Key(0x25));
            assert!(panel.island_scroll() > 0.);
        }
        panel.close();
        assert!(!unsafe { IsWindow(hwnd).as_bool() });
    };
    exercise(true);
    exercise(false);
    let before = resources();
    let stress = std::env::var_os("WINDOCK_ISLAND_STRESS").is_some();
    let count = if stress { 100 } else { 2 };
    for _ in 0..count {
        exercise(false);
    }
    let after = resources();
    // 进程级计数只在单独运行该方法时核对，避免被其他测试持有的窗口影响。
    if stress {
        println!("Hidden panel cycles: {count}, GDI/USER: {before:?} -> {after:?}");
        assert!(after.0 <= before.0 + 1 && after.1 <= before.1 + 1);
    }
}

fn activities() -> Vec<Activity> {
    vec![
        Activity::new(Page::Approvals, 100, "Codex · 待审批", 1),
        Activity::new(Page::Notifications, 10, "微信 · 2 条新提醒", 2),
        Activity::new(Page::Music, 20, "海边散步", 1),
    ]
}

#[test]
fn native_menu_bar_uses_actual_content_width_and_dpi() {
    let settings = Settings::default();
    for (app, width, dpi, light) in [
        ("ChatGPT", 1560., 2., false),
        ("msedge.exe", 1240., 1.25, true),
        ("Code.exe", 1280., 1.5, false),
        ("Long active application title", 960., 1., true),
        ("msedge.exe", 720., 1.25, false),
        ("msedge.exe", 640., 2., false),
    ] {
        let model = state::summarize(&settings, &activities(), false);
        let (pixels, zone) = MenuBar::island_preview(model, dpi, width, app, light);
        assert_eq!(pixels.height(), (dpi * 30.).round() as u32);
        if width >= 1240. {
            let area = zone.expect("the center should be available");
            assert!(((area.left + area.right) as f64 * 0.5 - width * dpi * 0.5).abs() <= 1.);
        }
    }
}

pub(crate) fn sample_artwork() -> std::sync::Arc<Pixmap>{
        // 仅生成测试用的色块封面，不请求系统播放器或用户的媒体库。
        let mut art = Pixmap::new(212, 212).unwrap();
        for (i, pixel) in art.data_mut().chunks_exact_mut(4).enumerate() {
            let x = (i % 212) as f32 / 212.;
            let y = (i / 212) as f32 / 212.;
            let rgb = if y < 0.54 {
                if (x - 0.68).powi(2) + (y - 0.405).powi(2) < 0.0225 {
                    [255, 246, 193]
                } else {
                    [
                        (192. + 123. * y) as u8,
                        (114. + 115. * y) as u8,
                        (158. - 41. * y) as u8,
                    ]
                }
            } else if y < 0.61 + 0.07 * (4. * x).sin() {
                [143, 182, 193]
            } else if y < 0.72 + 0.08 * (4. * x + 1.5).sin() {
                [76, 144, 171]
            } else if y < 0.81 + 0.09 * (5. * x - 2.).sin() {
                [31, 100, 144]
            } else if y < 0.90 + 0.05 * (5. * x + 1.).sin() {
                [26, 73, 120]
            } else {
                [26, 46, 88]
            };
            pixel.copy_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
        }
    std::sync::Arc::new(art)
}

fn sample_panel(page: Page, step: usize, dpi: f32) -> Pixmap {
    let mut settings = Settings::default();
    settings.begin();
    settings.step = step;
    if page != Page::Wizard || step == 2 {
        for key in ["agents", "clipboard", "notifications"] {
            settings.change(Page::Wizard, key, true.into());
        }
    }
    let mut v = View::new(page, Opening::Manual, false);
    v.options = settings.shown(Page::Wizard).clone();
    if page == Page::Home && step == 1 {
        v.options["look"] = "light".into();
    }
    if page == Page::Home && step == 3 {
        v.options["panel_material"] = 2.into();
    }
    if page == Page::Home && step == 4 {
        v.options["panel_material"] = 1.into();
    }
    v.step = step;
    v.tools = state::tool_order(&v.options);
    if page.is_setting() {
        v.rows = settings.rows(page);
    }
    if page == Page::Approvals {
        v.rows = super::agents::sample_request_rows();
    }
    if page == Page::Notifications {
        v.options["enabled"] = true.into();
        v.options["notice_connected"] = true.into();
        v.options["messages"] = true.into();
        v.rows = super::notifications::Notifications::preview_settings_rows(&v.options);
    }
    if page == Page::Music {
        v.options["lyrics"]=false.into();
        v.rows=super::media::sample_rows(sample_artwork(),&v.options);
    }
    if page == Page::Quotas {
        v.rows = vec![
            Row::heading(crate::i18n::t("Lowest remaining quota per source")),
            Row::Quotas(vec![
                Quota {
                    id: 1,
                    source: "Codex".into(),
                    period: "5 小时".into(),
                    remaining: 0.72,
                },
                Quota {
                    id: 2,
                    source: "Claude Code".into(),
                    period: "本周".into(),
                    remaining: 0.35,
                },
                Quota {
                    id: 3,
                    source: "MiniMax".into(),
                    period: "本月".into(),
                    remaining: 0.12,
                },
            ]),
        ];
    }
    if page == Page::Devices {
        let samples = (0u16..=288)
            .filter(|i| !(84..132).contains(i))
            .map(|i| {
                let (pct, ac) = match i {
                    0..=83 => (98. - i as f32 * 0.42, false),
                    84..=190 => (61. - (i as f32 - 132.) * 0.49, false),
                    191..=237 => (33. + (i - 191) as f32 * 1.4, true),
                    _ => (97. - (i - 238) as f32 * 0.3, false),
                };
                (1440 - i * 5, pct as u8, ac)
            })
            .collect();
        v.rows = vec![Row::progress("电脑 · 82%", 0.82), Row::BatteryHistory(samples)];
    }
    panel_snapshot(v, dpi)
}

fn panel_snapshot(view: View, dpi: f32) -> Pixmap {
    let mut body = IslandPanel::new(Rc::new(RefCell::new(view)));
    let (w, h, buf) = flyout::snapshot(&mut body, dpi);
    Pixmap::from_vec(buf, tiny_skia::IntSize::from_wh(w, h).unwrap()).unwrap()
}

/// 对照真实的未读列表和天气首屏。只提供合成数据，不启动通知监听、定位或网络请求。
#[test]
fn unread_and_weather_entry_snapshots() {
    use super::{
        api::{Context, Module},
        banner::Inline,
        notifications::Notifications,
        settings::PreviewMode,
        strip::{Space, Strip},
    };
    let export = std::env::var_os("MACDOCK_ISLAND_CAPTURE_DIR").is_some_and(|dir| !dir.is_empty());
    if export {
        crate::i18n::set("zh-CN");
        crate::gfx::load_fonts();
    }
    let dpi = 1.5;
    let mut settings = Settings::default();
    settings.values = serde_json::json!({
        "enabled": true, "guide": "completed", "look": "dark", "motion_off": true,
        "notifications": true, "notice_connected": true, "messages": true, "notice_qq": true,
        "wechat": true, "weather": true, "calendar_city": "杭州"
    });
    let ctx = Context {
        host: 0, window: 0, page: Some(Page::Notifications), settings: &settings.values,
        enabled: true, quiet: false, typing: false, visible: true, foreground: 0,
    };
    let mut notices = Notifications::unread_fixture(ctx.settings);
    notices.open_unread();
    let unread = notices.unread_summary(&ctx).unwrap();
    assert_eq!((unread.count, unread.unknown), (2, true));
    let mut scenes = Vec::new();
    for page in [Page::Notifications, Page::CurrentWeather] {
        let mut view = View::new(page, Opening::Manual, false);
        view.options = settings.values.clone();
        view.tools = state::tool_order(&settings.values);
        let mut model = state::summarize(&settings, &[], true);
        view.rows = if page == Page::Notifications {
            Inline::default().present_unread(&mut model, &unread, None, PreviewMode::Icon, || None);
            notices.rows(&ctx, page)
        } else {
            let rows = super::calendar::sample_weather_rows();
            let Some(Row::Weather(card)) = rows.first() else { panic!("missing weather") };
            model.compact.weather = Some(card.now.clone());
            rows
        };
        let panel = panel_snapshot(view, dpi);
        assert!(panel.width() > 400 && panel.height() > 150);
        let mut top = Pixmap::new(panel.width(), (30. * dpi) as u32).unwrap();
        top.fill(Color::from_rgba8(0x40, 0x30, 0x28, 255));
        let width = top.width() as f32 / dpi;
        let mut strip = Strip::default();
        strip.update(Some(model));
        strip.prepare(&top, Space { screen: width, left: 0., right: width }, dpi, false, true);
        assert!(strip.paint(&mut top.as_mut()).is_some());
        scenes.push((top, panel));
    }
    if export {
        let width = scenes.iter().map(|(top, _)| top.width()).sum();
        let height = scenes.iter().map(|(top, panel)| top.height() + panel.height()).max().unwrap();
        let mut image = Pixmap::new(width, height).unwrap();
        image.fill(Color::from_rgba8(0x40, 0x30, 0x28, 255));
        let mut x = 0;
        for (top, panel) in scenes {
            for (y, pixels) in [(0, &top), (top.height() as i32, &panel)] {
                image.draw_pixmap(x, y, pixels.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
            }
            x += top.width() as i32;
        }
        save("unread-weather.png", &image);
    }
}

/// 对照不同天气、昼夜和主题，使用同一条原生绘制路径，不读设备位置。
#[test]
fn weather_panels_show_actual_temperature_and_keep_controls_below_the_card() {
    let export = std::env::var_os("MACDOCK_ISLAND_CAPTURE_DIR").is_some_and(|v| !v.is_empty());
    if export {
        crate::i18n::set("zh-CN");
        crate::gfx::load_fonts();
    }
    let mut scenes = Vec::new();
    for (code, day, light, temp, place, stamp) in [
        (1, true, false, 24., "杭州", "14:30"),
        (0, false, false, 16., "上海", "22:15"),
        (63, true, true, 9., "成都", "11:45"),
        (73, false, false, -12., "哈尔滨", "18:30"),
    ] {
        let mut view = View::new(Page::CurrentWeather, Opening::Manual, false);
        view.options = serde_json::json!({
            "look": if light { "light" } else { "dark" },
            "motion_off": true, "enabled": true, "weather":true,
        });
        view.rows = super::calendar::sample_weather_rows();
        let Row::Weather(card) = &mut view.rows[0] else { panic!("expected weather card") };
        card.place = place.into();
        card.checked = format!("2026-12-28 {stamp}");
        card.now.code = Some(code);
        card.now.is_day = day;
        card.now.temperature = temp;
        card.now.condition = super::calendar::describe_weather(Some(code)).into();
        if code == 0 {
            assert_eq!(card.now.condition, crate::i18n::t("Clear sky"));
        }
        card.low = Some(temp - 4.);
        card.high = Some(temp + 3.);
        card.feels = format!("{:.1} °C", temp - 1.);
        card.precipitation = if code == 63 { "4.2 mm".into() } else { "0.0 mm".into() };
        let image = panel_snapshot(view, 1.25);
        assert!((350..=480).contains(&image.height()));
        scenes.push(image);
    }
    let (w, h) = (scenes[0].width(), scenes[0].height());
    for scene in &scenes[1..] {
        assert_eq!((scene.width(), scene.height()), (w, h));
        assert!(scenes[0].data() != scene.data());
    }
    if export {
        let mut matrix = Pixmap::new(2 * w, 2 * h).unwrap();
        for (index, image) in scenes.iter().enumerate() {
            matrix.draw_pixmap(
                (index % 2) as i32 * w as i32, (index / 2) as i32 * h as i32,
                image.as_ref(), &PixmapPaint::default(), Transform::identity(), None,
            );
        }
        save("weather-panels.png", &matrix);
    }
}

fn band(active: &[Activity], open: bool, dpi: f64) -> Pixmap {
    let mut s = Settings::default();
    s.values = serde_json::json!({"look":"dark"});
    let model = state::summarize(&s, active, open);
    let (bar, _) = MenuBar::island_preview(model, dpi, 1560., "ChatGPT", false);
    let mut canvas = Pixmap::new(bar.width(), bar.height()).unwrap();
    let width = canvas.width() as f32;
    for (i, pixel) in canvas.data_mut().chunks_exact_mut(4).enumerate() {
        let x = (i % width as usize) as f32 / width;
        let glow = (-((x - 0.94) * 10.).powi(2)).exp();
        let fill = (x * 3.6).sin() * 0.5 + 0.5;
        pixel.copy_from_slice(&[
            (43. + fill * 55. + glow * 122.) as u8,
            (25. + fill * 35. + glow * 62.) as u8,
            (14. + fill * 20. + glow * 21.) as u8,
            255,
        ]);
    }
    canvas.draw_pixmap(
        0,
        0,
        bar.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        None,
    );
    canvas
}

fn save(name: &str, image: &Pixmap) {
    let dir = std::env::var_os("MACDOCK_ISLAND_CAPTURE_DIR")
        .filter(|path| !path.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/island-preview"));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    assert!(crate::gfx::save_png(
        &path.to_string_lossy(),
        image.width(),
        image.height(),
        image.data()
    ));
}

#[test]
fn native_panels_render_with_synthetic_data() {
    // 仅在明确选择本测试并提供环境变量时输出示意图，其他测试不产生文件或切换用户语言。
    let export = std::env::var_os("WINDOCK_ISLAND_PREVIEW").is_some();
    if export {
        crate::i18n::set("zh-CN");
        crate::menubar::WINDOWS_LOGO.store(true, std::sync::atomic::Ordering::Relaxed);
        crate::gfx::load_fonts();
    }
    for (page, step, name) in [
        (Page::Home, 0, "home.png"),
        (Page::Wizard, 0, "appearance.png"),
        (Page::Wizard, 1, "features.png"),
        (Page::Wizard, 2, "access.png"),
        (Page::Approvals, 0, "approval-layout.png"),
        (Page::Settings, 0, "settings.png"),
        (Page::Notifications, 0, "capsule-settings.png"),
        (Page::Quotas, 0, "quotas.png"),
        (Page::Music, 0, "music.png"),
        (Page::Devices, 0, "battery.png"),
        (Page::Home, 1, "light.png"),
        (Page::Home, 3, "glass.png"),
        (Page::Home, 4, "frosted.png"),
    ] {
        if !export && page == Page::Home && step > 1 {
            continue;
        }
        let scale = if export { 1.5 } else { 1. };
        let pixmap = sample_panel(page, step, scale);
        let width = pixmap.width() as f32 / scale;
        assert!(pixmap.height() > 128);
        if page == Page::Home {
            assert!((300.0..400.0).contains(&width));
        } else {
            assert!(width > 400.);
        }
        if export {
            save(name, &pixmap);
            if page == Page::Home && step == 0 {
                // 原有中英文指南引用该文件；现在工具层本身已经列出所有入口。
                save("all-tools.png", &pixmap);
            }
        }
    }
    if export {
        let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() };
        println!("System DPI {dpi}. Preview uses a 1560 DIP menu bar.");
        let idle = band(&[], false, 2.);
        save("idle.png", &idle);
        save("activity.png", &band(&activities(), false, 2.));
        let top = band(&[], true, 1.);
        let home = sample_panel(Page::Home, 0, 1.);
        let mut scene = Pixmap::new(top.width(), top.height() + home.height() + 6).unwrap();
        scene.fill(Color::from_rgba8(0x40, 0x30, 0x28, 255));
        let left = (scene.width() - home.width()) as i32 / 2;
        scene.draw_pixmap(
            left,
            top.height() as i32 - 7,
            home.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        scene.draw_pixmap(
            0,
            0,
            top.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        save("menu-and-island.png", &scene);
    }
}

/// 供选择 Windows 包标识的发行版生成同一枚原生图标。限导出模式，常规用例不会写工作区。
#[test]
fn render_package_marks() {
    if std::env::var_os("WINDOCK_ISLAND_PREVIEW").is_none() {
        return;
    }
    use tiny_skia::{FillRule, Paint};
    for size in [44, 50, 150] {
        let mut icon = Pixmap::new(size, size).unwrap();
        let scale = size as f32 / 100.;
        let mut rect = |x: f32, y: f32, w: f32, h: f32, r: f32, c: [u8; 3]| {
            let mut p = Paint {
                anti_alias: true,
                ..Default::default()
            };
            p.set_color_rgba8(c[2], c[1], c[0], 255);
            icon.fill_path(
                &crate::gfx::rrect(x, y, w, h, r).unwrap(),
                &p,
                FillRule::Winding,
                Transform::from_scale(scale, scale),
                None,
            );
        };
        rect(3., 3., 94., 94., 23., [27, 54, 90]);
        rect(13., 19., 74., 29., 14.5, [6, 15, 29]);
        rect(25., 28., 11., 11., 5.5, [106, 230, 200]);
        rect(44., 31., 29., 5., 2.5, [237, 245, 255]);
        for (i, col) in [[102, 179, 255], [119, 228, 199], [203, 180, 255]]
            .into_iter()
            .enumerate()
        {
            rect(19. + 22. * i as f32, 60., 18., 18., 5., col);
        }
        save(&format!("island-{size}.png"), &icon);
    }
}
