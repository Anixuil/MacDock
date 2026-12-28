//! Synthetic, fixed-clock CPU preview. All pixels come from this fixture.
//! The encoded frame rate describes the video, not measured desktop performance.

use super::{group_progress, raster, shape_toward, smooth, Playhead, Pour, R};
use crate::gfx;
use std::io::{self, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tiny_skia::{Color, FillRule, IntRect, Paint, Pixmap, Transform};

const W: u32 = 960;
const H: u32 = 600;
const FPS: usize = 60;
const MOTION: usize = FPS / 2;
const WINDOW: R = R { x: 84., y: 78., w: 576., h: 384. };
const ICON: R = R { x: 631., y: 524., w: 46., h: 46. };

fn rect(pm: &mut Pixmap, xy: (i32, i32), size: (i32, i32), radius: f32, rgb: u32, alpha: u8) {
    let [_, r, g, b] = rgb.to_be_bytes();
    let path = gfx::rrect(xy.0 as f32, xy.1 as f32, size.0 as f32, size.1 as f32, radius).unwrap();
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(b, g, r, alpha));
    pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
}

fn label(pm: &mut Pixmap, s: &str, x: i32, y: i32, px: i32, rgb: u32) {
    let [_, r, g, b] = rgb.to_be_bytes();
    let font = gfx::Font { face: "Microsoft YaHei UI", px: 2 * px, weight: 600 };
    let text = gfx::panel_text(s, font, (r, g, b)).unwrap();
    gfx::blit_over(&mut pm.as_mut(), &text, x, y);
}

fn dots(pm: &mut Pixmap, x: i32, y: i32) {
    for (i, color) in [0xff695e, 0xffbc45, 0x3bcc7b].into_iter().enumerate() {
        rect(pm, (x + i as i32 * 17, y), (11, 11), 5.5, color, 255);
    }
}

fn blend(a: u32, b: u32, fraction: f64) -> u32 {
    let t = smooth(fraction);
    let mut color = 0;
    for shift in [0, 8, 16] {
        let channel = |c: u32| ((c >> shift) & 255) as f64;
        color |= ((channel(a) + (channel(b) - channel(a)) * t).round() as u32) << shift;
    }
    color
}

fn art(width: u32, height: u32, color: impl Fn(f64, f64) -> u32) -> Pixmap {
    let mut pm = Pixmap::new(width, height).unwrap();
    for (i, px) in pm.data_mut().chunks_exact_mut(4).enumerate() {
        let u = (i as u32 % width) as f64 / width as f64;
        let v = (i as u32 / width) as f64 / height as f64;
        px.copy_from_slice(&(color(u, v) | 0xff00_0000).to_le_bytes());
    }
    pm
}

fn sunset(u: f64, v: f64) -> u32 {
    let mut c = blend(0xb14b76, 0xffc173, v / 0.63);
    let sun = ((u - 0.68) * 548.).hypot((v - 0.40) * 290.);
    c = blend(c, 0xffefbd, 47. - sun);
    if v >= 0.62 {
        let ripple = 0.015 * (v * 230.).sin() + 0.035 * (v * 101.).cos();
        c = blend(0xf39376, 0x754a80, (v - 0.62) / 0.4);
        c = blend(c, 0xffda91, (0.12 + ripple - (u - 0.68).abs()) * 9.);
    }
    for (n, shade) in [0xad5265, 0x743f69, 0x392e59, 0x191f40].into_iter().enumerate() {
        let i = n as f64;
        let ridge = 0.27 + i * 0.145 + 0.53 * u + 0.04 * (u * 16. + i * 3.).sin()
            + 0.019 * (u * 38. + i).cos() + 0.005 * (u * 97.).sin();
        let right = 0.39 + 1.65 * (1. - u) + i * 0.14 + 0.024 * (u * 51. + i).sin();
        c = blend(c, shade, (v - ridge.min(right)) * 220.);
    }
    c
}

