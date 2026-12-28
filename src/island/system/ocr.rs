//! Local OCR with overlapping strips. Each word belongs to exactly one
//! tile by centre point. Pixel coordinates are transformed back to the full
//! screenshot before allowing the user to edit or translate individual lines.
use super::{
    image::{Area, Point},
    media::{Outcome, CANCELLED},
};
use std::sync::atomic::{AtomicBool, Ordering};
use tiny_skia::Pixmap;
use windows::{
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
    Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
};

const UNAVAILABLE: &str = "Text recognition unavailable";

#[derive(Clone)]
pub(super) struct Line {
    pub bounds: Area,
    pub value: String,
}

#[derive(Debug, Clone, Copy)]
struct Strip {
    start: u32,
    size: u32,
    from: u32,
    to: u32,
}
impl Strip {
    fn owns(self, midpoint: f32) -> bool {
        let global = midpoint + self.start as f32;
        global >= self.from as f32 && global < self.to as f32
    }
}

fn strips(size: u32, limit: u32) -> Vec<Strip> {
    if size <= limit {
        return vec![Strip {
            start: 0,
            size,
            from: 0,
            to: size,
        }];
    }
    let margin = (limit / 8).min(96);
    let pieces = size.div_ceil(limit - 2 * margin);
    let stride = size.div_ceil(pieces);
    let mut output = Vec::new();
    let mut from = 0;
    while from < size {
        let to = (from + stride).min(size);
        let start = from.saturating_sub(margin);
        output.push(Strip {
            start,
            size: (to + margin).min(size) - start,
            from,
            to,
        });
        from = to;
    }
    output
}

impl Area {
    pub fn union(self, other: Area) -> Area {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = (self.x + self.w as i32).max(other.x + other.w as i32);
        let bottom = (self.y + self.h as i32).max(other.y + other.h as i32);
        Area {
            x,
            y,
            w: (right - x) as u32,
            h: (bottom - y) as u32,
        }
    }
    pub fn contains(self, p: Point) -> bool {
        p.x >= self.x && p.y >= self.y && p.x < self.x + self.w as i32 && p.y < self.y + self.h as i32
    }
}

fn recognize_tile(
    engine: &OcrEngine,
    image: &Pixmap,
    x: Strip,
    y: Strip,
) -> windows::core::Result<Vec<Line>> {
    let writer = DataWriter::new()?;
    if x.size == image.width() {
        let stride = image.width() as usize * 4;
        writer.WriteBytes(&image.data()[y.start as usize * stride..(y.start + y.size) as usize * stride])?;
    } else {
        let rect = Area {
            x: x.start as i32,
            y: y.start as i32,
            w: x.size,
            h: y.size,
        };
        let tile = rect.crop(image).ok_or_else(windows::core::Error::empty)?;
        writer.WriteBytes(tile.data())?;
    }
    let buffer = writer.DetachBuffer()?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        x.size as i32,
        y.size as i32,
    )?;
    let result = engine.RecognizeAsync(&bitmap)?.get()?;
    let mut output = Vec::new();
    for line in result.Lines()? {
        let mut partial = false;
        let mut words = Vec::new();
        let mut region: Option<Area> = None;
        for word in line.Words()? {
            let r = word.BoundingRect()?;
            if r.Width <= 0. || r.Height <= 0. || !x.owns(r.X + r.Width / 2.) || !y.owns(r.Y + r.Height / 2.)
            {
                partial = true;
                continue;
            }
            let point = |a: f32, b: f32| {
                Point {
                    x: a as i32 + x.start as i32,
                    y: b as i32 + y.start as i32,
                }
                .clamp(image.width(), image.height())
            };
            let rect = Area::between(
                point(r.X.floor(), r.Y.floor()),
                point((r.X + r.Width).ceil() - 1., (r.Y + r.Height).ceil() - 1.),
            );
            region = Some(region.map_or(rect, |old| old.union(rect)));
            words.push(word.Text()?.to_string());
        }
        if let Some(bounds) = region {
            let value = if partial {
                words.join(" ")
            } else {
                line.Text()?.to_string()
            };
            if !value.trim().is_empty() {
                output.push(Line { bounds, value });
            }
        }
    }
    Ok(output)
}

