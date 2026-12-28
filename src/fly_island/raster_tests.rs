//! Pixel and input checks use the same synthetic background on both sides.
use super::*;
use crate::flyout::{control_preview, pointer_preview};
use tiny_skia::Pixmap;

/// 单独指定 WINDOCK_TOOL_MENU_PREVIEW=zh-CN、en 或 id 时，才在临时目录导出合成画面。
#[test]
fn compact_menu_labels_fit_native_tool_targets() {
    let export = std::env::var("WINDOCK_TOOL_MENU_PREVIEW")
        .ok()
        .filter(|s| matches!(s.as_str(), "zh-CN" | "en" | "id"));
    if let Some(lang) = &export {
        crate::i18n::set(lang);
        crate::gfx::load_fonts();
    }
    for look in ["dark", "light"] {
        let mut view = View::new(Page::Home, Opening::Manual, false);
        view.options = serde_json::json!({"enabled": true, "look": look, "motion_off": true});
        view.tools = crate::island::state::tool_order(&view.options);
        let mut panel = IslandPanel::new(Rc::new(RefCell::new(view)));
        for scale in [1., 1.25, 1.5, 2.] {
            let (image, hits) = control_preview(&mut panel, scale);
            let tools = &hits[panel.first_content..];
            assert_eq!(
                panel.tool_columns,
                tools.iter().take_while(|s| s.y == tools[0].y).count()
            );
            let font = crate::gfx::Font {
                face: crate::gfx::ui_face(),
                px: (TOOL_TEXT_SIZE * scale).round() as i32,
                weight: 500,
            };
            for (&page, spot) in panel.view.borrow().tools.iter().zip(tools) {
                let width = crate::gfx::measure(handoff::name(page), font).0 as f32 / scale;
                assert!(width <= spot.w - 8., "{page:?} at {scale}x needs {width} DIP");
            }
            if let Some(lang) = export.as_deref().filter(|_| scale == 1.5) {
                let dir = std::env::temp_dir().join(format!("windock-tools-{}", std::process::id()));
                std::fs::create_dir_all(&dir).unwrap();
                let path = dir.join(format!("{lang}-{look}.png"));
                assert!(crate::gfx::save_png(
                    &path.to_string_lossy(),
                    image.width(),
                    image.height(),
                    image.data()
                ));
                println!("{}", path.display());
            }
        }
    }
}

struct Layer {
    legacy: bool,
    blank: Vec<u8>,
    height: f32,
    limit: usize,
    split: Option<(f32, f32)>,
}

fn contents(ui: &mut Ui) {
    ui.fill(0., 0., 180., 115., 0., (196, 125, 35, 233));
    let hot = ui.hit(2, 0., 4., 49., 26.);
    ui.hit(3, 46., 40., 110., 77.);
    ui.hit(4, 172., 10., 10., 12.);
    if hot {
        ui.circle(25., 20., 5., (67, 120, 221, 255));
    }
}

impl Content for Layer {
    fn width(&self) -> f32 {
        216. + 2. * MARGIN
    }
    fn padding(&self) -> (f32, f32) {
        (0., 0.)
    }
    fn draw(&mut self, ui: &mut Ui) -> f32 {
        ui.fill(0., 0., 206., 124., 0., (24, 37, 63, 255));
        ui.hit(1, 0., 0., 4., 4.);
        let clip = (6.25, 8.75, 142.5, self.height);
        if self.legacy {
            ui.layer(clip.0, clip.1, clip.2, clip.3, 0.68, 1., [0.; 4], contents);
        } else {
            let split = self.split;
            ui.island_layer(&mut self.blank, self.limit, clip, 0.68, |ui| {
                contents(ui);
                split
            });
        }
        124.
    }
}

