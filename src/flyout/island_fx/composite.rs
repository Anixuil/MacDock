//! The plate (including its shadow) and content are cached separately. Only the material
//! follows the changing contour. The content is always sampled 1:1.
use super::Frame;
use crate::gfx;
use tiny_skia::{Pixmap, PixmapMut};

type Pixel = [u8; 4];
const ONE: i64 = 1 << 16;
const FULL: u32 = 256;

// Two pairs of unsigned channels with enough space to interpolate without
// any carry between them. Weights include both endpoints (0 and 256).
#[inline(always)]
fn mix(a: Pixel, b: Pixel, t: u32) -> Pixel {
    let (a, b) = (u32::from_le_bytes(a), u32::from_le_bytes(b));
    let lanes = |x: u32, y: u32| {
        const MASK: u32 = 0x00ff_00ff;
        (((x & MASK) * (FULL - t) + (y & MASK) * t + 0x0080_0080) >> 8) & MASK
    };
    (lanes(a, b) | (lanes(a >> 8, b >> 8) << 8)).to_le_bytes()
}

/// Contiguous material changes need one load from each cache and one store.
/// The largest 16-bit lane is 255 * 256 + 128, including the rounding bias.
#[inline]
fn mix_span(dst: &mut [Pixel], old: &[Pixel], new: &[Pixel], t: u32) {
    if t == 0 {
        dst.copy_from_slice(old);
        return;
    }
    let (a, b) = ((FULL - t) as u16, t as u16);
    for ((d, x), y) in dst
        .as_flattened_mut()
        .iter_mut()
        .zip(old.as_flattened())
        .zip(new.as_flattened())
    {
        *d = ((u16::from(*x) * a + u16::from(*y) * b + 128) >> 8) as u8;
    }
}

/// A change of radius affects the corners, but the wallpaper and all four
/// straight rims stay in the same desktop coordinates. Remap just the arcs,
/// feathering their displacement back to zero inside the corresponding corner.
fn style(dst: &mut PixmapMut<'_>, old: &Pixmap, new: &Pixmap, f: Frame, skin: u32) {
    let (w, h) = (dst.width() as usize, dst.height() as usize);
    let out = dst.data_mut().as_chunks_mut::<4>().0;
    let old = old.data().as_chunks::<4>().0;
    let new = new.data().as_chunks::<4>().0;
    mix_span(out, old, new, skin);
    let limit = f.width.min(f.height) * 0.5;
    let r = f.radius.min(limit);
    let delta = f.previous_radius.min(limit) - r;
    if delta.abs() <= 0.01 {
        return;
    }
    let end = f.margin + r;
    let feather = (2. * delta.abs()).max(2.);
    let corner = ((end + feather).ceil() as usize).min(w.min(h).div_ceil(2));
    let factor = |p: usize| ((p as f32 + 0.5 - f.margin) / r.max(0.5)).clamp(0., 1.);
    for y in 0..corner {
        let fy = factor(y);
        for x in 0..corner {
            let fx = factor(x);
            if fx == 0. && fy == 0. {
                continue;
            }
            let fade = ((x.max(y) as f32 + 0.5 - end) / feather).clamp(0., 1.);
            let offset = (1. - fade * fade * (3. - 2. * fade)) * delta;
            let u = ((x as f32 + fx * offset) * ONE as f32).round() as i64;
            let v = ((y as f32 + fy * offset) * ONE as f32).round() as i64;
            for (dy, sy) in [(y, v), (h - 1 - y, (h as i64 - 1) * ONE - v)] {
                let sy = sy.clamp(0, (h as i64 - 1) * ONE);
                let row = (sy >> 16) as usize;
                let q = ((sy >> 8) & 255) as u32;
                let a = &old[row * w..(row + 1) * w];
                let b = &old[(row + 1).min(h - 1) * w..(row + 2).min(h) * w];
                for (dx, sx) in [(x, u), (w - 1 - x, (w as i64 - 1) * ONE - u)] {
                    let p = dy * w + dx;
                    let prev = mix(sample(a, sx), sample(b, sx), q);
                    out[p] = mix(prev, new[p], skin);
                }
            }
        }
    }
}

// Five ranges on each axis: the two unscaled shadow margins, the two
// corner radii and the central area. Adjacent ranges share a rounded pixel
// boundary. Sampling is derived from the unrounded geometry at pixel centres.
#[derive(Clone, Copy, Default)]
struct Band {
    left: usize,
    right: usize,
    start: i64,
    step: i64,
}