fn desktop() -> (Pixmap, Pixmap) {
    let mut base = art(W, H, |u, v| {
        let wave = v + 0.19 * (4.7 * u + 0.7).sin() - 0.20 * u;
        let sky = blend(0x19254f, 0x5787bd, u * 0.75 + v * 0.65);
        let curl = blend(0x60b8c2, 0x22487e, wave * 1.3);
        let c = blend(sky, curl, (wave - 0.14) * 8.);
        blend(c, blend(0x5475b8, 0x162b59, v), (wave - 0.56 - 0.13 * u) * 18.)
    });
    rect(&mut base, (0, 0), (960, 35), 0., 0x0b1534, 110);
    label(&mut base, "WinDock", 21, 7, 16, 0xffffff);
    label(&mut base, "窗口收放", 114, 9, 13, 0xdfe9ff);
    label(&mut base, "离屏预览  ·  60 帧/秒", 806, 9, 13, 0xffffff);

    let (shadow, x, y) = gfx::rrect_shadow(455., 138., 422., 300., 16., 24., (8, 16, 47, 110)).unwrap();
    gfx::blit_over(&mut base.as_mut(), &shadow, x as i32, y as i32);
    rect(&mut base, (455, 127), (422, 300), 16., 0x1b2134, 255);
    dots(&mut base, 474, 144);
    label(&mut base, "海边的一天", 485, 188, 25, 0xffecbe);
    for (i, (name, time)) in [("乘船去小岛", "09:00"), ("沿海岸徒步", "14:30"), ("去灯塔看日落", "18:20")].into_iter().enumerate() {
        let y = 249 + i as i32 * 53;
        rect(&mut base, (486, y + 7), (10, 10), 5., 0xffbb73, 255);
        label(&mut base, name, 511, y, 16, 0xf2f6ff);
        label(&mut base, time, 789, y, 16, 0x99b7de);
        rect(&mut base, (486, y + 37), (358, 1), 0., 0xffffff, 26);
    }

    rect(&mut base, (268, 510), (424, 76), 24., 0xffffff, 112);
    rect(&mut base, (269, 511), (422, 74), 23., 0x172953, 87);
    for (i, color) in [0x4d92ff, 0x955fee, 0x0ab399, 0xf7a140, 0xdd5886, 0x287db8, 0xee735b].into_iter().enumerate() {
        let x = 283 + 58 * i as i32;
        rect(&mut base, (x, 524), (46, 46), 12., color, 255);
        match i {
            0 => for j in 0..4 {
                rect(&mut base, (x + 10 + j % 2 * 14, 534 + j / 2 * 14), (12, 12), 4., 0xffffff, 240);
            },
            1 | 5 => for (j, h) in (if i == 1 { [9, 21, 30, 17, 8] } else { [8, 13, 17, 22, 28] }).into_iter().enumerate() {
                rect(&mut base, (x + 9 + j as i32 * 6, 547 - h / 2), (4, h), 2., 0xffffff, 235);
            },
            2 | 4 => {
                rect(&mut base, (x + 9, 533), (28, 28), 14., 0xffffff, 236);
                rect(&mut base, (x + 14, if i == 2 { 538 } else { 533 }), (18, 18), 9., color, 255);
            }
            3 => for j in 0..3 {
                rect(&mut base, (x + 10, 537 + j * 8), (26 - j * 3, 4), 2., 0xffffff, 245);
            },
            _ => {
                rect(&mut base, (x + 15, 532), (16, 16), 8., 0xffeb9b, 255);
                rect(&mut base, (x + 5, 551), (36, 4), 2., 0x332d5f, 255);
                rect(&mut base, (x + 10, 558), (26, 4), 2., 0x332d5f, 255);
            }
        }
        if i == 3 || i == 6 { rect(&mut base, (x + 21, 576), (4, 4), 2., 0xffffff, 240); }
    }

    // The CPU path takes an opaque rectangular snapshot, including the pixels
    // behind the rounded corners. All such pixels here are from the fixture.
    let mut front = base.clone_rect(IntRect::from_xywh(WINDOW.x as i32, WINDOW.y as i32,
        WINDOW.w as u32, WINDOW.h as u32).unwrap()).unwrap();
    rect(&mut front, (0, 0), (576, 384), 15., 0xfffcf6, 255);
    dots(&mut front, 18, 17);
    label(&mut front, "海岸相册", 257, 12, 15, 0x282b43);
    gfx::blit_over(&mut front.as_mut(), &art(548, 290, sunset), 14, 45);
    label(&mut front, "海湾日落", 22, 349, 15, 0x36334b);
    label(&mut front, "01  /  03", 495, 349, 14, 0x746c83);
    (base, front)
}