#[test]
fn recycled_layers_match_fresh_pixels_clipped_hits_and_pointer_filters() {
    let mut panel = Layer {
        legacy: false,
        blank: Vec::new(),
        height: 95.,
        limit: ROW_BUFFER_LIMIT,
        split: None,
    };
    let bounds = |hits: Vec<Spot>| {
        hits.into_iter()
            .map(|h| (h.id, h.x, h.y, h.w, h.h))
            .collect::<Vec<_>>()
    };
    let mut allocation = None;
    for (scale, height, pointer) in [
        (2., 95., (25., 20.)),
        (1.25, 70.5, (2., 15.)),
        (1., 0., (12., 20.)),
        (1.5, 33., (25., 20.)),
    ] {
        panel.height = height;
        panel.legacy = true;
        let (original, hits) = pointer_preview(&mut panel, scale, Some(pointer), None);
        panel.legacy = false;
        let (current, next) = pointer_preview(&mut panel, scale, Some(pointer), None);
        assert!(original.data() == current.data(), "pixel mismatch at {scale}x");
        assert_eq!(bounds(hits), bounds(next));
        assert!(panel.blank.iter().all(|&v| v == 0));
        let ptr = panel.blank.as_ptr();
        assert_eq!(*allocation.get_or_insert(ptr), ptr);
    }
    panel.blank = Vec::new();
    panel.limit = 32;
    control_preview(&mut panel, 1.);
    assert_eq!(panel.blank.capacity(), 0);
}

fn sample(image: &Pixmap, x: u32, y: u32) -> [u8; 4] {
    let index = ((y + MARGIN as u32) * image.width() + x + MARGIN as u32) as usize * 4;
    image.data()[index..index + 4].try_into().unwrap()
}

#[test]
fn a_partial_reveal_fades_the_entire_upper_card_without_cutting_its_contents() {
    let mut panel = Layer {
        legacy: false,
        blank: Vec::new(),
        height: 95.,
        limit: ROW_BUFFER_LIMIT,
        split: None,
    };
    let all = control_preview(&mut panel, 1.).0;
    for alpha in [0., 0.25, 0.6, 1.] {
        panel.split = Some((60., alpha));
        let image = control_preview(&mut panel, 1.).0;
        assert_eq!(sample(&image, 66, 15), sample(&image, 66, 53));
        assert_eq!(sample(&image, 66, 73), sample(&all, 66, 73));
        assert_eq!(sample(&image, 66, 25) == sample(&all, 66, 25), alpha == 1.);
        assert!(panel.blank.iter().all(|&v| v == 0));
    }
}

struct Artwork {
    source: Pixmap,
    legacy: bool,
    opacity: f32,
}

impl Content for Artwork {
    fn width(&self) -> f32 {
        430. + 2. * MARGIN
    }
    fn padding(&self) -> (f32, f32) {
        (0., 0.)
    }
    fn draw(&mut self, ui: &mut Ui) -> f32 {
        ui.fill(0., 0., 430., 250., 0., (29, 46, 82, 255));
        let frame = (-10., 10., 450., 230.);
        let clip = (18., 16., 396., 218.);
        if self.legacy {
            ui.layer(clip.0, clip.1, clip.2, clip.3, self.opacity, 1., [0.; 4], |ui| {
                ui.image_rounded(&self.source, frame.0, frame.1, frame.2, frame.3, clip, 18.);
            });
        } else {
            ui.island_image_rounded(&self.source, frame, clip, 18., self.opacity);
        }
        250.
    }
}

#[test]
fn large_rounded_images_preserve_transparent_pixels_and_partial_opacity() {
    let mut source = Pixmap::new(450, 230).unwrap();
    for (index, px) in source.data_mut().chunks_exact_mut(4).enumerate() {
        let c = match index % 450 {
            0..=149 => [0, 0, 0, 0],
            150..=299 => [53, 89, 110, 128],
            _ => [213, 155, 63, 255],
        };
        px.copy_from_slice(&c);
    }
    let mut panel = Artwork {
        source,
        legacy: false,
        opacity: 0.,
    };
    let base = control_preview(&mut panel, 1.).0;
    for amount in [0.37, 1.] {
        panel.opacity = amount;
        panel.legacy = true;
        let reference = control_preview(&mut panel, 1.).0;
        panel.legacy = false;
        let current = control_preview(&mut panel, 1.).0;
        // Clear part of the source, the outside of the round corner, and the crop boundary.
        for (x, y) in [(49, 87), (413, 16), (414, 122)] {
            assert_eq!(sample(&current, x, y), sample(&base, x, y));
        }
        for (x, y) in [(197, 110), (345, 113), (402, 20), (392, 16)] {
            let a = sample(&reference, x, y);
            let b = sample(&current, x, y);
            assert!(
                a.iter().zip(b).all(|(&v, w)| v.abs_diff(w) <= 3),
                "at {x},{y} opacity {amount}: {a:?} vs {b:?}"
            );
        }
        assert_ne!(sample(&current, 197, 110), sample(&base, 197, 110));
    }
}