fn bands(dst: usize, src: usize, at: f32, length: f32, m: f32, r: f32, source_r: f32) -> [Band; 5] {
    let end = at + length;
    let cuts = [at - m, at, at + r, end - r, end, end + m];
    let s = src as f32;
    let from = [0., m, m + source_r, s - m - source_r, s - m, s];
    std::array::from_fn(|i| {
        let left = (cuts[i].round() as usize).min(dst);
        let right = (cuts[i + 1].round() as usize).min(dst);
        if right <= left {
            return Band::default();
        }
        let ratio = (from[i + 1] - from[i]) / (cuts[i + 1] - cuts[i]);
        let start = from[i] + (left as f32 + 0.5 - cuts[i]) * ratio - 0.5;
        Band {
            left,
            right,
            start: (start * ONE as f32).round() as i64,
            step: (ratio * ONE as f32).round() as i64,
        }
    })
}

#[inline(always)]
fn sample(row: &[Pixel], position: i64) -> Pixel {
    let pos = position.clamp(0, (row.len() as i64 - 1) * ONE);
    let x = (pos >> 16) as usize;
    let t = ((pos >> 8) & 255) as u32;
    if t == 0 {
        row[x]
    } else {
        mix(row[x], row[x + 1], t)
    }
}

#[inline(always)]
fn put<const BLEND: bool>(dst: &mut Pixel, pixel: Pixel, skin: u32) {
    *dst = if BLEND { mix(*dst, pixel, skin) } else { pixel };
}

// Store (source start, exclusive output end) once for the whole frame.
// A skipped or repeated texel ends a span. Dense scaling keeps the indexed loop.
fn copy_spans<'a>(taps: &[u16], storage: &'a mut [(u16, u16)]) -> &'a [(u16, u16)] {
    if taps.len() < 64 {
        return &[];
    }
    let mut start = 0;
    let mut count = 0;
    for end in 1..=taps.len() {
        // The map has at most 2048 taps, each strictly below u16::MAX.
        if end < taps.len() && taps[end] == taps[end - 1] + 1 {
            continue;
        }
        let Some(span) = storage.get_mut(count) else {
            return &[];
        };
        *span = (taps[start], end as u16);
        start = end;
        count += 1;
    }
    &storage[..count]
}

/// The plate interior is already diffuse. At a straight edge, interpolate
/// along its normal to keep the one-pixel bevel smooth. Only the corner
/// patches vary sharply on both axes and need four taps.
fn stretch<const BLEND: bool>(dst: &mut PixmapMut<'_>, plate: &Pixmap, f: Frame, source_r: f32, skin: u32) {
    let (dw, dh) = (dst.width() as usize, dst.height() as usize);
    let (sw, sh) = (plate.width() as usize, plate.height() as usize);
    let r = f.radius.min(f.width.min(f.height) * 0.5);
    let source_r = source_r.min(sw.min(sh) as f32 * 0.5 - f.margin);
    let columns = bands(dw, sw, f.x, f.width, f.margin, r, source_r);
    let rows = bands(dh, sh, f.y, f.height, f.margin, r, source_r);
    let src = plate.data().as_chunks::<4>().0;
    let out = dst.data_mut().as_chunks_mut::<4>().0;
    // Never zero pixels that are about to be replaced. This is a significant
    // fraction of the memory traffic near the end of a 200% DPI opening.
    let x0 = ((f.x - f.margin).round() as usize).min(dw);
    let x1 = ((f.x + f.width + f.margin).round() as usize).min(dw);
    if !BLEND {
        let y0 = ((f.y - f.margin).round() as usize).min(dh);
        let y1 = ((f.y + f.height + f.margin).round() as usize).min(dh);
        out[..y0 * dw].fill([0; 4]);
        out[y1 * dw..].fill([0; 4]);
    }
    // All rows of the diffuse centre use exactly the same horizontal taps.
    // Four KiB on the stack also covers ordinary high-DPI detached panels.
    let mut offsets = [0u16; 2048];
    let centre = columns[2];
    let length = centre.right - centre.left;
    let mapped = sw <= u16::MAX as usize && length <= offsets.len();
    if mapped {
        let mut u = centre.start + ONE / 2;
        for index in &mut offsets[..length] {
            *index = (u >> 16).clamp(0, sw as i64 - 1) as u16;
            u += centre.step;
        }
    }
    let mut storage = [(0u16, 0u16); 32];
    let spans = if !BLEND && mapped {
        copy_spans(&offsets[..length], &mut storage)
    } else {
        &[]
    };
    for (j, band) in rows.into_iter().enumerate() {
        let mut v = band.start;
        for y in band.left..band.right {
            let sy = v.clamp(0, (sh as i64 - 1) * ONE);
            v += band.step;
            let top = (sy >> 16) as usize;
            let fy = ((sy >> 8) & 255) as u32;
            let base = &src[top * sw..(top + 1) * sw];
            let lower = &src[(top + 1).min(sh - 1) * sw..(top + 2).min(sh) * sw];
            let row = &mut out[y * dw..(y + 1) * dw];
            if !BLEND {
                row[..x0].fill([0; 4]);
                row[x1..].fill([0; 4]);
            }
            let nearest = if fy >= 128 { lower } else { base };
            for (i, c) in columns.iter().enumerate() {
                let run = &mut row[c.left..c.right];
                let mut u = c.start;
                // Typical list changes affect only the height. Copy intact
                // strips of the old surface rather than resampling each pixel.
                if !BLEND && c.step == ONE && (i == 2 && j == 2 || fy == 0 && u % ONE == 0) {
                    let first = ((u + ONE / 2) >> 16).max(0) as usize;
                    let source = if fy >= 128 { lower } else { base };
                    if let Some(line) = source.get(first..first + run.len()) {
                        run.copy_from_slice(line);
                        continue;
                    }
                }
                if i == 2 && mapped {
                    if !BLEND && !spans.is_empty() {
                        let mut left = 0;
                        for &(source, end) in spans {
                            let (source, end) = (source as usize, end as usize);
                            let range = source..source + (end - left);
                            if j == 2 || fy == 0 {
                                run[left..end].copy_from_slice(&nearest[range]);
                            } else {
                                mix_span(&mut run[left..end], &base[range.clone()], &lower[range], fy);
                            }
                            left = end;
                        }
                    } else if j == 2 || fy == 0 {
                        for (d, &index) in run.iter_mut().zip(&offsets[..length]) {
                            put::<BLEND>(d, nearest[index as usize], skin);
                        }
                    } else {
                        for (d, &index) in run.iter_mut().zip(&offsets[..length]) {
                            let x = index as usize;
                            put::<BLEND>(d, mix(base[x], lower[x], fy), skin);
                        }
                    }
                } else if i == 2 && j == 2 {
                    let last = (sw as i64 - 1) * ONE;
                    u += ONE / 2;
                    for d in run {
                        put::<BLEND>(d, nearest[(u.clamp(0, last) >> 16) as usize], skin);
                        u += c.step;
                    }
                } else if fy == 0 || j == 2 {
                    for d in run {
                        put::<BLEND>(d, sample(nearest, u), skin);
                        u += c.step;
                    }
                } else {
                    for d in run {
                        put::<BLEND>(d, mix(sample(base, u), sample(lower, u), fy), skin);
                        u += c.step;
                    }
                }
            }
        }
    }
}

