//! User-initiated region capture on a worker. A slow encoder drops wall-clock
//! frame deadlines instead of growing a queue or blocking WinDock's UI.
use super::{
    files::Staging,
    image::Area,
    media::{Foundation, Movie, Muxer, Outcome, CLOCK, ENCODE_ERROR, HZ},
};
use crate::gfx::Surface;
use std::{
    collections::VecDeque,
    mem::size_of,
    path::PathBuf,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::HWND,
    Graphics::Gdi::*,
    Media::Audio::*,
    System::Com::{CoCreateInstance, CLSCTX_ALL},
    UI::WindowsAndMessaging::*,
};

const AUDIO_ERROR: &str = "Audio capture unavailable. Check the selected inputs.";
const CAPTURE_ERROR: &str = "This area could not be recorded";
pub(super) const INTERRUPTED: &str = "Recording interrupted. The completed portion was saved.";

#[derive(Default)]
pub(super) struct Control {
    pub stop: AtomicBool,
    pub pause: AtomicBool,
    pub interrupted: AtomicBool,
    pub elapsed_ms: AtomicU64,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Options {
    pub system: bool,
    pub mic: bool,
    pub cursor: bool,
    pub smooth: bool,
}

fn frame_size(area: Area) -> Option<(u32, u32)> {
    if area.w < 16 || area.h < 16 {
        return None;
    }
    let scale = (1920. / area.w as f64).min(1080. / area.h as f64).min(1.);
    let w = (area.w as f64 * scale).round() as u32 & !1;
    let h = (area.h as f64 * scale).round() as u32 & !1;
    (w >= 16 && h >= 16).then_some((w, h))
}

/// BT.601 limited-range, top down, with 2x2 chroma averaging. NV12 avoids
/// the differing default scan directions of RGB input across Windows codecs.
fn convert(bgra: &[u8], w: usize, h: usize, nv12: &mut [u8]) {
    let (y_plane, uv) = nv12.split_at_mut(w * h);
    for row in 0..h / 2 {
        let row_start = 2 * row * w;
        let top = &bgra[row_start * 4..(row_start + w) * 4];
        let bottom = &bgra[(row_start + w) * 4..(row_start + 2 * w) * 4];
        let (y0, y1) = y_plane[row_start..row_start + 2 * w].split_at_mut(w);
        let uv = &mut uv[row * w..(row + 1) * w];
        for x in (0..w).step_by(2) {
            let mut sum = [0i32; 3];
            for (src, target) in [(top, &mut *y0), (bottom, &mut *y1)] {
                for i in x..x + 2 {
                    let (b, g, r) = (src[i * 4] as i32, src[i * 4 + 1] as i32, src[i * 4 + 2] as i32);
                    target[i] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
                    sum[0] += r;
                    sum[1] += g;
                    sum[2] += b;
                }
            }
            let [r, g, b] = sum;
            uv[x] = (((-38 * r - 74 * g + 112 * b + 512) >> 10) + 128) as u8;
            uv[x + 1] = (((112 * r - 94 * g - 18 * b + 512) >> 10) + 128) as u8;
        }
    }
}

unsafe fn cursor(dc: HDC, area: Area, w: u32, h: u32) {
    let mut info = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    if GetCursorInfo(&mut info).is_err() || info.flags != CURSOR_SHOWING || info.hCursor.is_invalid() {
        return;
    }
    let mut icon = ICONINFO::default();
    let handle = HICON(info.hCursor.0);
    if GetIconInfo(handle, &mut icon).is_err() {
        return;
    }
    let scale_x = |v: i32| (v as f64 * w as f64 / area.w as f64).round() as i32;
    let scale_y = |v: i32| (v as f64 * h as f64 / area.h as f64).round() as i32;
    let x = scale_x(info.ptScreenPos.x - area.x - icon.xHotspot as i32);
    let y = scale_y(info.ptScreenPos.y - area.y - icon.yHotspot as i32);
    let _ = DrawIconEx(
        dc,
        x,
        y,
        handle,
        scale_x(GetSystemMetrics(SM_CXCURSOR)).max(1),
        scale_y(GetSystemMetrics(SM_CYCURSOR)).max(1),
        0,
        None,
        DI_NORMAL,
    );
    if !icon.hbmMask.is_invalid() {
        let _ = DeleteObject(icon.hbmMask);
    }
    if !icon.hbmColor.is_invalid() {
        let _ = DeleteObject(icon.hbmColor);
    }
}

fn frame(surface: &mut Surface, area: Area, w: u32, h: u32, show_cursor: bool) -> Outcome<()> {
    unsafe {
        let screen = GetDC(HWND::default());
        if screen.is_invalid() {
            return Err(CAPTURE_ERROR);
        }
        let target = surface.dc();
        let ok = if area.w == w && area.h == h {
            BitBlt(
                target,
                0,
                0,
                w as i32,
                h as i32,
                screen,
                area.x,
                area.y,
                SRCCOPY | CAPTUREBLT,
            )
            .is_ok()
        } else {
            SetStretchBltMode(target, HALFTONE);
            StretchBlt(
                target,
                0,
                0,
                w as i32,
                h as i32,
                screen,
                area.x,
                area.y,
                area.w as i32,
                area.h as i32,
                SRCCOPY | CAPTUREBLT,
            )
            .as_bool()
        };
        ReleaseDC(HWND::default(), screen);
        if !ok {
            return Err(CAPTURE_ERROR);
        }
        if show_cursor {
            cursor(target, area, w, h);
        }
        let _ = GdiFlush();
    }
    Ok(())
}

struct Input {
    stream: IAudioClient,
    capture: IAudioCaptureClient,
    pcm: VecDeque<i16>,
}

impl Input {
    fn open(loopback: bool) -> Outcome<Self> {
        let init = || -> windows::core::Result<Self> {
            unsafe {
                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let endpoint = enumerator
                    .GetDefaultAudioEndpoint(if loopback { eRender } else { eCapture }, eMultimedia)?;
                let stream: IAudioClient = endpoint.Activate(CLSCTX_ALL, None)?;
                let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
                    | if loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
                let format = WAVEFORMATEX {
                    wFormatTag: WAVE_FORMAT_PCM as u16,
                    nChannels: 2,
                    nSamplesPerSec: HZ,
                    nAvgBytesPerSec: HZ * 4,
                    nBlockAlign: 4,
                    wBitsPerSample: 16,
                    cbSize: 0,
                };
                stream.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, CLOCK, 0, &format, None)?;
                let capture = stream.GetService::<IAudioCaptureClient>()?;
                Ok(Self {
                    stream,
                    capture,
                    pcm: VecDeque::new(),
                })
            }
        };
        init().map_err(|_| AUDIO_ERROR)
    }

