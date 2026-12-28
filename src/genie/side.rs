//! CPU fallback for a side Dock. The strip runs along screen X, but texture
//! coordinates still run left-to-right and top-to-bottom in the original window.

use super::{lerp2, Pour, R, ROWS};
use tiny_skia::Pixmap;

type Mesh = [(f64, f64, f64); ROWS + 1];

// Mapping one output column once keeps the inner loop in row order and avoids
// a second window-sized bitmap. Texture Y uses the bottom renderer's 16.16 grid.
#[derive(Clone, Copy, Default)]
struct Column {
    first: i32,
    last: i32,
    coverage: u32,
    first_coverage: u32,
    last_coverage: u32,
    x: usize,
    next_x: usize,
    fx: u32,
    y: i64,
    step: i64,
}

impl Column {
    fn sample(&self, row: i32, src: &[[u8; 4]], width: usize, max_y: i64) -> [u8; 4] {
        if row < self.first || row > self.last || self.coverage == 0 {
            return [0; 4];
        }
        let sy = (self.y + i64::from(row - self.first) * self.step).clamp(0, max_y);
        let offset = (sy >> 16) as usize * width;
        let fy = ((sy >> 8) & 255) as u32;
        let sample_row = |start: usize| {
            let left = u32::from_le_bytes(src[start + self.x]);
            let right = u32::from_le_bytes(src[start + self.next_x]);
            lerp2(left, right, self.fx)
        };
        let top = sample_row(offset);
        let pixel = if fy == 0 { top } else { lerp2(top, sample_row(offset + width), fy) };
        let coverage = if row == self.first {
            self.first_coverage
        } else if row == self.last {
            self.last_coverage
        } else {
            self.coverage
        };
        (if coverage == 256 { pixel } else { lerp2(0, pixel, coverage) }).to_le_bytes()
    }
}