pub(super) fn read(image: &Pixmap, cancel: &AtomicBool) -> Outcome<Vec<Line>> {
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { RoUninitialize() }
        }
    }
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(|_| UNAVAILABLE)?;
    let _apt = Apartment;
    let engine = OcrEngine::TryCreateFromUserProfileLanguages()
        .or_else(|_| {
            let available = OcrEngine::AvailableRecognizerLanguages()?;
            OcrEngine::TryCreateFromLanguage(&available.GetAt(0)?)
        })
        .map_err(|_| UNAVAILABLE)?;
    let limit = OcrEngine::MaxImageDimension().map_err(|_| UNAVAILABLE)?.min(4096);
    if limit < 128 {
        return Err(UNAVAILABLE);
    }
    let mut lines = Vec::new();
    let mut text_units = 0;
    for y in strips(image.height(), limit) {
        for x in strips(image.width(), limit) {
            if cancel.load(Ordering::Acquire) {
                return Err(CANCELLED);
            }
            for line in recognize_tile(&engine, image, x, y).map_err(|_| UNAVAILABLE)? {
                text_units += line.value.encode_utf16().count() + 2;
                if text_units > 32_760 || lines.len() >= 2_048 {
                    return Err("Too much text. Select a smaller area.");
                }
                lines.push(line);
            }
        }
    }
    lines.sort_by_key(|l| (l.bounds.y, l.bounds.x));
    if lines.is_empty() {
        Err("No text found in this selection")
    } else {
        Ok(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Requires local Windows OCR and an installed recognizer. Only synthetic inputs, no screen capture."]
    fn native_ocr_reads_synthetic_memory_bitmap() {
        use windows::{
            core::w,
            Win32::{Foundation::COLORREF, Graphics::Gdi::*},
        };
        assert!(
            std::env::var("WINDOCK_ISLAND_NATIVE").as_deref() == Ok("1"),
            "Explicit opt-in required: WINDOCK_ISLAND_NATIVE=1"
        );

        // A new memory DIB only. Never acquire a screen DC or enumerate windows.
        let (w, h) = (640, 204);
        let mut canvas = crate::gfx::Surface::new(w, h).expect("Could not create an in-memory Windows DIB");
        canvas.bytes().fill(255);
        let message: Vec<_> = "Test 12345".encode_utf16().collect();
        unsafe {
            let dc = canvas.dc();
            let font = CreateFontW(
                -78,
                0,
                0,
                0,
                500,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                OUT_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                ANTIALIASED_QUALITY.0 as u32,
                0,
                w!("Segoe UI"),
            );
            assert!(!font.is_invalid(), "Could not create the synthetic OCR font");
            let previous = SelectObject(dc, font);
            SetTextColor(dc, COLORREF(0));
            SetBkMode(dc, TRANSPARENT);
            let painted = TextOutW(dc, 76, 46, &message).as_bool();
            let flushed = GdiFlush().as_bool();
            SelectObject(dc, previous);
            let _ = DeleteObject(font);
            assert!(painted && flushed, "Windows GDI failed to render the test string");
        }
        let mut pixels = canvas.bytes().to_vec();
        for pixel in pixels.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        let image = Pixmap::from_vec(pixels, tiny_skia::IntSize::from_wh(w, h).unwrap()).unwrap();
        let lines = read(&image, &AtomicBool::new(false)).unwrap_or_else(|why| {
            panic!("Windows OCR failed ({why}). Check OCR language components and package support.")
        });
        let normalized: String = lines
            .iter()
            .flat_map(|line| line.value.chars())
            .filter(|c| !c.is_whitespace())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        assert!(
            normalized.contains("12345") || normalized.contains("test"),
            "Windows OCR did not recognize the synthetic text, got {normalized:?}"
        );
        assert!(
            lines.iter().all(|line| line.bounds.x >= 0
                && line.bounds.y >= 0
                && line.bounds.w > 0
                && line.bounds.h > 0
                && line.bounds.x as u32 + line.bounds.w <= w
                && line.bounds.y as u32 + line.bounds.h <= h),
            "OCR produced an out-of-image line"
        );
        eprintln!(
            "Memory-only OCR recognized {normalized:?}, {} line(s)",
            lines.len()
        );
    }

    #[test]
    fn overlap_never_duplicates_centres_and_stays_within_ocr_budget() {
        for size in [1, 4096, 4097, 16091, 32768, 65000] {
            let tiles = strips(size, 4096);
            assert!(tiles.iter().all(|s| s.size <= 4096 && s.start + s.size <= size));
            for x in (0..size).step_by(23) {
                assert_eq!(
                    tiles
                        .iter()
                        .filter(|s| s.owns(x as f32 + 0.5 - s.start as f32))
                        .count(),
                    1
                );
            }
            for pair in tiles.windows(2) {
                let cut = pair[0].to;
                assert_eq!(cut, pair[1].from);
                assert!(pair[0].start + pair[0].size > pair[1].start);
                assert!(!pair[0].owns((cut - pair[0].start) as f32));
                assert!(pair[1].owns((cut - pair[1].start) as f32));
            }
        }
    }

    #[test]
    fn unions_match_physical_coordinates_and_do_not_overlap_exclusive_edges() {
        let first = Area {
            x: 20,
            y: 1000,
            w: 110,
            h: 40,
        };
        let last = Area {
            x: 10,
            y: 2060,
            w: 190,
            h: 70,
        };
        assert_eq!(
            first.union(last),
            Area {
                x: 10,
                y: 1000,
                w: 190,
                h: 1130
            }
        );
        assert!(first.contains(Point { x: 20, y: 1000 }));
        assert!(!first.contains(Point { x: 130, y: 1000 }));
    }
}