fn aligned(dst: &PixmapMut<'_>, plate: &Pixmap, f: Frame, r: f32) -> bool {
    // The DIB size is ceil(layout * dpi). A subpixel of trailing padding
    // must not force an extra resampling of the static plate.
    let same = |pixels: u32, size: f32| (-0.001..1.).contains(&(pixels as f32 - size - 2. * f.margin));
    dst.width() == plate.width()
        && dst.height() == plate.height()
        && (f.x - f.margin).abs() <= 0.5
        && (f.y - f.margin).abs() <= 0.5
        && same(plate.width(), f.width)
        && same(plate.height(), f.height)
        && (f.radius - r.min(f.width.min(f.height) * 0.5)).abs() <= 0.01
}

fn base(dst: &mut PixmapMut<'_>, plate: &Pixmap, f: Frame, r: f32) {
    if aligned(dst, plate, f, r) {
        dst.data_mut().copy_from_slice(plate.data());
    } else {
        stretch::<false>(dst, plate, f, r, FULL);
    }
}

fn over(dst: &mut [u8], src: &[u8], alpha: u32) {
    if alpha == 255 {
        return gfx::over_sparse(dst, src);
    }
    // The title and icon layer is mostly empty. Skip four transparent
    // pixels per iteration and apply opacity during the source-over blend,
    // so a fading body never needs a second, partially opaque bitmap.
    #[cfg(target_arch = "x86_64")]
    let (dst, src) = {
        use std::arch::x86_64::*;
        let count = dst.len().min(src.len()) / 16 * 16;
        let (pixels, tail) = dst.split_at_mut(count);
        let (labels, rest) = src.split_at(count);
        for (d, s) in pixels.chunks_exact_mut(16).zip(labels.chunks_exact(16)) {
            // SAFETY: SSE2 is part of x86-64. The independent slices contain
            // exactly 16 bytes. Neither loads nor stores require alignment.
            unsafe {
                let front = _mm_loadu_si128(s.as_ptr().cast());
                let a = _mm_srli_epi32::<24>(front);
                let empty = _mm_cmpeq_epi32(a, _mm_setzero_si128());
                if _mm_movemask_epi8(empty) == 0xffff {
                    continue;
                }
                let opacity = _mm_set1_epi16(alpha as i16);
                let divide = |n| _mm_mulhi_epu16(_mm_add_epi16(n, _mm_set1_epi16(128)), _mm_set1_epi16(257));
                let remain = _mm_sub_epi32(_mm_set1_epi32(255), divide(_mm_mullo_epi16(a, opacity)));
                let behind = _mm_or_si128(remain, _mm_slli_epi32::<16>(remain));
                let under = _mm_loadu_si128(d.as_ptr().cast());
                let front = _mm_andnot_si128(empty, front);
                // Premultiplication bounds each sum by 255² + 127.
                let pair = |x, y| {
                    divide(_mm_add_epi16(
                        _mm_mullo_epi16(x, opacity),
                        _mm_mullo_epi16(y, behind),
                    ))
                };
                let mask = _mm_set1_epi16(255);
                let br = pair(_mm_and_si128(front, mask), _mm_and_si128(under, mask));
                let ga = pair(_mm_srli_epi16::<8>(front), _mm_srli_epi16::<8>(under));
                _mm_storeu_si128(d.as_mut_ptr().cast(), _mm_or_si128(br, _mm_slli_epi16::<8>(ga)));
            }
        }
        (tail, rest)
    };
    over_scalar(dst, src, alpha);
}

