//! Shape the title at its two native endpoint sizes once. During flight a
//! single coverage value is composited per pixel. Align the common prefix so
//! that a short ellipsized caption can reveal more letters without stretching.
use super::{coordinate, mix, Rectangle, Title};
use crate::gfx::{self, Font};
use tiny_skia::{Pixmap, PixmapMut};

struct Run {
    x: f32,
    cy: f32,
    ink: [u8; 3],
    pixels: Pixmap,
    prefix: f32,
}

fn valid(t: &Title) -> bool {
    coordinate(t.x)
        && coordinate(t.cy)
        && (4.0..=128.).contains(&t.px)
        && (4.0..=3072.).contains(&t.width)
        && t.text.len() <= 1024
        && !t.text.trim().is_empty()
        && !t.text.chars().any(char::is_control)
}

fn fit(title: &Title, font: Font, factor: f32) -> Option<String> {
    let fits = |s: &str| gfx::measure(s, font).0 as f32 <= title.width * factor;
    if fits(&title.text) {
        return Some(title.text.clone());
    }
    let ends = title.text.char_indices().map(|(at, _)| at).collect::<Vec<_>>();
    let n = ends.partition_point(|&end| fits(&format!("{}…", &title.text[..end])));
    let end = *ends.get(n.checked_sub(1)?)?;
    (end > 0).then(|| format!("{}…", &title.text[..end]))
}

impl Run {
    fn new(title: &Title, visible: &str, prefix: &str, font: Font, strip: bool) -> Option<Self> {
        let white = (255, 255, 255);
        let pixels = if strip {
            gfx::panel_text(visible, font, white)?
        } else {
            gfx::text_ex(visible, font, white)?
        };
        if pixels.width() > title.width.ceil() as u32 + 2
            || pixels.height() > 256
            || !pixels.data().chunks_exact(4).any(|p| p[3] != 0)
        {
            return None;
        }
        let prefix = gfx::measure(prefix, font).0 as f32 / if strip { 2. } else { 1. };
        if prefix <= 0. {
            return None;
        }
        Some(Self {
            x: title.x,
            cy: title.cy,
            ink: title.ink,
            pixels,
            prefix,
        })
    }

    fn sample(&self, x: f32, y: f32) -> f32 {
        let w = self.pixels.width() as usize;
        let h = self.pixels.height() as usize;
        if x >= w as f32 || y >= h as f32 {
            return 0.;
        }
        let (x, y) = ((x - 0.5).max(0.), (y - 0.5).max(0.));
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let a = |col: usize, row: usize| self.pixels.data()[(row * w + col) * 4 + 3] as f32;
        let row = |row| mix(a(x0, row), a(x1, row), x - x0 as f32);
        mix(row(y0), row(y1), y - y0 as f32)
    }
}

pub(super) struct Caption {
    from: Run,
    to: Run,
}

impl Caption {
    pub(super) fn new(from: Title, to: Title) -> Option<Self> {
        if !valid(&from) || !valid(&to) || from.text != to.text {
            return None;
        }
        // Match Strip::prepare and the player's Ui::text_mid respectively.
        let a = Font {
            face: gfx::ui_face(),
            px: from.px.round() as i32 * 2,
            weight: 550,
        };
        let b = Font {
            face: a.face,
            px: to.px.round() as i32,
            weight: 650,
        };
        let first = fit(&from, a, 2.)?;
        let last = fit(&to, b, 1.)?;
        let same = first
            .chars()
            .zip(last.chars())
            .take_while(|(a, b)| a == b)
            .map(|(c, _)| c.len_utf8())
            .sum::<usize>();
        let prefix = &first[..same];
        Some(Self {
            from: Run::new(&from, &first, prefix, a, true)?,
            to: Run::new(&to, &last, prefix, b, false)?,
        })
    }

    pub(super) fn rect(&self, p: f32) -> Rectangle {
        let (a, b) = (&self.from, &self.to);
        let u = p.clamp(0., 1.);
        let w = mix(a.pixels.width() as f32, b.pixels.width() as f32, u).round();
        let h = mix(a.pixels.height() as f32, b.pixels.height() as f32, u).round();
        let x = mix(a.x, b.x, p).round();
        let y = (mix(a.cy, b.cy, p) - h * 0.5).round();
        Rectangle { x, y, w, h }
    }

    pub(super) fn paint(&self, pm: &mut PixmapMut<'_>, p: f32, origin: (i32, i32)) {
        let rect = self.rect(p);
        let left = (rect.x - origin.0 as f32) as usize;
        let top = (rect.y - origin.1 as f32) as usize;
        let stride = pm.width() as usize;
        let dst = pm.data_mut();
        let (a, b) = (&self.from, &self.to);
        let t = p.clamp(0., 1.);
        let common = mix(a.prefix, b.prefix, t);
        let (ax, bx) = (a.prefix / common, b.prefix / common);
        let (ay, by) = (
            a.pixels.height() as f32 / rect.h,
            b.pixels.height() as f32 / rect.h,
        );
        let bgra = [2, 1, 0].map(|i| mix(a.ink[i] as f32, b.ink[i] as f32, t).round() as u32);
        for row in 0..rect.h as usize {
            let start = ((top + row) * stride + left) * 4;
            let scanline = &mut dst[start..start + rect.w as usize * 4];
            let y = row as f32 + 0.5;
            for (col, pixel) in scanline.chunks_exact_mut(4).enumerate() {
                let x = col as f32 + 0.5;
                let alpha = mix(a.sample(x * ax, y * ay), b.sample(x * bx, y * by), t).round() as u32;
                if alpha == 0 {
                    continue;
                }
                let remain = 255 - alpha;
                // Title ink is RGB. All WinDock DIB pixels are premultiplied BGRA.
                for i in 0..3 {
                    pixel[i] = ((bgra[i] * alpha + pixel[i] as u32 * remain) / 255) as u8;
                }
                pixel[3] = (alpha + (pixel[3] as u32 * remain + 127) / 255) as u8;
            }
        }
    }
}
