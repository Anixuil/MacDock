//! 固定色三段径向光晕。沿用 tiny-skia 的路径抗锯齿和预乘合成，只计算非透明范围内的强度。
use tiny_skia::{FillRule, Mask, Path, PixmapMut, Point, Transform};
use std::cell::RefCell;

/// 同一块玻璃常叠加多束光。缓存只含轮廓覆盖率，不保留画面、颜色或光源位置。
struct Clip {
    path: Path,
    transform: Transform,
    mask: Mask,
}

const MAX_CLIP_BYTES: usize = 2 * 1024 * 1024;
thread_local! {
    static CLIPS: RefCell<Vec<Clip>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn clear_cache() {
    CLIPS.with(|slot| slot.borrow_mut().clear());
}

/// 颜色在三个渐变节点间不变，只有透明度随半径变化。
struct Falloff {
    start: f32,
    inner: f32,
    outer: f32,
    bias: f32,
}

impl Falloff {
    const MID: f32 = 0.46;

    fn new(alpha: u8) -> Self {
        let start = alpha as f32 / 255.;
        let middle = (alpha / 2) as f32 / 255.;
        let outer = -middle / (1. - Self::MID);
        Self { start, inner: (middle - start) / Self::MID, outer, bias: middle - outer * Self::MID }
    }

    #[inline]
    fn alpha(&self, distance: f32) -> u8 {
        let a = if distance < Self::MID {
            self.start + distance * self.inner
        } else {
            self.bias + distance * self.outer
        };
        (a * 255. + 0.5) as u8
    }
}

// 与 tiny-skia 的低精度 SourceOver 采用相同的定点舍入，保留原来半透明边缘的颜色。
#[inline]
fn scale(component: u8, alpha: u8) -> u8 {
    ((component as u16 * alpha as u16 + 255) >> 8) as u8
}

#[inline]
fn over(pixel: &mut [u8], src: [u8; 4], coverage: u8) {
    if coverage == 255 {
        let inverse = 255 - src[3];
        for i in 0..4 {
            pixel[i] = src[i].saturating_add(scale(pixel[i], inverse));
        }
        return;
    }
    if coverage == 0 { return; }
    let inverse = 255 - scale(src[3], coverage);
    for i in 0..4 {
        pixel[i] = scale(src[i], coverage).saturating_add(scale(pixel[i], inverse));
    }
}

/// 只处理无旋转的均匀缩放。复杂变换、超大蒙版和极小图元仍由通用渐变渲染。
pub(super) fn fill(
    dst: &mut PixmapMut, path: &Path, tf: Transform, center: Point,
    radius: f32, rgb: [u8; 3], alpha: u8,
) -> bool {
    if tf.kx != 0. || tf.ky != 0. || tf.sx <= 0. || tf.sx != tf.sy || radius <= 0. {
        return false;
    }
    let Some(inverse) = tf.invert() else { return false };
    let bounds = path.bounds();
    let left = (tf.sx * bounds.left() + tf.tx).floor().max(0.) as usize;
    let top = (tf.sy * bounds.top() + tf.ty).floor().max(0.) as usize;
    let right = ((tf.sx * bounds.right() + tf.tx).ceil() as usize).min(dst.width() as usize);
    let bottom = ((tf.sy * bounds.bottom() + tf.ty).ceil() as usize).min(dst.height() as usize);
    if right <= left || bottom <= top { return true; }
    let width = right - left;
    let height = bottom - top;
    // 保留目标画布原点和轮廓外的抗锯齿余量。把曲线搬到局部原点会改变边缘覆盖率。
    let mask_w = (right as u32 + 2).min(dst.width());
    let mask_h = (bottom as u32 + 2).min(dst.height());
    let bytes = mask_w as usize * mask_h as usize;
    if width * height < 2048 || bytes > MAX_CLIP_BYTES { return false; }
    let unit = Transform::from_translate(-center.x, -center.y).post_scale(1. / radius, 1. / radius);
    let sample = inverse.post_concat(unit);
    CLIPS.with(|slot| {
        // 三个面板会交替画光效。按最近使用顺序保留，整组仍受同一个内存上限约束。
        let mut clips = slot.borrow_mut();
        if let Some(index) = clips.iter().position(|v| v.mask.width() == mask_w && v.mask.height() == mask_h
            && v.transform == tf && v.path == *path) {
            clips[..=index].rotate_right(1);
        } else {
            let mut needed = bytes;
            let mut keep = 0;
            for previous in clips.iter().take(3) {
                needed += previous.mask.data().len();
                if needed > MAX_CLIP_BYTES { break; }
                keep += 1;
            }
            clips.truncate(keep);
            let Some(mut mask) = Mask::new(mask_w, mask_h) else { return false };
            mask.fill_path(path, FillRule::Winding, true, tf);
            clips.insert(0, Clip { mask, path: path.clone(), transform: tf });
        }
        light_rows(dst, &clips[0].mask, [left, top, right, bottom], sample, rgb, alpha);
        true
    })
}

fn light_rows(dst: &mut PixmapMut, mask: &Mask, [left, top, right, bottom]: [usize; 4],
              sample: Transform, rgb: [u8; 3], alpha: u8) {
    let light = Falloff::new(alpha);
    let stride = dst.width() as usize * 4;
    let rows = dst.data_mut().chunks_exact_mut(stride);
    let clips = mask.data().chunks_exact(mask.width() as usize);
    for (index, (row, clip)) in rows.zip(clips).enumerate().take(bottom).skip(top) {
        let dy = (index as f32 + 0.5) * sample.sy + sample.ty;
        let vertical = dy * dy;
        if vertical >= 1. { continue; }
        let span = (1. - vertical).sqrt();
        let start = (((-span - sample.tx) / sample.sx).floor() as usize).max(left);
        let end = (((span - sample.tx) / sample.sx).ceil() as usize).min(right);
        if start >= end { continue; }
        #[cfg(target_arch = "x86_64")]
        let start = start + packed_row(&mut row[4*start..4*end], &clip[start..end], start, sample, vertical, &light, rgb);
        for (col, pixel) in row[4 * start..4 * end].chunks_exact_mut(4).enumerate() {
            let dx = ((start + col) as f32 + 0.5) * sample.sx + sample.tx;
            let a = light.alpha((dx * dx + vertical).sqrt());
            if a != 0 {
                let color = [scale(rgb[0], a), scale(rgb[1], a), scale(rgb[2], a), a];
                over(pixel, color, clip[start + col]);
            }
        }
    }
}

/// x64 基线支持 SSE2。每次处理四个相邻像素，圆角的覆盖率与颜色仍按相同的 8 位规则合成。
#[cfg(target_arch = "x86_64")]
fn packed_row(row: &mut [u8], clip: &[u8], left: usize, sample: Transform,
              vertical: f32, light: &Falloff, rgb: [u8; 3]) -> usize {
    use std::arch::x86_64::*;
    let pixels = row.len() / 4;
    debug_assert_eq!(pixels, clip.len());
    // 每轮迭代都由 16 字节整块约束边界，四个覆盖值与四个 BGRA 像素一一对应。
    unsafe {
        let zero = _mm_setzero_si128();
        let full = _mm_set1_epi16(255);
        let base = _mm_setr_epi16(rgb[0] as i16, rgb[1] as i16, rgb[2] as i16, 255,
            rgb[0] as i16, rgb[1] as i16, rgb[2] as i16, 255);
        let scale8 = |v, a| _mm_srli_epi16::<8>(_mm_add_epi16(_mm_mullo_epi16(v, a), full));
        let falloff = |d| {
            let inner = _mm_add_ps(_mm_set1_ps(light.start), _mm_mul_ps(d, _mm_set1_ps(light.inner)));
            let outer = _mm_add_ps(_mm_set1_ps(light.bias), _mm_mul_ps(d, _mm_set1_ps(light.outer)));
            let use_inner = _mm_cmplt_ps(d, _mm_set1_ps(Falloff::MID));
            let alpha = _mm_or_ps(_mm_and_ps(use_inner, inner), _mm_andnot_ps(use_inner, outer));
            let bytes = _mm_add_ps(_mm_mul_ps(alpha, _mm_set1_ps(255.)), _mm_set1_ps(0.5));
            _mm_cvttps_epi32(_mm_max_ps(bytes, _mm_setzero_ps()))
        };
        let x = _mm_setr_ps(0.5, 1.5, 2.5, 3.5);
        for (i, (block, mask)) in row.chunks_exact_mut(16).zip(clip.chunks_exact(4)).enumerate() {
            let mask = i32::from_le_bytes(mask.try_into().unwrap());
            if mask == 0 { continue; }
            let center = _mm_add_ps(x, _mm_set1_ps((left + 4 * i) as f32));
            let dx = _mm_add_ps(_mm_mul_ps(center, _mm_set1_ps(sample.sx)), _mm_set1_ps(sample.tx));
            let distance = _mm_sqrt_ps(_mm_add_ps(_mm_mul_ps(dx, dx), _mm_set1_ps(vertical)));
            let opacity = falloff(distance);
            let packed = _mm_packs_epi32(opacity, opacity);
            let pairs = _mm_unpacklo_epi16(packed, packed);
            let cover = _mm_unpacklo_epi8(_mm_cvtsi32_si128(mask), zero);
            let covers = _mm_unpacklo_epi16(cover, cover);
            let blend = |alpha, coverage, dst| {
                let src = scale8(base, alpha);
                let (src, a) = if mask == -1 { (src, alpha) } else {
                    (scale8(src, coverage), scale8(alpha, coverage))
                };
                _mm_add_epi16(src, scale8(dst, _mm_sub_epi16(full, a)))
            };
            let dst = _mm_loadu_si128(block.as_ptr().cast());
            let a = blend(_mm_unpacklo_epi32(pairs, pairs), _mm_unpacklo_epi32(covers, covers), _mm_unpacklo_epi8(dst, zero));
            let b = blend(_mm_unpackhi_epi32(pairs, pairs), _mm_unpackhi_epi32(covers, covers), _mm_unpackhi_epi8(dst, zero));
            _mm_storeu_si128(block.as_mut_ptr().cast(), _mm_packus_epi16(a, b));
        }
    }
    pixels / 4 * 4
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::{Color, GradientStop, Paint, Pixmap, RadialGradient, SpreadMode};

    fn reference(dst: &mut PixmapMut, path: &Path, tf: Transform, center: Point, radius: f32, rgb: [u8; 3], alpha: u8) {
        let stop = |at, a| GradientStop::new(at, Color::from_rgba8(rgb[0], rgb[1], rgb[2], a));
        let shader = RadialGradient::new(center, center, radius,
            vec![stop(0., alpha), stop(0.46, alpha / 2), stop(1., 0)], SpreadMode::Pad, Transform::identity()).unwrap();
        dst.fill_path(path, &Paint { shader, anti_alias: true, ..Default::default() }, FillRule::Winding, tf, None);
    }

    #[test]
    fn radial_fill_matches_original_at_different_scales() {
        let mut origin = Pixmap::new(362, 194).unwrap();
        for (i, pixel) in origin.data_mut().chunks_exact_mut(4).enumerate() {
            let a = (i % 255 + 1) as u8;
            pixel.copy_from_slice(&[a / 4, a / 2, a, a]);
        }
        let path = super::super::rrect(0.8, 0.8, 166.4, 88.4, 22.5).unwrap();
        let rgb = [239, 181, 108];
        for (dpi, x, y) in [(1., 0., 0.), (1.25, 2., 4.), (1.5, 8.25, 15.5), (2., -6., -9.)] {
            let tf = Transform::from_row(dpi, 0., 0., dpi, x, y);
            for (center, radius, a) in [(Point::from_xy(40.2, 60.3), 81.7, 36),
                (Point::from_xy(161., 12.), 98., 143), (Point::from_xy(38., 68.), 83., 1)] {
                let mut reference_image = origin.clone();
                let mut result = origin.clone();
                reference(&mut reference_image.as_mut(), &path, tf, center, radius, rgb, a);
                assert!(fill(&mut result.as_mut(), &path, tf, center, radius, rgb, a));
                let differences: Vec<_> = result.data().iter().zip(reference_image.data()).enumerate()
                    .filter(|(_, (a,b))| a != b).map(|(i, (a,b))| (i / 4 % 362, i / 4 / 362, i % 4, a, b)).collect();
                assert!(differences.is_empty(), "dpi={dpi}, alpha={a}, count={}, first={:?}", differences.len(), differences.first());
            }
        }
    }

    #[test]
    fn adjacent_glass_masks_share_a_bounded_cache_and_release_together() {
        clear_cache();
        let mut canvas = Pixmap::new(1720, 400).unwrap();
        let path = super::super::rrect(0.8, 0.8, 64., 54., 19.).unwrap();
        for x in [10., 500., 1000., 10., 1310., 1550., 1560., 1570.] {
            let tf = Transform::from_translate(x, 320.);
            assert!(fill(&mut canvas.as_mut(), &path, tf, Point::from_xy(25., 38.), 44., [88, 37, 206], 61));
            CLIPS.with(|slot| {
                let clips = slot.borrow();
                assert!(clips.len() <= 4);
                assert_eq!(clips[0].transform, tf);
                assert!(clips.iter().map(|c| c.mask.data().len()).sum::<usize>() <= MAX_CLIP_BYTES);
            });
        }
        clear_cache();
        assert!(CLIPS.with(|slot| slot.borrow().is_empty()));
    }
}
