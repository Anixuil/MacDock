//! Export a deterministic native demonstration. No desktop capture, playback or external account.
//! A fresh output directory is required so rerunning a test cannot overwrite a user's recording.
use super::*;
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
};
use tiny_skia::{PixmapPaint, PixmapRef, Transform};

const WIDTH: u32 = 1560;
const HEIGHT: u32 = 720;
const DPI: f32 = 1.25;
const FPS: u64 = 60;

struct Demo {
    bar: Bar,
    music: Summary,
    image: Arc<Pixmap>,
    view: Rc<RefCell<View>>,
    panel: Option<Flyout>,
    exit: Option<Retiring>,
    moving: Overlay,
    mask: Mask,
    surface: Pixmap,
    wall: Pixmap,
}

impl Drop for Demo {
    fn drop(&mut self) {
        if let Some(mut panel) = self.panel.take() {
            panel.close()
        }
    }
}

impl Demo {
    fn new() -> Self {
        let image = sample_artwork();
        let bar = Bar::new(WIDTH as f32 / DPI, DPI, &image);
        let view = view_for(Page::Music, &image, 3);
        let mut wall = synthetic_background((0, 0), WIDTH, HEIGHT).unwrap();
        // The actual menu is translucent. Put a darker band of synthetic wallpaper behind it.
        for c in wall
            .data_mut()
            .chunks_exact_mut(4)
            .take(WIDTH as usize * bar.base.height() as usize)
        {
            for (k, base) in [53, 29, 11].into_iter().enumerate() {
                c[k] = (c[k] as u16 * 27 / 100 + base) as u8;
            }
        }
        Self {
            music: bar.summary.clone(),
            bar,
            image,
            view,
            panel: None,
            exit: None,
            moving: Overlay::default(),
            mask: Mask::default(),
            surface: wall.clone(),
            wall,
        }
    }

    fn transfer(&mut self, panel: &mut Flyout) {
        let source = self
            .bar
            .strip
            .music_anchor()
            .expect("live synthetic strip anchor");
        let target = panel.island_endpoint().expect("visible player endpoint");
        self.mask = self.moving.prepare_offscreen(source, target);
        assert!(self.mask.cover && self.mask.title);
        panel.island_mask(self.mask);
    }

    fn open(&mut self, music: bool) {
        let page = if music { Page::Music } else { Page::Home };
        self.view = view_for(page, &self.image, 3);
        let mut panel = opening(self.view.clone(), DPI, self.bar.anchor(), self.exit.as_mut());
        if music {
            self.transfer(&mut panel);
        }
        self.exit = None;
        self.panel = Some(panel);
        self.bar.update(true, self.mask);
    }

    fn close(&mut self, music: bool) {
        let mut panel = self.panel.take().unwrap();
        if music {
            self.transfer(&mut panel);
        }
        self.exit = panel.retire_island(motion::now(), true);
        assert!(self.exit.is_some());
        self.bar.update(false, self.mask);
    }

    fn navigate(&mut self, back: bool) {
        let window = self.panel.as_mut().unwrap();
        let scroll = if back {
            let mut v = self.view.borrow_mut();
            v.rows.clear();
            v.back().unwrap()
        } else {
            assert!(window.content.preview_island_tool(Page::Music, 0.));
            let mut v = self.view.borrow_mut();
            v.rows = media::sample_rows(self.image.clone(), &v.options);
            0.
        };
        window.refresh_island(
            (WIDTH / 2) as i32,
            (30. * DPI).round() as i32,
            DPI as f64,
            Some(scroll),
            true,
        );
    }

    fn appearance(&mut self, look: &str, material: u8) {
        let mut view = self.view.borrow_mut();
        view.options["look"] = look.into();
        view.options["panel_material"] = material.into();
        drop(view);
        self.panel.as_mut().unwrap().render();
        self.bar.summary.light = Some(look == "light");
        self.bar.update(true, self.mask);
    }

    /// Exercise the native control, then supply its result in memory. No playback
    /// service, permission change, or write to a preference file is involved.
    fn paused_setting(&mut self, step: u8) {
        let w = self.panel.as_mut().unwrap();
        let spot = w.spots.iter().rev().find(|s| (s.h - 38.).abs() < 0.1).unwrap();
        let (s, ox, oy) = w.view;
        let x = ((ox + spot.x + spot.w - 30.) * s).round() as i32;
        let y = ((oy + spot.y + spot.h * 0.5) * s).round() as i32;
        let _ = w.handle(match step {
            0 => FlyEv::Move(x, y),
            1 => FlyEv::Down(x, y),
            2 => FlyEv::Up(x, y),
            _ => FlyEv::Leave,
        });
        if step == 2 {
            let mut v = self.view.borrow_mut();
            assert!(v.intent.take().is_some());
            v.options["always_show"] = true.into();
            v.rows = media::sample_rows(self.image.clone(), &v.options);
            drop(v);
            w.refresh_island(
                (WIDTH / 2) as i32,
                (30. * DPI).round() as i32,
                DPI as f64,
                None,
                true,
            );
        }
    }