fn render(mut stream: impl Write, still: &Path) -> io::Result<()> {
    let (base, image) = desktop();
    let mut original = base.clone();
    gfx::blit_over(&mut original.as_mut(), &image, WINDOW.x as i32, WINDOW.y as i32);
    let mut layer = Pixmap::new(W, H).unwrap();
    let mut frame = base.clone();
    let full = u64::from(image.width()) * u64::from(image.height()) * 255;
    for restore in [false, true] {
        let mut head = Playhead::new();
        let mut previous = if restore { 0 } else { full };
        for tick in 0..=MOTION {
            let (_, progress) = group_progress(&mut head, tick as f64 / FPS as f64, 0.5, restore);
            let rows = shape_toward(WINDOW, ICON, progress, Pour::Down);
            raster(layer.data_mut(), W as usize, 0., 0., W as usize, H as usize, &rows, &image);
            let coverage: u64 = layer.data().chunks_exact(4).map(|p| p[3] as u64).sum();
            let rebound = if restore { previous.saturating_sub(coverage) } else { coverage.saturating_sub(previous) };
            assert!(rebound < full / 100, "window coverage reversed at tick {tick}");
            previous = coverage;
            frame.data_mut().copy_from_slice(base.data());
            gfx::over_sparse(frame.data_mut(), layer.data());
            if tick == 0 || tick == MOTION {
                let hidden = restore == (tick == 0);
                assert_eq!(coverage, if hidden { 0 } else { full });
                assert!(frame.data() == if hidden { base.data() } else { original.data() });
            }
            if !restore && tick == MOTION / 2 {
                assert!(gfx::save_png(still.to_str().unwrap(), W, H, frame.data()));
            }
            let repeat = match (restore, tick) {
                (false, 0) => 36,
                (true, 0) => 42,
                (true, MOTION) => 43,
                _ => 1,
            };
            for _ in 0..repeat { stream.write_all(frame.data())?; }
        }
    }
    Ok(())
}

#[test]
#[ignore = "opt in with MACDOCK_PREVIEW_FFMPEG set to the absolute ffmpeg executable"]
fn synthetic_genie_round_trip() {
    let encoder = PathBuf::from(std::env::var_os("MACDOCK_PREVIEW_FFMPEG").expect("specify the ffmpeg executable"));
    assert!(encoder.is_absolute() && encoder.is_file());
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    std::fs::create_dir_all(&out).unwrap();
    let video = out.join("genie-preview.mp4");
    let still = out.join("genie-preview-mid.png");
    let mut child = Command::new(encoder)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "bgra",
               "-s", "960x600", "-framerate", "60", "-i", "pipe:0", "-an",
               "-c:v", "libx264", "-threads", "2", "-crf", "16", "-pix_fmt", "yuv420p",
               "-movflags", "+faststart"])
        .arg(&video).stdin(Stdio::piped()).spawn().unwrap();
    let stream = child.stdin.take().unwrap();
    let result = std::panic::catch_unwind(|| render(stream, &still));
    let status = child.wait().unwrap();
    result.unwrap_or_else(|e| std::panic::resume_unwind(e)).unwrap();
    assert!(status.success(), "ffmpeg exited with {status}");
    eprintln!("Synthetic Genie preview, 180 frames, 60 fps: {}", video.display());
}