    fn start(&mut self) -> Outcome<()> {
        self.pcm.clear();
        unsafe { self.stream.Start() }.map_err(|_| AUDIO_ERROR)
    }

    fn suspend(&mut self) -> Outcome<()> {
        unsafe {
            self.stream.Stop().map_err(|_| AUDIO_ERROR)?;
            self.stream.Reset().map_err(|_| AUDIO_ERROR)?;
        }
        self.pcm.clear();
        Ok(())
    }

    fn drain(&mut self) -> Outcome<()> {
        // One second of backlog at most. A silent render endpoint may deliver no
        // packets at all, in which case the writer supplies silence on the clock.
        unsafe {
            for _ in 0..256 {
                if self.capture.GetNextPacketSize().map_err(|_| AUDIO_ERROR)? == 0 {
                    break;
                }
                let (mut bytes, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                self.capture
                    .GetBuffer(&mut bytes, &mut frames, &mut flags, None, None)
                    .map_err(|_| AUDIO_ERROR)?;
                if frames > HZ * 2 {
                    let _ = self.capture.ReleaseBuffer(frames);
                    return Err(AUDIO_ERROR);
                }
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || bytes.is_null() {
                    self.pcm.resize(self.pcm.len() + frames as usize * 2, 0);
                } else {
                    let src = std::slice::from_raw_parts(bytes, frames as usize * 4);
                    self.pcm
                        .extend(src.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
                }
                self.capture.ReleaseBuffer(frames).map_err(|_| AUDIO_ERROR)?;
                let excess = self.pcm.len().saturating_sub(HZ as usize * 2);
                self.pcm.drain(..excess);
            }
        }
        Ok(())
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        unsafe {
            let _ = self.stream.Stop();
        }
    }
}

fn audio_until(inputs: &mut [Input], mux: &Muxer<'_>, written: &mut i64, until: i64) -> Outcome<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    let end = until * HZ as i64 / CLOCK;
    let mut pcm = Vec::with_capacity(4096);
    while *written < end {
        pcm.clear();
        let count = (end - *written).min(1024);
        for _ in 0..count * 2 {
            let value = inputs
                .iter_mut()
                .map(|s| s.pcm.pop_front().unwrap_or(0) as i32)
                .sum::<i32>();
            let sample = value.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            pcm.extend_from_slice(&sample.to_le_bytes());
        }
        let start = *written * CLOCK / HZ as i64;
        *written += count;
        mux.audio(&pcm, start, *written * CLOCK / HZ as i64 - start)?;
    }
    Ok(())
}

pub(super) fn run(
    area: Area,
    path: PathBuf,
    opt: Options,
    control: &Control,
    closing: &AtomicBool,
) -> Outcome<Movie> {
    if closing.load(Ordering::Acquire) || control.stop.load(Ordering::Acquire) {
        return Err(super::media::CANCELLED);
    }
    let (w, h) = frame_size(area).ok_or("Select a larger recording area")?;
    let mut movie = Movie {
        path,
        redirected: false,
        interrupted: false,
        w,
        h,
        fps: if opt.smooth { 30 } else { 15 },
        audio: opt.system || opt.mic,
        duration: 0,
    };
    let file = Staging::new(&movie.path).ok_or(ENCODE_ERROR)?;
    let mf = Foundation::new()?;
    let mut surface = Surface::new(w, h).ok_or(CAPTURE_ERROR)?;
    let mut nv12 = vec![0; w as usize * h as usize * 3 / 2];
    let mut inputs = Vec::new();
    if opt.system {
        inputs.push(Input::open(true)?);
    }
    if opt.mic {
        inputs.push(Input::open(false)?);
    }
    let mux = Muxer::create(&mf, file.path(), &movie)?;
    let interval = CLOCK / movie.fps as i64;
    let mut start = Instant::now();
    let (mut next, mut audio_position) = (0, 0);
    let mut paused = false;
    let mut last = 0i64;
    if closing.load(Ordering::Acquire) {
        return Err(super::media::CANCELLED);
    }
    for input in &mut inputs {
        input.start()?;
    }
    let captured: Outcome<()> = (|| {
        while !control.stop.load(Ordering::Acquire) && !closing.load(Ordering::Acquire) {
            if control.pause.load(Ordering::Acquire) {
                if !paused {
                    for input in &mut inputs {
                        input.suspend()?;
                    }
                    paused = true;
                }
                std::thread::sleep(Duration::from_millis(35));
                continue;
            }
            if paused {
                start = Instant::now() - Duration::from_nanos(next as u64 * 100);
                for input in &mut inputs {
                    input.start()?;
                }
                paused = false;
            }
            let now = (start.elapsed().as_nanos() / 100) as i64;
            if now < next {
                std::thread::sleep(Duration::from_nanos(((next - now) as u64 * 100).min(12_000_000)));
                continue;
            }
            if now > next + 5 * CLOCK || now > 86_400 * CLOCK {
                return Err(CAPTURE_ERROR);
            }
            let pts = (now / interval) * interval;
            frame(&mut surface, area, w, h, opt.cursor)?;
            convert(surface.bytes(), w as usize, h as usize, &mut nv12);
            mux.video(&nv12, pts, interval)?;
            next = pts + interval;
            last = next;
            control.elapsed_ms.store(last as u64 / 10_000, Ordering::Release);
            for input in &mut inputs {
                input.drain()?;
            }
            audio_until(&mut inputs, &mux, &mut audio_position, (pts - CLOCK / 20).max(0))?;
        }
        if !paused {
            for input in &mut inputs {
                input.drain()?;
            }
        }
        Ok(())
    })();
    // A disconnected audio endpoint or lost capture surface should not
    // destroy frames that the encoder already accepted. Do not publish an
    // incomplete container if the encoder itself failed, though.
    if let Err(problem) = captured {
        if last == 0 || problem == ENCODE_ERROR {
            return Err(problem);
        }
        movie.interrupted = true;
    }
    movie.interrupted |= control.interrupted.load(Ordering::Acquire);
    if last == 0 {
        return Err(super::media::CANCELLED);
    }
    audio_until(&mut inputs, &mux, &mut audio_position, last)?;
    drop(inputs);
    mux.finish()?;
    let output = file.commit().ok_or(ENCODE_ERROR)?;
    movie.path = output.path;
    movie.redirected = output.redirected;
    movie.duration = last;
    Ok(movie)
}

/// Use the production pixel converter without opening a capture source.
#[cfg(test)]
pub(super) fn synthetic_nv12(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    let count = width as usize * height as usize;
    let [r, g, b] = rgb;
    let pixels = [b, g, r, 255].repeat(count);
    let mut output = vec![0u8; count * 3 / 2];
    convert(&pixels, width as usize, height as usize, &mut output);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_scale_is_even_bounded_and_preserves_portrait() {
        let size = |w, h| frame_size(Area { x: -200, y: 0, w, h });
        assert_eq!(size(1025, 719), Some((1024, 718)));
        assert_eq!(size(3840, 2160), Some((1920, 1080)));
        assert_eq!(size(1080, 1920), Some((608, 1080)));
        assert_eq!(size(2, 5), None);
    }

    #[test]
    fn nv12_has_correct_black_white_red_orientation() {
        let mut bytes = Vec::new();
        for y in 0..4 {
            for x in 0..4 {
                let p = if y >= 2 {
                    [0, 0, 255, 0]
                } else if x < 2 {
                    [0, 0, 0, 0]
                } else {
                    [255, 255, 255, 255]
                };
                bytes.extend_from_slice(&p);
            }
        }
        let mut out = vec![0u8; 24];
        convert(&bytes, 4, 4, &mut out);
        assert_eq!(&out[..4], &[16, 16, 235, 235]);
        assert_eq!(&out[8..12], &[82; 4]);
        assert_eq!(&out[16..], &[128, 128, 128, 128, 90, 240, 90, 240]);
    }
}