fn over_scalar(dst: &mut [u8], src: &[u8], alpha: u32) {
    for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        if s[3] == 0 {
            continue;
        }
        let behind = 255 - (s[3] as u32 * alpha + 127) / 255;
        for i in 0..4 {
            d[i] = ((s[i] as u32 * alpha + d[i] as u32 * behind + 127) / 255) as u8;
        }
    }
}

fn content(dst: &mut PixmapMut<'_>, fg: &Pixmap, f: Frame, alpha: u32, cached: Option<&[u8]>) {
    let (dw, dh) = (dst.width() as i32, dst.height() as i32);
    let (sw, sh) = (fg.width() as i32, fg.height() as i32);
    let (dx, dy) = (f.dx.round() as i32, f.dy.round() as i32);
    // Keep the highlight at the rim uncovered even while a long scroll
    // surface is entering a short panel.
    let edge = f.content_edge();
    let r = (f.radius.min(f.width.min(f.height) * 0.5) - edge).max(0.);
    let (top, bottom) = (f.y + edge, f.y + f.height - edge);
    let (left, right) = (f.x + edge, f.x + f.width - edge);
    let first = ((top - 0.5).ceil() as i32).max(0).max(dy);
    let last = ((bottom - 0.5).ceil() as i32).min(dh).min(dy.saturating_add(sh));
    let out = dst.data_mut();
    let mut copied = 0;
    for y in first..last {
        // Keep a stationary row hot until its foreground has been applied.
        // A bulk blit of the entire DIB first can evict the first rows.
        if let Some(base) = cached {
            let next = (y as usize + 1) * dw as usize * 4;
            out[copied..next].copy_from_slice(&base[copied..next]);
            copied = next;
        }
        let cy = y as f32 + 0.5;
        let vertical = (r - (cy - top).min(bottom - cy)).max(0.);
        let inset = if vertical > 0. {
            r - (r * r - vertical * vertical).max(0.).sqrt()
        } else {
            0.
        };
        let start = ((left + inset - 0.5).ceil() as i32).max(0).max(dx);
        let end = ((right - inset - 0.5).ceil() as i32)
            .min(dw)
            .min(dx.saturating_add(sw));
        if end <= start {
            continue;
        }
        let d = (y as usize * dw as usize + start as usize) * 4;
        let s = ((y - dy) as usize * sw as usize + (start - dx) as usize) * 4;
        let n = (end - start) as usize * 4;
        // Only soften the moving lower edge. The settled content is copied at its original resolution.
        let opacity = f.row_opacity(alpha, bottom - cy);
        if opacity > 0 {
            over(&mut out[d..d + n], &fg.data()[s..s + n], opacity);
        }
    }
    if let Some(base) = cached {
        out[copied..].copy_from_slice(&base[copied..]);
    }
}

fn valid(f: Frame, dst: &PixmapMut<'_>, src: &Pixmap) -> bool {
    [
        f.x,
        f.y,
        f.width,
        f.height,
        f.margin,
        f.radius,
        f.source_radius,
        f.previous_radius,
        f.alpha,
        f.body_alpha,
        f.bottom_fade,
        f.skin,
        f.dx,
        f.dy,
    ]
    .into_iter()
    .all(|n| n.is_finite() && n.abs() <= 1_000_000.)
        && f.width > 0.
        && f.height > 0.
        && f.margin >= 0.
        && f.radius >= 0.
        && f.source_radius >= 0.
        && f.previous_radius >= 0.
        && f.x < dst.width() as f32
        && f.y < dst.height() as f32
        && f.x + f.width > 0.
        && f.y + f.height > 0.
        && (src.width().min(src.height()) as f32) > 2. * f.margin
}

