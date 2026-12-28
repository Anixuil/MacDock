//! One click-through layer bridges the music strip and the open player.
//! The host owns the clock and both masks. We only interpolate the two
//! recorded layouts, so reversing direction never starts another animation.
mod layer;
mod lettering;

use super::metrics::{self, Lane};
use crate::gfx;
use layer::Layer;
use lettering::Caption;
use std::sync::Arc;
use tiny_skia::{FillRule, FilterQuality, Paint, Pattern, Pixmap, PixmapMut, SpreadMode, Transform};

#[derive(Clone, Debug, Default)]
pub(crate) struct Hero {
    pub key: u64,
    pub cover: Option<Cover>,
    pub title: Option<Title>,
}

#[derive(Clone, Debug)]
pub(crate) struct Cover {
    pub image: Arc<Pixmap>,
    pub x: f32,
    pub y: f32,
    pub side: f32,
    pub radius: f32,
}

#[derive(Clone, Debug)]
pub(crate) struct Title {
    pub text: String,
    pub x: f32,
    pub cy: f32,
    pub width: f32,
    pub px: f32,
    pub ink: [u8; 3],
}

impl Hero {
    /// DIP to physical desktop pixels. Negative monitor origins are valid.
    pub fn transform(&self, scale: f32, dx: f32, dy: f32) -> Self {
        if !scale.is_finite() || scale <= 0. || !dx.is_finite() || !dy.is_finite() {
            return Self::default();
        }
        let mut out = self.clone();
        if let Some(c) = &mut out.cover {
            c.x = c.x * scale + dx;
            c.y = c.y * scale + dy;
            c.side *= scale;
            c.radius *= scale;
        }
        if let Some(t) = &mut out.title {
            t.x = t.x * scale + dx;
            t.cy = t.cy * scale + dy;
            t.width *= scale;
            t.px *= scale;
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) struct Mask {
    pub cover: bool,
    pub title: bool,
}

impl Mask {
    pub fn any(self) -> bool {
        self.cover || self.title
    }
}

// The host spring overshoots its endpoint by about two percent.
const MIN_PROGRESS: f32 = -0.027;
const MAX_PROGRESS: f32 = 1.027;

fn mix(a: f32, b: f32, p: f32) -> f32 {
    a + (b - a) * p
}

fn coordinate(v: f32) -> bool {
    v.abs() <= 1_000_000.
}

#[derive(Clone, Copy)]
struct Rectangle {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rectangle {
    fn union(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let w = (self.x + self.w).max(other.x + other.w) - x;
        let h = (self.y + self.h).max(other.y + other.h) - y;
        Self { x, y, w, h }
    }

    fn fits(self, pm: &PixmapMut<'_>, origin: (i32, i32)) -> bool {
        let x = self.x - origin.0 as f32;
        let y = self.y - origin.1 as f32;
        x >= 0. && y >= 0. && x + self.w <= pm.width() as f32 && y + self.h <= pm.height() as f32
    }
}

struct Artwork {
    from: Cover,
    to: Cover,
}

impl Artwork {
    fn new(from: Cover, to: Cover) -> Option<Self> {
        let valid = |c: &Cover| {
            coordinate(c.x)
                && coordinate(c.y)
                && (2.0..=768.).contains(&c.side)
                && (0.0..=c.side * 0.5).contains(&c.radius)
                && c.image.data().len() <= 16 * 1024 * 1024
        };
        if !valid(&from) || !valid(&to) {
            return None;
        }
        let (a, b) = (&from.image, &to.image);
        if !Arc::ptr_eq(a, b) && (a.width() != b.width() || a.height() != b.height() || a.data() != b.data())
        {
            return None;
        }
        if !a.data().chunks_exact(4).any(|pixel| pixel[3] != 0) {
            return None;
        }
        Some(Self { from, to })
    }

    fn rect(&self, p: f32) -> Rectangle {
        let side = mix(self.from.side, self.to.side, p).max(1.);
        Rectangle {
            x: mix(self.from.x, self.to.x, p),
            y: mix(self.from.y, self.to.y, p),
            w: side,
            h: side,
        }
    }

    fn paint(&self, pm: &mut PixmapMut<'_>, p: f32, origin: (i32, i32)) -> bool {
        let rect = self.rect(p);
        let side = rect.w;
        let cx = rect.x - origin.0 as f32 + side * 0.5;
        let cy = rect.y - origin.1 as f32 + side * 0.5;
        let radius = mix(self.from.radius, self.to.radius, p).clamp(0., side * 0.5);
        let art = &self.from.image;
        let (w, h) = (art.width() as f32, art.height() as f32);
        // Both endpoints crop from the centre without stretching the artwork.
        let scale = side / w.min(h);
        let (iw, ih) = (w * scale, h * scale);
        let Some(clip) = gfx::rrect(cx - side * 0.5, cy - side * 0.5, side, side, radius) else {
            return false;
        };
        let tf = Transform::from_row(scale, 0., 0., scale, cx - iw * 0.5, cy - ih * 0.5);
        // Fill just the rounded path. Allocating a full-canvas mask on every
        // frame would scale with the distance travelled between the windows.
        let paint = Paint {
            shader: Pattern::new(
                art.as_ref().as_ref(),
                SpreadMode::Pad,
                FilterQuality::Bicubic,
                1.,
                tf,
            ),
            anti_alias: true,
            ..Default::default()
        };
        pm.fill_path(&clip, &paint, FillRule::Winding, Transform::identity(), None);
        true
    }
}

struct Scene {
    cover: Option<Artwork>,
    title: Option<Caption>,
}

impl Scene {
    fn prepare(from: Hero, to: Hero) -> Option<Self> {
        if from.key == 0 || from.key != to.key {
            return None;
        }
        let cover = from.cover.zip(to.cover).and_then(|(a, b)| Artwork::new(a, b));
        let title = from.title.zip(to.title).and_then(|(a, b)| Caption::new(a, b));
        let scene = Self { cover, title };
        scene.bounds()?;
        Some(scene)
    }

    fn mask(&self) -> Mask {
        Mask {
            cover: self.cover.is_some(),
            title: self.title.is_some(),
        }
    }

    fn rect(&self, p: f32) -> Option<Rectangle> {
        let cover = self.cover.as_ref().map(|art| art.rect(p));
        let title = self.title.as_ref().map(|text| text.rect(p));
        match (cover, title) {
            (Some(a), Some(b)) => Some(a.union(b)),
            _ => cover.or(title),
        }
    }

    /// Bound the entire sweep including spring overshoot, with a two-pixel
    /// antialiasing margin. Never allocate a monitor-sized transition surface.
    fn bounds(&self) -> Option<(i32, i32, u32, u32)> {
        let mut rect = self.rect(MIN_PROGRESS)?;
        for p in [0., 1., MAX_PROGRESS] {
            rect = rect.union(self.rect(p)?);
        }
        let x = rect.x.floor() as i32 - 2;
        let y = rect.y.floor() as i32 - 2;
        let w = ((rect.x + rect.w).ceil() as i32 - x + 2) as u32;
        let h = ((rect.y + rect.h).ceil() as i32 - y + 2) as u32;
        (w <= 4096 && h <= 2048 && w * h <= 1_048_576).then_some((x, y, w, h))
    }

    fn paint(&self, pm: &mut PixmapMut<'_>, progress: f32, origin: (i32, i32)) -> bool {
        if !progress.is_finite() {
            return false;
        }
        let p = progress.clamp(MIN_PROGRESS, MAX_PROGRESS);
        if !self.rect(p).is_some_and(|area| area.fits(pm, origin)) {
            return false;
        }
        if let Some(art) = &self.cover {
            if !art.paint(pm, p, origin) {
                return false;
            }
        }
        if let Some(title) = &self.title {
            title.paint(pm, p, origin);
        }
        true
    }
}

#[derive(Default)]
pub(crate) struct Overlay {
    layer: Option<Layer>,
    scene: Option<Scene>,
}

impl Overlay {
    /// Both directions use the same endpoints: strip first, player second.
    pub fn prepare(&mut self, from: Hero, to: Hero) -> Mask {
        self.clear();
        metrics::begin(Lane::Shared);
        let Some(scene) = Scene::prepare(from, to) else {
            metrics::idle(Lane::Shared);
            return Mask::default();
        };
        let Some(layer) = scene.bounds().and_then(Layer::hidden) else {
            metrics::idle(Lane::Shared);
            return Mask::default();
        };
        let mask = scene.mask();
        self.layer = Some(layer);
        self.scene = Some(scene);
        mask
    }

    pub fn show(&mut self, progress: f32) -> bool {
        if let (Some(layer), Some(scene)) = (&mut self.layer, &self.scene) {
            if layer.submit(scene, progress) {
                return true;
            }
        }
        self.clear();
        false
    }

    pub fn clear(&mut self) {
        if self.layer.take().is_some() {
            metrics::idle(Lane::Shared);
        }
        self.scene = None;
    }

    pub fn active(&self) -> bool {
        self.scene.is_some()
    }

    /// A reopened panel may have moved above the ongoing transition.
    pub fn front(&self) -> bool {
        self.layer.as_ref().is_some_and(Layer::front)
    }

    /// Offscreen comparisons draw into the caller's existing composition.
    /// No HWND, screen DC or live media session is needed.
    #[cfg(test)]
    pub fn prepare_offscreen(&mut self, from: Hero, to: Hero) -> Mask {
        self.clear();
        self.scene = Scene::prepare(from, to);
        self.scene.as_ref().map_or_else(Mask::default, Scene::mask)
    }

    #[cfg(test)]
    pub fn paint_at(&self, pm: &mut PixmapMut<'_>, progress: f32, origin: (i32, i32)) -> bool {
        self.scene.as_ref().is_some_and(|s| s.paint(pm, progress, origin))
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests;