pub(super) fn raster(
    bytes: &mut [u8],
    size: (u32, u32),
    area: R,
    bounds: (i32, i32, i32, i32),
    rows: &Mesh,
    img: &Pixmap,
    pour: Pour,
) {
    debug_assert!(matches!(pour, Pour::Left | Pour::Right));
    let (width, height) = size;
    let (x0, y0, x1, y1) = bounds;
    let x0 = x0.max(0) as usize;
    let y0 = y0.max(0) as usize;
    let x1 = (x1.max(0) as usize).min(width as usize);
    let y1 = (y1.max(0) as usize).min(height as usize);
    if x0 >= x1 || y0 >= y1 { return; }

    let stride = width as usize * 4;
    let dst = &mut bytes[y0 * stride..y1 * stride];
    let (tw, th) = (img.width() as usize, img.height() as usize);
    let src = img.data().as_chunks::<4>().0;
    // Left meshes start at the right side of the window. Visit their strips in
    // reverse order so that increasing screen X always increases texture U.
    let edge = |i: usize| rows[if pour == Pour::Left { ROWS - i } else { i }];
    let (top, bottom, left) = edge(0);
    let right = edge(ROWS).2;
    if right - left < 1e-3 {
        for row in dst.chunks_exact_mut(stride) {
            row[x0 * 4..x1 * 4].fill(0);
        }
        return;
    }

    // The handoff frame is often already pixel-aligned. Require the entire
    // mesh to be undeformed, since its outer corners may settle before the neck.
    if right - left == tw as f64 && bottom - top == th as f64
        && (left - area.x).fract() == 0. && (top - area.y).fract() == 0.
        && (0..=ROWS).all(|i| edge(i) == (top, bottom, left + tw as f64 * i as f64 / ROWS as f64))
    {
        let dx = (left - area.x) as isize;
        let dy = (top - area.y) as isize;
        let from = x0.max(dx.max(0) as usize);
        let to = x1.min((dx + tw as isize).max(0) as usize);
        for (i, row) in dst.chunks_exact_mut(stride).enumerate() {
            let sy = (i + y0) as isize - dy;
            if from >= to || !(0..th as isize).contains(&sy) {
                row[x0 * 4..x1 * 4].fill(0);
                continue;
            }
            let start = (sy as usize * tw + (from as isize - dx) as usize) * 4;
            row[x0 * 4..from * 4].fill(0);
            row[from * 4..to * 4].copy_from_slice(&img.data()[start..start + (to - from) * 4]);
            row[to * 4..x1 * 4].fill(0);
        }
        return;
    }

    let mut segment = 0;
    let columns: Vec<Column> = (x0..x1).map(|x| {
        let px = area.x + x as f64;
        let cover = (px + 1.).min(right) - px.max(left);
        if cover <= 0. { return Column::default(); }
        let center = (px + 0.5).clamp(left, right - 1e-6);
        // Several edges can coincide at the mouth. Skip collapsed strips.
        while segment + 1 < ROWS && edge(segment + 1).2 <= center { segment += 1; }
        let (a, b) = (edge(segment), edge(segment + 1));
        if b.2 <= a.2 { return Column::default(); }
        let t = ((center - a.2) / (b.2 - a.2)).clamp(0., 1.);
        let top = a.0 + (b.0 - a.0) * t - area.y;
        let bottom = a.1 + (b.1 - a.1) * t - area.y;
        if bottom <= top || bottom <= y0 as f64 || top >= y1 as f64 { return Column::default(); }
        let first = top.floor() as i32;
        let last = bottom.ceil() as i32 - 1;
        let alpha = |amount: f64| (amount * cover * 256.).round() as u32;
        let u = (segment as f64 + t) / ROWS as f64;
        let sx = (u * tw as f64 - 0.5).clamp(0., (tw - 1) as f64);
        let step = th as f64 / (bottom - top);
        Column {
            first, last, coverage: alpha(1.),
            first_coverage: alpha((first as f64 + 1.).min(bottom) - top),
            last_coverage: alpha(bottom - (last as f64).max(top)),
            x: sx as usize, next_x: (sx as usize + 1).min(tw - 1),
            fx: (sx.fract() * 256.).round() as u32,
            y: (((first as f64 + 0.5 - top) * step - 0.5) * 65536.).round() as i64,
            step: (step * 65536.).round() as i64,
        }
    }).collect();

    // Every pixel in the submitted rectangle is replaced, even outside the
    // current mesh. Reusing a DIB after shrinking must not leave an old frame.
    let max_y = ((th - 1) as i64) << 16;
    let paint = |band: &mut [u8], start_y: usize| {
        for (i, row) in band.chunks_exact_mut(stride).enumerate() {
            let target = &mut row[x0 * 4..x1 * 4];
            for (pixel, column) in target.chunks_exact_mut(4).zip(&columns) {
                pixel.copy_from_slice(&column.sample((start_y + i) as i32, src, tw, max_y));
            }
        }
    };
    let pixels = (x1 - x0) * (y1 - y0);
    if pixels <= 256 * 1024 {
        paint(dst, y0);
    } else {
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get())
            .min(16).min(pixels.div_ceil(256 * 1024));
        let band_rows = (y1 - y0).div_ceil(threads);
        std::thread::scope(|scope| {
            let mut bands = dst.chunks_mut(band_rows * stride);
            let first = bands.next().unwrap();
            for (i, band) in bands.enumerate() {
                scope.spawn(move || paint(band, y0 + (i + 1) * band_rows));
            }
            paint(first, y0);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::genie::shape_toward;

    fn pattern(w: u32, h: u32) -> Pixmap {
        let mut img = Pixmap::new(w, h).unwrap();
        for (i, pixel) in img.data_mut().chunks_exact_mut(4).enumerate() {
            let x = (i % w as usize) as u8;
            let y = (i / w as usize) as u8;
            pixel.copy_from_slice(&[x, y, x ^ y, 255]);
        }
        img
    }

    #[test]
    fn both_sides_start_with_the_original_pixels() {
        for (w, h) in [(11, 7), (761, 359)] {
            let img = pattern(w, h);
            let (width, height) = (w + 4, h + 6);
            let area = R { x: -1250., y: -60., w: width as f64, h: height as f64 };
            let win = R { x: area.x + 2., y: area.y + 3., w: w as f64, h: h as f64 };
            let stride = width as usize * 4;
            let mut expected = vec![0; stride * height as usize];
            for (y, row) in img.data().chunks_exact(w as usize * 4).enumerate() {
                let start = (y + 3) * stride + 8;
                expected[start..start + row.len()].copy_from_slice(row);
            }
            for pour in [Pour::Left, Pour::Right] {
                let x = if pour == Pour::Left { win.x - 100. } else { win.right() + 100. };
                let icon = R { x, y: 4., w: 32., h: 32. };
                let rows = shape_toward(win, icon, 0., pour);
                let mut actual = vec![0xcc; expected.len()];
                raster(&mut actual, (width, height), area, (0, 0, width as i32, height as i32), &rows, &img, pour);
                assert!(actual == expected, "{pour:?} {w}x{h}");
            }
        }
    }

    #[test]
    fn reduced_snapshot_interpolates_both_axes_without_mirroring() {
        let mut img = Pixmap::new(2, 2).unwrap();
        img.data_mut().copy_from_slice(&[
            0, 0, 50, 255, 200, 0, 50, 255,
            0, 200, 50, 255, 200, 200, 50, 255,
        ]);
        let area = R { x: 0., y: 0., w: 3., h: 3. };
        for pour in [Pour::Left, Pour::Right] {
            let rows = std::array::from_fn(|i| {
                let x = if pour == Pour::Left { ROWS - i } else { i };
                (0., 3., 3. * x as f64 / ROWS as f64)
            });
            let mut actual = [0; 36];
            raster(&mut actual, (3, 3), area, (0, 0, 3, 3), &rows, &img, pour);
            for (i, px) in actual.chunks_exact(4).enumerate() {
                assert_eq!(px, &[(i % 3) as u8 * 100, (i / 3) as u8 * 100, 50, 255]);
            }
        }
    }

    #[test]
    fn changing_mesh_clears_transparent_pixels_and_respects_the_clip() {
        let img = pattern(80, 45);
        let area = R { x: -240., y: -30., w: 160., h: 96. };
        let win = R { x: -200., y: -20., w: 80., h: 45. };
        let size = (160, 96);
        for pour in [Pour::Left, Pour::Right] {
            let x = if pour == Pour::Left { -239. } else { -89. };
            let icon = R { x, y: 27., w: 8., h: 8. };
            let mut reused = vec![0xa5; 160 * 96 * 4];
            for progress in [0., 0.35, 0.7, 0.92, 0.5, 1.] {
                let rows = shape_toward(win, icon, progress, pour);
                let mut fresh = vec![0; reused.len()];
                raster(&mut fresh, size, area, (0, 0, 160, 96), &rows, &img, pour);
                raster(&mut reused, size, area, (21, 11, 143, 83), &rows, &img, pour);
                for (i, px) in reused.chunks_exact(4).enumerate() {
                    if (21..143).contains(&(i % 160)) && (11..83).contains(&(i / 160)) {
                        assert_eq!(px, &fresh[i * 4..i * 4 + 4], "{pour:?} p={progress} at {i}");
                    } else {
                        assert_eq!(px, &[0xa5; 4]);
                    }
                }
                if progress == 1. {
                    assert!(fresh.iter().all(|&v| v == 0));
                }
            }
        }
    }

    #[test]
    fn parallel_bands_match_independent_row_clips() {
        let img = pattern(113, 73);
        let area = R { x: -800., y: -100., w: 757., h: 383. };
        let win = R { x: -792., y: -90., w: 737., h: 355. };
        let size = (757, 383);
        for pour in [Pour::Left, Pour::Right] {
            let x = if pour == Pour::Left { -799. } else { -64. };
            let icon = R { x, y: 127., w: 12., h: 12. };
            let rows = shape_toward(win, icon, 0.4, pour);
            let mut whole = vec![0x12; 757 * 383 * 4];
            raster(&mut whole, size, area, (-20, -5, 838, 400), &rows, &img, pour);
            let mut parts = vec![0x34; whole.len()];
            for (top, bottom) in [(0, 127), (127, 301), (301, 383)] {
                raster(&mut parts, size, area, (0, top, 757, bottom), &rows, &img, pour);
            }
            assert!(whole == parts, "{pour:?}");
            assert!(whole.chunks_exact(4).any(|p| p[3] == 255));
        }
    }
}