    fn advance(&mut self, frame: u64) {
        match frame {
            23 => {
                self.bar.strip.hovered = true;
                self.bar.update(false, self.mask);
            }
            34 => {
                self.bar.strip.pressed = true;
                self.bar.update(false, self.mask);
            }
            39 => {
                self.bar.strip.pressed = false;
                self.open(true);
            }
            84 => self.close(true),
            92 => self.open(true),
            140 => self.close(true),
            169 => {
                self.bar.strip.hovered = false;
                self.bar.summary = state::summarize(&Settings::default(), &[], false);
                self.bar.update(false, self.mask);
            }
            197 => {
                self.bar.strip.hovered = true;
                self.bar.update(false, self.mask);
            }
            215 => self.open(false),
            261 => self.navigate(false),
            309 => self.navigate(true),
            350 => self.close(false),
            360 => {
                self.bar.strip.hovered = false;
                self.bar.update(false, self.mask);
            }
            390 | 460 => {
                self.bar.summary = self.music.clone();
                self.bar.update(false, self.mask);
            }
            414 => {
                self.bar.summary = state::summarize(
                    &Settings::default(),
                    &[
                        Activity::new(Page::Approvals, 100, "Codex  ·  等待审批", 1),
                        Activity::new(Page::Notifications, 10, "示例通知", 3),
                        Activity::new(Page::Music, 20, "海边散步", 1),
                    ],
                    false,
                );
                self.bar.update(false, self.mask);
            }
            489 => self.open(true),
            525 => self.paused_setting(0),
            536 => self.paused_setting(1),
            542 => self.paused_setting(2),
            557 => self.paused_setting(3),
            568 => self.appearance("light", 1),
            612 => self.appearance("dark", 3),
            655 => self.close(true),
            _ => {}
        }
    }

    fn composite(&mut self) {
        let now = motion::now();
        let mut progress = 0.;
        if let Some(panel) = self.panel.as_mut() {
            if panel.animating() {
                panel.anim_tick();
            }
            progress = panel.island_progress(now);
            if !panel.island_moving() && self.moving.active() {
                panel.island_mask(Mask::default());
                self.moving.clear();
                self.mask = Mask::default();
                self.bar.strip.set_handoff(self.mask);
            }
        } else if let Some(exit) = self.exit.as_mut() {
            progress = exit.progress(now);
            if !exit.tick(now) {
                self.exit = None;
                self.moving.clear();
                self.mask = Mask::default();
                self.bar.strip.set_handoff(self.mask);
            }
        }
        self.surface.data_mut().copy_from_slice(self.wall.data());
        let band = self.bar.pixels();
        self.surface.draw_pixmap(
            0,
            0,
            band.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        let layer = self
            .panel
            .as_mut()
            .and_then(|w| w.surface.as_mut().map(|s| (w.pos, s)))
            .or_else(|| self.exit.as_mut().map(|e| (e.pos, &mut e.surface)));
        if let Some(((x, y), s)) = layer {
            let (w, h) = (s.w, s.h);
            assert!(
                x >= 0 && y >= 0 && x + w as i32 <= WIDTH as i32 && y + h as i32 <= HEIGHT as i32,
                "out of frame {x} {y} {w} {h}"
            );
            let p = PixmapRef::from_bytes(s.bytes(), w, h).unwrap();
            self.surface
                .draw_pixmap(x, y, p, &PixmapPaint::default(), Transform::identity(), None);
        }
        if self.moving.active() {
            assert!(self.moving.paint_at(&mut self.surface.as_mut(), progress, (0, 0)));
        }
    }

    fn save(&self, directory: &Path, frame: u64) {
        let file = directory.join(format!("frame-{frame:03}.png"));
        assert!(gfx::save_png(
            &file.to_string_lossy(),
            WIDTH,
            HEIGHT,
            self.surface.data()
        ));
    }
}

#[test]
#[ignore = "Explicit opt-in. Writes native offscreen transition frames from synthetic data only."]
fn native_motion_sequence() {
    assert_eq!(std::env::var("WINDOCK_ISLAND_PREVIEW").as_deref(), Ok("1"));
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/island-motion")
        .join(format!("preview-{}", std::process::id()));
    fs::create_dir_all(dir.parent().unwrap()).unwrap();
    fs::create_dir(&dir).unwrap();
    eprintln!("Synthetic motion output {}", dir.display());
    crate::i18n::set("zh-CN");
    crate::menubar::WINDOWS_LOGO.store(true, std::sync::atomic::Ordering::Relaxed);
    gfx::load_fonts();
    let samples = [
        0, 34, 39, 41, 43, 45, 48, 52, 65, 87, 91, 92, 95, 100, 124, 144, 148, 155, 189, 213, 221, 249, 261,
        264, 268, 273, 287, 310, 312, 315, 320, 330, 354, 379, 403, 418, 437, 479, 489, 514, 532, 541, 546,
        555, 568, 571, 591, 612, 616, 632, 654, 660, 681,
    ];
    let capture = std::env::var("WINDOCK_ISLAND_VIDEO").as_deref() == Ok("1");
    let mut stream = capture.then(|| BufWriter::new(File::create_new(dir.join("native.bgra")).unwrap()));
    let t = Instant::now();
    let mut demo = with_time(t, Demo::new);
    for index in 0..690 {
        if !capture
            && !samples.contains(&index)
            && !matches!(
                index,
                23 | 39
                    | 84
                    | 92
                    | 140
                    | 169
                    | 197
                    | 215
                    | 261
                    | 309
                    | 350
                    | 360
                    | 390
                    | 414
                    | 460
                    | 489
                    | 525
                    | 536
                    | 542
                    | 557
                    | 568
                    | 612
                    | 655
            )
        {
            continue;
        }
        let at = t + Duration::from_millis(640) + Duration::from_secs_f64(index as f64 / FPS as f64);
        with_time(at, || {
            demo.advance(index);
            demo.composite();
            if samples.contains(&index) {
                demo.save(&dir, index);
            }
            if let Some(raw) = &mut stream {
                raw.write_all(demo.surface.data()).unwrap();
            }
        });
    }
    if let Some(raw) = &mut stream {
        raw.flush().unwrap();
    }
    assert!(demo.exit.is_none() && demo.panel.is_none() && !demo.moving.active());
}
