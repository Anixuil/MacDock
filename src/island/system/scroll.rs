//! Stitch user-triggered captures of the same rectangle after a downward scroll.
//! A seam in the shared content removes repeated toolbars at both ends.
use super::image::fits;
use tiny_skia::{IntSize, Pixmap};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) enum Failure {
    Unchanged,
    NoOverlap,
    TooLarge,
}

struct Undo {
    offset: usize,
    tail: Vec<u8>,
    previous: Pixmap,
}

pub(super) struct Scroll {
    last: Pixmap,
    rows: Vec<u8>,
    undo: Option<Undo>,
    pub pages: usize,
}

impl Scroll {
    pub fn new(image: Pixmap) -> Self {
        Self {
            rows: image.data().to_vec(),
            last: image,
            undo: None,
            pages: 1,
        }
    }

    pub fn height(&self) -> usize {
        self.rows.len() / (self.last.width() as usize * 4)
    }

    pub fn can_undo(&self) -> bool {
        self.undo.is_some()
    }

    pub fn undo(&mut self) {
        if let Some(undo) = self.undo.take() {
            self.rows.truncate(undo.offset);
            self.rows.extend(undo.tail);
            self.last = undo.previous;
            self.pages -= 1;
        }
    }

    pub fn append(&mut self, next: Pixmap) -> Result<(), Failure> {
        let (w, h) = (self.last.width(), self.last.height());
        if next.width() != w || next.height() != h || w < 16 || h < 24 {
            return Err(Failure::NoOverlap);
        }
        let (delta, seam) = alignment(&self.last, &next)?;
        let new_h = self.height() + delta;
        if !fits(w, new_h as u32) {
            return Err(Failure::TooLarge);
        }
        let stride = w as usize * 4;
        let offset = (self.height() - h as usize + delta + seam) * stride;
        self.rows
            .try_reserve(delta * stride)
            .map_err(|_| Failure::TooLarge)?;
        let tail = self.rows.split_off(offset);
        self.rows.extend_from_slice(&next.data()[seam * stride..]);
        self.undo = Some(Undo {
            offset,
            tail,
            previous: std::mem::replace(&mut self.last, next),
        });
        self.pages += 1;
        Ok(())
    }

    pub fn finish(self) -> Option<Pixmap> {
        let size = IntSize::from_wh(self.last.width(), self.height() as u32)?;
        Pixmap::from_vec(self.rows, size)
    }
}

const SAMPLES: usize = 48;
type Signature = [u8; SAMPLES];

/// Ignore a narrow margin containing the scrollbar. Include all color channels.
fn signature(p: &Pixmap) -> Vec<Signature> {
    let stride = p.width() as usize * 4;
    let cols: [usize; SAMPLES] = std::array::from_fn(|i| {
        let x = (i + 2) * p.width() as usize / (SAMPLES + 5);
        x * 4 + i % 3
    });
    p.data()
        .chunks_exact(stride)
        .map(|row| cols.map(|i| row[i]))
        .collect()
}

fn similar(a: &Signature, b: &Signature) -> bool {
    let mut errors = 0;
    for (&x, &y) in a.iter().zip(b) {
        if x.abs_diff(y) > 4 {
            errors += 1;
            if errors > 3 {
                return false;
            }
        }
    }
    true
}

fn alignment(old: &Pixmap, new: &Pixmap) -> Result<(usize, usize), Failure> {
    let a = signature(old);
    let b = signature(new);
    let h = a.len();
    if a == b {
        return Err(Failure::Unchanged);
    }
    // Sample only rows that changed in place. A solid background or repeated
    // heading alone is insufficient evidence for a scroll displacement.
    let moving: Vec<_> = (0..h).filter(|&y| !similar(&a[y], &b[y])).collect();
    if moving.len() < 4 {
        return Err(Failure::NoOverlap);
    }
    let min_overlap = (h / 7).max(12);
    let interval = (moving.len() / 96).max(1);
    let mut best = (0usize, 0usize);
    let mut runner = 0usize;
    for delta in 1..=h - min_overlap {
        let mut count = 0usize;
        let mut hits = 0usize;
        for &y in moving.iter().step_by(interval) {
            if y + delta >= h {
                break;
            }
            count += 1;
            if similar(&a[y + delta], &b[y]) {
                hits += 1;
            }
        }
        if hits < 4 || hits * 5 < count * 3 {
            continue;
        }
        let score = hits * 4 - (count - hits) * 2;
        if score > best.0 {
            runner = best.0;
            best = (score, delta);
        } else {
            runner = runner.max(score);
        }
    }
    let (score, delta) = best;
    if score == 0 || runner * 100 >= score * 99 {
        return Err(Failure::NoOverlap);
    }
    // Pick a stable seam. The optimum is near the centre of the longest region
    // with matching content. Reset at a changed banner, video, or sticky footer.
    let (mut span, mut end, mut run) = (0usize, 0usize, 0usize);
    for y in 0..h - delta {
        if similar(&a[y + delta], &b[y]) {
            run += 1;
            if run > span {
                span = run;
                end = y + 1;
            }
        } else {
            run = 0;
        }
    }
    if span < min_overlap / 2 {
        return Err(Failure::NoOverlap);
    }
    Ok((delta, end - span / 2))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(first: u32, decorated: bool) -> Pixmap {
        let mut p = Pixmap::new(72, 180).unwrap();
        for (i, pixel) in p.data_mut().chunks_exact_mut(4).enumerate() {
            let y = i as u32 / 72;
            let v = if decorated && !(14..164).contains(&y) {
                0
            } else {
                ((first + y) * 631 + (first + y) * ((i as u32) % 72) * 103) % 251 + 1
            } as u8;
            pixel.copy_from_slice(&[v, 255 - v, v, 255]);
        }
        p
    }

    #[test]
    fn repeated_toolbars_are_removed_and_undo_restores_seam() {
        let mut state = Scroll::new(frame(0, true));
        state.append(frame(68, true)).unwrap();
        assert_eq!(state.height(), 248);
        state.append(frame(129, true)).unwrap();
        assert_eq!(state.height(), 309);
        state.undo();
        assert_eq!(state.height(), 248);
        let result = state.finish().unwrap();
        let stride = 72 * 4;
        assert_eq!(
            &result.data()[..150 * stride],
            &frame(0, true).data()[..150 * stride]
        );
        assert_eq!(
            &result.data()[150 * stride..],
            &frame(68, true).data()[82 * stride..]
        );
    }

    #[test]
    fn duplicate_and_unrelated_pages_do_not_modify_capture() {
        let mut state = Scroll::new(frame(0, false));
        assert_eq!(state.append(frame(0, false)), Err(Failure::Unchanged));
        let mut different = Pixmap::new(72, 180).unwrap();
        different.fill(tiny_skia::Color::WHITE);
        assert_eq!(state.append(different), Err(Failure::NoOverlap));
        assert_eq!(state.pages, 1);
        assert_eq!(state.finish().unwrap().data(), frame(0, false).data());
    }
}
