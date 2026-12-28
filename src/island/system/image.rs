//! Physical-pixel editing. Pixel order follows gfx::Surface (opaque BGRA).
use tiny_skia::{
    FillRule, IntRect, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PixmapPaint, Rect, Stroke, Transform,
};

// Limit a single bitmap to 160 MiB, including virtual-desktop and scrolling captures.
pub(super) const MAX_PIXELS: u64 = 40 * 1024 * 1024;
pub(super) fn fits(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && w <= 32768 && h <= 65535 && w as u64 * h as u64 <= MAX_PIXELS
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub fn clamp(self, w: u32, h: u32) -> Self {
        Self {
            x: self.x.clamp(0, w as i32 - 1),
            y: self.y.clamp(0, h as i32 - 1),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Area {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Area {
    /// Inclusive endpoints, including selections dragged towards the top-left.
    pub fn between(a: Point, b: Point) -> Self {
        Self {
            x: a.x.min(b.x),
            y: a.y.min(b.y),
            w: a.x.abs_diff(b.x).saturating_add(1),
            h: a.y.abs_diff(b.y).saturating_add(1),
        }
    }

    pub fn crop(self, pixels: &Pixmap) -> Option<Pixmap> {
        pixels.clone_rect(IntRect::from_xywh(self.x, self.y, self.w, self.h)?)
    }

    pub fn relative(self, point: Point) -> Point {
        Point {
            x: point.x - self.x,
            y: point.y - self.y,
        }
    }

    pub fn fit(self, w: u32, h: u32, zoom: f64) -> Self {
        let factor = (self.w as f64 / w as f64).min(self.h as f64 / h as f64).min(zoom);
        let w = (factor * w as f64).round().max(1.) as u32;
        let h = (factor * h as f64).round().max(1.) as u32;
        Self {
            x: self.x + (self.w - w) as i32 / 2,
            y: self.y + (self.h - h) as i32 / 2,
            w,
            h,
        }
    }

    /// Map a pointer from a letterboxed preview to the original bitmap.
    pub fn pixel(self, pos: Point, image: &Pixmap, dragging: bool) -> Option<Point> {
        let p = self.relative(pos);
        if !dragging && (p.x < 0 || p.y < 0 || p.x >= self.w as i32 || p.y >= self.h as i32) {
            return None;
        }
        let map = |v: i32, src: u32, dst: u32| {
            (v.max(0).min(src.saturating_sub(1) as i32) as i64 * dst.saturating_sub(1) as i64
                / src.saturating_sub(1).max(1) as i64) as i32
        };
        Some(Point {
            x: map(p.x, self.w, image.width()),
            y: map(p.y, self.h, image.height()),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tool {
    Pen,
    Box,
    Ellipse,
    Arrow,
    Mosaic,
    Blur,
    Text,
}

pub(super) const COLORS: [(u8, u8, u8); 6] = [
    (255, 69, 58),
    (255, 214, 10),
    (48, 209, 88),
    (10, 132, 255),
    (255, 255, 255),
    (20, 20, 22),
];

pub(super) struct Mark {
    pub tool: Tool,
    pub color: usize,
    pub width: u32,
    pub points: Vec<Point>,
    pub text: String,
    overlays: Vec<(Point, Pixmap)>,
}

impl Mark {
    pub fn start(tool: Tool, color: usize, width: u32, at: Point) -> Self {
        Self {
            tool,
            color,
            width: width.max(1),
            points: vec![at],
            text: String::new(),
            overlays: Vec::new(),
        }
    }

    pub fn extend(&mut self, point: Point) {
        if self.points.last() == Some(&point) {
            return;
        }
        if self.tool != Tool::Pen || self.points.len() >= 32_768 {
            self.points
                .truncate(if self.tool == Tool::Pen { 32_767 } else { 1 });
        }
        self.points.push(point);
    }

    fn draw(&self, image: &mut Pixmap) {
        if !self.overlays.is_empty() {
            for (position, label) in &self.overlays {
                image.draw_pixmap(
                    position.x,
                    position.y,
                    label.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
            }
            return;
        }
        let a = self.points[0].clamp(image.width(), image.height());
        let b = self
            .points
            .last()
            .copied()
            .unwrap_or(a)
            .clamp(image.width(), image.height());
        let area = Area::between(a, b);
        let (r, g, blue) = COLORS[self.color % COLORS.len()];
        if self.tool == Tool::Text {
            let font = crate::gfx::Font {
                face: crate::gfx::ui_face(),
                px: (self.width * 4 + 11).min(165) as i32,
                weight: 600,
            };
            if let Some(label) = crate::gfx::text_ex(&self.text, font, (r, g, blue)) {
                image.draw_pixmap(
                    a.x,
                    a.y,
                    label.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
            }
            return;
        }
        if self.tool == Tool::Mosaic || self.tool == Tool::Blur {
            // Confine the filter to selected pixels. Never sample outside the saved region.
            if let Some(mut part) = area.crop(image) {
                if self.tool == Tool::Blur {
                    crate::gfx::blur(&mut part, (self.width * 3).min(60) as f32);
                } else {
                    mosaic(&mut part, (self.width * 4).clamp(6, 100) as usize);
                }
                image.draw_pixmap(
                    area.x,
                    area.y,
                    part.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
            }
            return;
        }
        let mut ink = Paint::default();
        ink.set_color_rgba8(blue, g, r, 255);
        let width = self.width as f32;
        let stroke = Stroke {
            width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        let mut p = PathBuilder::new();
        let (x, y) = (a.x as f32 + 0.5, a.y as f32 + 0.5);
        if a == b && self.points.len() <= 2 {
            if let Some(dot) = PathBuilder::from_circle(x, y, width / 2.) {
                image.fill_path(&dot, &ink, FillRule::Winding, Transform::identity(), None);
            }
            return;
        }
        match self.tool {
            Tool::Box | Tool::Ellipse => {
                let Some(rect) = Rect::from_xywh(area.x as f32, area.y as f32, area.w as f32, area.h as f32)
                else {
                    return;
                };
                if self.tool == Tool::Box {
                    p.push_rect(rect);
                } else {
                    p.push_oval(rect);
                }
            }
            Tool::Arrow => {
                let (bx, by) = (b.x as f32 + 0.5, b.y as f32 + 0.5);
                let theta = (by - y).atan2(bx - x);
                let length = (width * 4.).max(11.).min((by - y).hypot(bx - x) * 0.7);
                p.move_to(x, y);
                p.line_to(bx, by);
                for angle in [theta - 0.48, theta + 0.48] {
                    p.move_to(bx, by);
                    p.line_to(bx - angle.cos() * length, by - angle.sin() * length);
                }
            }
            Tool::Pen => {
                p.move_to(x, y);
                for v in &self.points[1..] {
                    p.line_to(v.x as f32 + 0.5, v.y as f32 + 0.5);
                }
            }
            _ => return,
        }
        if let Some(path) = p.finish() {
            image.stroke_path(&path, &ink, &stroke, Transform::identity(), None);
        }
    }
}

pub(super) struct Editor {
    original: Pixmap,
    pub image: Pixmap,
    done: Vec<Mark>,
    redo: Vec<Mark>,
    pub tool: Tool,
    pub color: usize,
    pub thickness: u32,
    pub draft: Option<Mark>,
    flattened: bool,
}

impl Editor {
    pub fn new(image: Pixmap) -> Self {
        Self {
            original: image.clone(),
            image,
            done: Vec::new(),
            redo: Vec::new(),
            tool: Tool::Box,
            color: 0,
            thickness: 3,
            draft: None,
            flattened: false,
        }
    }

    pub fn begin(&mut self, pos: Point) {
        self.draft = Some(Mark::start(self.tool, self.color, self.thickness, pos));
    }

    /// During dragging, restrict the preview to the visible canvas. A long
    /// screenshot must not allocate/copy the entire scroll result on every
    /// pointer movement. The actual mark is applied at source resolution.
    pub fn preview(&self, display: Area) -> Option<Pixmap> {
        let d = self.draft.as_ref()?;
        let mut preview = Pixmap::new(display.w, display.h)?;
        let sx = display.w as f32 / self.image.width() as f32;
        let sy = display.h as f32 / self.image.height() as f32;
        let paint = PixmapPaint {
            quality: tiny_skia::FilterQuality::Bilinear,
            ..Default::default()
        };
        preview.draw_pixmap(
            0,
            0,
            self.image.as_ref(),
            &paint,
            Transform::from_scale(sx, sy),
            None,
        );
        let map = |p: Point| {
            Point {
                x: (p.x as f32 * sx).round() as i32,
                y: (p.y as f32 * sy).round() as i32,
            }
            .clamp(display.w, display.h)
        };
        let mut scaled = Mark::start(
            d.tool,
            d.color,
            (d.width as f32 * sx.min(sy)).round() as u32,
            map(d.points[0]),
        );
        scaled.points.extend(d.points[1..].iter().copied().map(map));
        scaled.draw(&mut preview);
        Some(preview)
    }

    pub fn apply(&mut self) {
        if let Some(mark) = self.draft.take() {
            if mark.tool == Tool::Text && mark.overlays.is_empty() && mark.text.trim().is_empty() {
                return;
            }
            // Keep captions as small rasters. Flatten the oldest operations
            // when either the stroke count or the raster budget is reached.
            let bytes = |entry: &Mark| entry.overlays.iter().map(|(_, m)| m.data().len()).sum::<usize>();
            let mut memory = bytes(&mark) + self.done.iter().map(bytes).sum::<usize>();
            while !self.done.is_empty() && (self.done.len() >= 128 || memory > 32 * 1024 * 1024) {
                let oldest = self.done.remove(0);
                memory = memory.saturating_sub(bytes(&oldest));
                oldest.draw(&mut self.original);
                self.flattened = true;
            }
            mark.draw(&mut self.image);
            self.done.push(mark);
            self.redo.clear();
        }
    }

    pub fn overlay(&mut self, labels: Vec<(Point, Pixmap)>) {
        if labels.is_empty() {
            return;
        }
        let mut mark = Mark::start(Tool::Text, 0, 1, Point::default());
        mark.overlays = labels;
        self.draft = Some(mark);
        self.apply();
    }

    pub fn undo(&mut self) {
        if self.draft.take().is_some() {
            return;
        }
        if let Some(mark) = self.done.pop() {
            self.redo.push(mark);
            self.image.data_mut().copy_from_slice(self.original.data());
            for m in &self.done {
                m.draw(&mut self.image);
            }
        }
    }

    pub fn redo(&mut self) {
        if let Some(m) = self.redo.pop() {
            m.draw(&mut self.image);
            self.done.push(m);
        }
    }

    pub fn clean(&self) -> bool {
        !self.flattened && self.done.is_empty() && self.draft.is_none()
    }
}

fn mosaic(img: &mut Pixmap, block: usize) {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let bytes = img.data_mut();
    for top in (0..h).step_by(block) {
        let y2 = (top + block).min(h);
        for left in (0..w).step_by(block) {
            let x2 = (left + block).min(w);
            let mut sum = [0u32; 3];
            for y in top..y2 {
                for rgb in bytes[(y * w + left) * 4..(y * w + x2) * 4].chunks_exact(4) {
                    for ch in 0..3 {
                        sum[ch] += rgb[ch] as u32;
                    }
                }
            }
            let n = ((y2 - top) * (x2 - left)) as u32;
            for y in top..y2 {
                for rgb in bytes[(y * w + left) * 4..(y * w + x2) * 4].chunks_exact_mut(4) {
                    for ch in 0..3 {
                        rgb[ch] = (sum[ch] / n) as u8;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_a_tall_image_allocates_a_viewport_preview_and_keeps_the_source() {
        let mut image = Pixmap::new(180, 3000).unwrap();
        image.fill(tiny_skia::Color::WHITE);
        let mut editor = Editor::new(image.clone());
        editor.begin(Point { x: 20, y: 190 });
        editor.draft.as_mut().unwrap().extend(Point { x: 120, y: 2500 });
        let preview = editor
            .preview(Area {
                x: 10,
                y: 12,
                w: 18,
                h: 300,
            })
            .unwrap();
        assert_eq!((preview.width(), preview.height()), (18, 300));
        assert_eq!(editor.image.data(), image.data());
        editor.apply();
        assert_ne!(editor.image.data(), image.data());
    }

    #[test]
    fn all_translation_rows_undo_and_redo_as_one_layer() {
        let mut canvas = Pixmap::new(16, 12).unwrap();
        canvas.fill(tiny_skia::Color::WHITE);
        let mut edit = Editor::new(canvas.clone());
        let mut patch = Pixmap::new(4, 2).unwrap();
        patch.fill(tiny_skia::Color::BLACK);
        edit.overlay(vec![
            (Point { x: 1, y: 2 }, patch.clone()),
            (Point { x: 1, y: 7 }, patch),
        ]);
        let altered = edit.image.clone();
        assert_ne!(altered.data(), canvas.data());
        edit.undo();
        assert!(edit.clean());
        assert_eq!(canvas.data(), edit.image.data());
        edit.redo();
        assert_eq!(altered.data(), edit.image.data());
    }

    #[test]
    fn reverse_drag_includes_both_pixels_and_scales_back() {
        let rect = Area::between(Point { x: 20, y: 17 }, Point { x: 2, y: 1 });
        assert_eq!(
            rect,
            Area {
                x: 2,
                y: 1,
                w: 19,
                h: 17
            }
        );
        let img = Pixmap::new(1024, 768).unwrap();
        assert_eq!(
            rect.pixel(Point { x: 20, y: 17 }, &img, false),
            Some(Point { x: 1023, y: 767 })
        );
        assert!(rect.pixel(Point { x: 1, y: 2 }, &img, false).is_none());
        assert!(fits(7680, 4320));
        assert!(!fits(u32::MAX, 2));
    }

    #[test]
    fn markup_undo_redo_is_exact_and_preserves_bgra() {
        let mut source = Pixmap::new(16, 16).unwrap();
        source.fill(tiny_skia::Color::from_rgba8(0, 0, 255, 255));
        let original = source.clone();
        let mut editor = Editor::new(source);
        editor.begin(Point { x: 4, y: 4 });
        editor.draft.as_mut().unwrap().extend(Point { x: 12, y: 12 });
        editor.apply();
        assert_ne!(editor.image.data(), original.data());
        let changed = editor.image.clone();
        editor.undo();
        assert_eq!(editor.image.data(), original.data());
        editor.redo();
        assert_eq!(editor.image.data(), changed.data());
        assert_eq!(&editor.image.data()[..4], &[0, 0, 255, 255]);
    }

    #[test]
    fn mosaic_preserves_surrounding_pixels() {
        let mut source = Pixmap::new(8, 5).unwrap();
        source.fill(tiny_skia::Color::BLACK);
        source.data_mut()[(8 + 2) * 4] = 120;
        let mut m = Mark::start(Tool::Mosaic, 0, 2, Point { x: 2, y: 1 });
        m.extend(Point { x: 3, y: 2 });
        m.draw(&mut source);
        assert_eq!(source.data()[(8 + 2) * 4], 30);
        assert_eq!(source.data()[(2 * 8 + 3) * 4], 30);
        assert_eq!(source.data()[(2 * 8 + 4) * 4], 0);
    }
}