/// Draw into the caller's premultiplied BGRA DIB. There is no capture,
/// allocation, text layout or blur on this path, including during reversal.
pub(super) fn paint(
    dst: &mut PixmapMut<'_>,
    plate: &Pixmap,
    previous: Option<&Pixmap>,
    foreground: Option<&Pixmap>,
    f: Frame,
) -> bool {
    if f.alpha <= 0.001 || !valid(f, dst, plate) {
        dst.data_mut().fill(0);
        return false;
    }
    let alpha = (f.alpha.clamp(0., 1.) * 255.).round().max(1.) as u16;
    let skin = (f.skin.clamp(0., 1.) * FULL as f32).round() as u32;
    let body = (f.body_alpha.clamp(0., 1.) * 255.).round() as u32;
    if let Some(fg) = foreground.filter(|_| {
        body != 0
            && alpha == 255
            && (skin == FULL || previous.is_none())
            && aligned(dst, plate, f, f.source_radius)
    }) {
        content(dst, fg, f, body, Some(plate.data()));
        return true;
    }
    if let Some(old) = previous.filter(|p| skin < FULL && (p.width().min(p.height()) as f32) > 2. * f.margin)
    {
        if old.width() == plate.width()
            && old.height() == plate.height()
            && aligned(dst, plate, f, f.source_radius)
        {
            style(dst, old, plate, f, skin);
        } else if skin == 0 {
            base(dst, old, f, f.previous_radius);
        } else if aligned(dst, plate, f, f.source_radius) {
            base(dst, old, f, f.previous_radius);
            for (d, s) in dst
                .data_mut()
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(plate.data().as_chunks::<4>().0)
            {
                *d = mix(*d, *s, skin);
            }
        } else {
            // Both layers must cover exactly the same rounded destination
            // spans, even when the old bitmap has a trailing pixel of padding.
            stretch::<false>(dst, old, f, f.previous_radius, FULL);
            stretch::<true>(dst, plate, f, f.source_radius, skin);
        }
    } else {
        base(dst, plate, f, f.source_radius);
    }
    if let Some(fg) = foreground.filter(|_| body != 0) {
        content(dst, fg, f, body, None);
    }
    if alpha != 255 {
        // Fade the whole composition once, so translucent text cannot become
        // more opaque than its panel. Skip transparent padding on early frames.
        let x0 = ((f.x - f.margin).floor() as usize).min(dst.width() as usize) * 4;
        let x1 = ((f.x + f.width + f.margin).ceil() as usize).min(dst.width() as usize) * 4;
        let y0 = ((f.y - f.margin).floor() as usize).min(dst.height() as usize);
        let y1 = ((f.y + f.height + f.margin).ceil() as usize).min(dst.height() as usize);
        let stride = dst.width() as usize * 4;
        for row in dst.data_mut()[y0 * stride..y1 * stride].chunks_exact_mut(stride) {
            for v in &mut row[x0..x1] {
                *v = ((*v as u16 * alpha + 127) / 255) as u8;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(w: u32, h: u32, pixel: Pixel) -> Pixmap {
        let mut p = Pixmap::new(w, h).unwrap();
        p.data_mut().as_chunks_mut::<4>().0.fill(pixel);
        p
    }
    fn pixel(p: &Pixmap, x: u32, y: u32) -> Pixel {
        p.data().as_chunks::<4>().0[(y * p.width() + x) as usize]
    }
    fn frame(w: u32, h: u32, m: f32, r: f32) -> Frame {
        Frame {
            x: m,
            y: m,
            width: w as f32 - 2. * m,
            height: h as f32 - 2. * m,
            margin: m,
            radius: r,
            source_radius: r,
            previous_radius: r,
            alpha: 1.,
            skin: 1.,
            body_alpha: 1.,
            ..Default::default()
        }
    }

    #[test]
    fn settled_fractional_dpi_plate_and_foreground_are_pixel_exact() {
        let mut plate = fill(152, 97, [10, 50, 90, 151]);
        for (i, v) in plate.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            v[0] = (i % 128) as u8;
        }
        let mut text = Pixmap::new(152, 170).unwrap();
        let offset = (48 * 152 + 62) * 4;
        text.data_mut()[offset..offset + 8].copy_from_slice(&[40, 111, 70, 255, 16, 20, 36, 128]);
        let mut expected = plate.clone();
        gfx::over_sparse(expected.data_mut(), &text.data()[..plate.data().len()]);
        let mut dst = Pixmap::new(152, 97).unwrap();
        let f = frame(152, 97, 16.25, 21.25);
        assert!(aligned(&dst.as_mut(), &plate, f, f.source_radius));
        assert!(paint(&mut dst.as_mut(), &plate, None, Some(&text), f));
        assert!(dst.data() == expected.data());
    }

    #[test]
    fn translation_never_scales_foreground_or_paints_outside_the_current_corners() {
        let plate = Pixmap::new(85, 75).unwrap();
        let mut fg = Pixmap::new(60, 50).unwrap();
        for (i, v) in fg.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *v = [(i % 60) as u8, (i / 60) as u8, 210, 255];
        }
        let mut dst = fill(85, 75, [255; 4]);
        let f = Frame {
            x: 9.25,
            y: 7.75,
            width: 51.5,
            height: 36.5,
            radius: 15.25,
            dx: -4.,
            dy: 3.,
            ..frame(85, 75, 5., 17.)
        };
        assert!(paint(&mut dst.as_mut(), &plate, None, Some(&fg), f));
        assert_eq!(pixel(&dst, 25, 20), [29, 17, 210, 255]);
        for y in 0..dst.height() {
            for x in 0..dst.width() {
                let c = pixel(&dst, x, y);
                if c[3] == 0 {
                    continue;
                }
                let dx = ((x as f32 + 0.5 - f.x - f.width * 0.5).abs() + f.radius - f.width * 0.5).max(0.);
                let dy = ((y as f32 + 0.5 - f.y - f.height * 0.5).abs() + f.radius - f.height * 0.5).max(0.);
                assert!(
                    dx * dx + dy * dy <= f.radius * f.radius,
                    "Leaked foreground at {x},{y}"
                );
                assert_eq!(c, pixel(&fg, x + 4, y - 3));
            }
        }
    }

    #[test]
    fn fading_foreground_matches_the_scalar_reference_at_every_opacity() {
        // Deliberately unaligned, all 256 source alphas and a short tail.
        let src: Vec<_> = (0..259)
            .flat_map(|n| {
                let a = n as u8;
                [a / 4, a, a / 2, a]
            })
            .collect();
        let mut input = vec![0; 3];
        input.extend_from_slice(&src);
        let mut shape = vec![0; 5];
        shape.extend_from_slice(&[31, 128, 227, 255].repeat(259));
        for opacity in 0..=255 {
            let mut result = shape.clone();
            let mut reference = shape.clone();
            over(&mut result[5..], &input[3..], opacity);
            over_scalar(&mut reference[5..], &input[3..], opacity);
            assert!(result == reference, "Mismatched alpha {opacity}");
        }
    }

    #[test]
    fn all_material_weights_preserve_premultiplication_and_identical_colors() {
        let old: Vec<Pixel> = (0..=255).map(|v| [v, v / 2, 0, v]).collect();
        let new: Vec<Pixel> = old.iter().rev().copied().collect();
        let mut out = vec![[0u8; 4]; old.len()];
        for t in 0..=FULL {
            mix_span(&mut out, &old, &new, t);
            for (index, &pixel) in out.iter().enumerate() {
                assert_eq!(pixel, mix(old[index], new[index], t));
                assert!(pixel[..3].iter().all(|n| *n <= pixel[3]));
            }
            mix_span(&mut out, &old, &old, t);
            assert!(out == old);
        }
    }

    #[test]
    fn radius_changes_keep_the_same_desktop_coordinates_across_straight_edges() {
        let mut old = Pixmap::new(177, 124).unwrap();
        let mut new = old.clone();
        for (index, p) in old.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = [(index % 177) as u8, (index / 177) as u8, 10, 200];
        }
        for (index, p) in new.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = [40, (index / 177) as u8, (index % 177) as u8, 230];
        }
        let mut dst = Pixmap::new(177, 124).unwrap();
        for (from, to) in [(17., 26.), (26., 17.)] {
            let f = Frame {
                previous_radius: from,
                skin: 0.375,
                ..frame(177, 124, 13., to)
            };
            assert!(paint(&mut dst.as_mut(), &new, Some(&old), None, f));
            for y in 0..124 {
                for x in 0..177 {
                    let output = pixel(&dst, x, y);
                    assert!(output[..3].iter().all(|n| *n <= output[3]));
                    if (57..120).contains(&x) || (57..67).contains(&y) {
                        assert_eq!(output, mix(pixel(&old, x, y), pixel(&new, x, y), 96));
                    }
                }
            }
            assert_ne!(
                pixel(&dst, 20, 20),
                mix(pixel(&old, 20, 20), pixel(&new, 20, 20), 96)
            );
        }
    }

    #[test]
    fn glass_is_interpolated_before_body_and_global_opacity_is_applied_once() {
        let old = fill(30, 30, [0, 0, 80, 128]);
        let plate = fill(30, 30, [80, 0, 0, 128]);
        let mut fg = Pixmap::new(30, 30).unwrap();
        fg.data_mut().as_chunks_mut::<4>().0[15 * 30 + 15] = [0, 200, 0, 255];
        let mut dst = Pixmap::new(30, 30).unwrap();
        let f = Frame {
            alpha: 0.5,
            body_alpha: 0.5,
            skin: 0.5,
            ..frame(30, 30, 1., 4.)
        };
        assert!(paint(&mut dst.as_mut(), &plate, Some(&old), Some(&fg), f));
        assert_eq!(pixel(&dst, 15, 15), [10, 50, 10, 96]);
        assert_eq!(pixel(&dst, 14, 15), [20, 0, 20, 64]);
        let first = Frame {
            skin: 0.,
            ..frame(30, 30, 1., 4.)
        };
        assert!(paint(&mut dst.as_mut(), &plate, Some(&old), None, first));
        assert!(dst.data() == old.data());
        assert!(paint(&mut dst.as_mut(), &plate, None, None, first));
        assert!(dst.data() == plate.data());
    }

    #[test]
    fn contiguous_copies_and_filtered_rims_match_scalar_taps_through_overshoot() {
        let mut plate = Pixmap::new(248, 143).unwrap();
        for (i, p) in plate.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = [(i % 171) as u8, (i / 248) as u8, (i % 83) as u8, 193];
        }
        let mut result = plate.clone();
        // Shrink, overshoot (repeated texels), then exceed the 32-span limit.
        for (width, dense) in [(218., false), (231., false), (130., true)] {
            let f = Frame {
                x: (248. - width) * 0.5,
                y: 10.3,
                width,
                height: 100.5,
                ..frame(248, 143, 13., 17.)
            };
            assert!(paint(&mut result.as_mut(), &plate, None, None, f));
            let band = bands(248, 248, f.x, width, 13., 17., 17.)[2];
            let taps = (0..band.right - band.left)
                .map(|x| ((band.start + x as i64 * band.step + ONE / 2) >> 16) as u16)
                .collect::<Vec<_>>();
            let mut storage = [(0, 0); 32];
            let spans = copy_spans(&taps, &mut storage);
            assert_eq!(spans.is_empty(), dense);
            assert!(dense || spans.len() > 1);
            for (j, rows) in bands(143, 143, f.y, f.height, 13., 17., 17.).iter().enumerate() {
                for y in rows.left..rows.right {
                    let v = (rows.start + (y - rows.left) as i64 * rows.step).clamp(0, 142 * ONE);
                    let row = (v >> 16) as u32;
                    let weight = ((v >> 8) & 255) as u32;
                    for (i, &x) in taps.iter().enumerate() {
                        let a = pixel(&plate, x as u32, row);
                        let b = pixel(&plate, x as u32, (row + 1).min(142));
                        let expected = if j != 2 {
                            mix(a, b, weight)
                        } else if weight >= 128 {
                            b
                        } else {
                            a
                        };
                        assert_eq!(pixel(&result, (band.left + i) as u32, y as u32), expected);
                    }
                }
            }
        }
    }

    #[test]
    fn resizing_keeps_the_single_pixel_bevel_and_shadow_offsets() {
        let mut plate = Pixmap::new(100, 70).unwrap();
        let rim = [90, 82, 75, 151];
        let shadow = [0, 0, 0, 52];
        for (i, v) in plate.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i % 100, i / 100);
            if matches!(x, 8 | 91) || matches!(y, 8 | 61) {
                *v = rim;
            } else if matches!(x, 6 | 93) || matches!(y, 6 | 63) {
                *v = shadow;
            }
        }
        let mut dst = fill(100, 70, [255; 4]);
        let f = Frame {
            x: 21.,
            y: 13.,
            width: 58.,
            height: 32.,
            ..frame(100, 70, 8., 10.)
        };
        assert!(paint(&mut dst.as_mut(), &plate, None, None, f));
        for (x, y) in [(21, 30), (78, 30), (50, 13), (50, 44)] {
            assert_eq!(pixel(&dst, x, y), rim);
        }
        for (x, y) in [(19, 30), (80, 30), (50, 11), (50, 46)] {
            assert_eq!(pixel(&dst, x, y), shadow);
        }
        for (x, y) in [(50, 4), (50, 53), (90, 30), (10, 30)] {
            assert_eq!(pixel(&dst, x, y), [0; 4]);
        }
    }

    #[test]
    fn long_and_narrow_reversals_preserve_premultiplication_and_clear_padding() {
        let a = fill(42, 70, [0, 0, 46, 70]);
        let b = fill(58, 52, [40, 50, 0, 192]);
        for (w, h) in [
            (1, 2048),
            (2048, 1),
            (12, 1024),
            (1024, 12),
            (1, 1),
            (7, 7),
            (2500, 39),
        ] {
            let mut dst = fill(w + 26, h + 26, [255; 4]);
            let f = Frame {
                x: 7.4,
                y: 6.75,
                width: w as f32,
                height: h as f32,
                radius: w.min(h) as f32 * 0.5,
                previous_radius: 9.,
                skin: 0.38,
                alpha: 0.7,
                ..frame(42, 70, 8., 11.)
            };
            assert!(paint(&mut dst.as_mut(), &a, Some(&b), None, f));
            let before = dst.clone();
            assert!(pixel(&dst, 7 + w / 2, 7 + h / 2)[3] > 0);
            assert!(paint(
                &mut dst.as_mut(),
                &a,
                None,
                None,
                Frame {
                    x: 18.,
                    y: 17.,
                    skin: 1.,
                    ..f
                }
            ));
            assert!(paint(&mut dst.as_mut(), &a, Some(&b), None, f));
            assert!(dst.data() == before.data());
            assert!(dst
                .data()
                .chunks_exact(4)
                .all(|p| p[..3].iter().all(|c| *c <= p[3])));
            assert_eq!(pixel(&dst, w + 25, h + 25), [0; 4]);
        }
    }

    #[test]
    fn row_reuse_matches_bulk_composition_with_clipped_content_and_bottom_fade() {
        let mut plate = fill(84, 72, [40, 90, 120, 165]);
        for (i, p) in plate.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            p[0] = (i % 113) as u8;
        }
        let fg = fill(80, 76, [39, 201, 162, 255]);
        for (dx, dy) in [(-8., -5.), (3., 8.), (90., 20.), (5., -90.)] {
            let f = Frame {
                dx,
                dy,
                bottom_fade: 12.,
                body_alpha: 0.73,
                ..frame(84, 72, 13., 12.)
            };
            let mut expected = plate.clone();
            content(&mut expected.as_mut(), &fg, f, 186, None);
            let mut dst = fill(84, 72, [255; 4]);
            assert!(paint(&mut dst.as_mut(), &plate, None, Some(&fg), f));
            assert!(dst.data() == expected.data());
            if dx < 0. {
                let top = pixel(&dst, 40, 30);
                let bottom = pixel(&dst, 40, 57);
                assert!(top[1] > bottom[1] && bottom[1] >= 90);
                assert_eq!(pixel(&dst, 40, 59), pixel(&plate, 40, 59));
            }
        }
    }

    #[test]
    fn invisible_and_invalid_frames_cannot_retain_the_previous_image() {
        let plate = fill(80, 52, [255; 4]);
        let f = frame(80, 52, 13., 10.);
        for invalid in [
            Frame { alpha: 0., ..f },
            Frame { width: 0., ..f },
            Frame { y: f32::NAN, ..f },
            Frame { margin: 26., ..f },
            Frame { x: 80., ..f },
            Frame {
                dy: f32::INFINITY,
                ..f
            },
        ] {
            let mut dst = plate.clone();
            assert!(!paint(&mut dst.as_mut(), &plate, None, None, invalid));
            assert!(dst.data().iter().all(|v| *v == 0));
        }
    }

    #[test]
    #[ignore = "Optional release timing of synthetic 200% DPI buffers, no windows or live input."]
    fn synthetic_plate_composition_time() {
        use std::{hint::black_box, time::Instant};
        let (w, h) = (956, 1252);
        let mut dst = Pixmap::new(w, h).unwrap();
        let plate = fill(w, h, [21, 24, 30, 241]);
        let old = fill(w, h, [208, 218, 230, 247]);
        let mut fg = Pixmap::new(w, h).unwrap();
        for (i, p) in fg.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if i % 41 < 4 {
                *p = [130, 145, 164, 180]
            }
        }
        let last = frame(w, h, 26., 52.);
        for mode in ["cached", "opening", "skin"] {
            let mut times = Vec::with_capacity(180);
            for n in 0..204 {
                let u = ((n % 24) + 1) as f32 / 24.;
                let p = 1. - (1. - u).powi(3);
                let f = match mode {
                    "opening" => Frame {
                        x: 26. + 300. * (1. - p),
                        width: last.width - 600. * (1. - p),
                        height: 48. + (last.height - 48.) * p,
                        radius: 24. + 28. * p,
                        alpha: (p * 2.).min(1.),
                        body_alpha: ((p - 0.45) * 2.).clamp(0., 1.),
                        ..last
                    },
                    "skin" => Frame {
                        previous_radius: 34.,
                        skin: u,
                        ..last
                    },
                    _ => last,
                };
                let started = Instant::now();
                assert!(paint(
                    black_box(&mut dst.as_mut()),
                    &plate,
                    (mode == "skin").then_some(&old),
                    Some(&fg),
                    f
                ));
                if n >= 24 {
                    times.push(started.elapsed().as_micros());
                }
            }
            times.sort_unstable();
            eprintln!(
                "{mode} synthetic composition only, {}×{}, n={} p50={}us p95={}us p99={}us",
                w,
                h,
                times.len(),
                times[89],
                times[170],
                times[178]
            );
        }
    }
}
