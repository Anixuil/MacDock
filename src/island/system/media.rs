//! Media Foundation is optional on Windows N. Load the two system libraries
//! only for a user-requested recording/export, not at WinDock startup.
use super::files::{path_wide, Output, Staging};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::{
    core::{s, w, Interface, GUID, HRESULT, PCWSTR, PROPVARIANT},
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        Media::MediaFoundation::*,
        System::{
            Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED},
            LibraryLoader::*,
        },
    },
};

pub(super) const CLOCK: i64 = 10_000_000;
pub(super) const HZ: u32 = 48_000;
pub(super) const ENCODE_ERROR: &str = "Could not encode the recording";
pub(super) const EXPORT_ERROR: &str = "Could not export this clip";
pub(super) const CANCELLED: &str = "Cancelled";
pub(super) type Outcome<T> = Result<T, &'static str>;

struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}
struct Com;
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

type Raw = *mut c_void;
type CreateInterface = unsafe extern "system" fn(*mut Raw) -> HRESULT;
type CreateBuffer = unsafe extern "system" fn(u32, *mut Raw) -> HRESULT;
type CreateWriter = unsafe extern "system" fn(PCWSTR, Raw, Raw, *mut Raw) -> HRESULT;
type CreateReader = unsafe extern "system" fn(PCWSTR, Raw, *mut Raw) -> HRESULT;
type Startup = unsafe extern "system" fn(u32, u32) -> HRESULT;
type Shutdown = unsafe extern "system" fn() -> HRESULT;

pub(super) struct Foundation {
    new_media_type: CreateInterface,
    new_sample: CreateInterface,
    new_buffer: CreateBuffer,
    new_writer: CreateWriter,
    new_reader: CreateReader,
    shutdown: Shutdown,
    _read_write: Library,
    _platform: Library,
    _com: Com,
}

impl Drop for Foundation {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.shutdown)();
        }
    }
}

impl Foundation {
    pub fn new() -> Outcome<Self> {
        const MSG: &str = "Windows Media Foundation is unavailable";
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().map_err(|_| MSG)?;
            let com = Com;
            let platform = Library(
                LoadLibraryExW(w!("mfplat.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).map_err(|_| MSG)?,
            );
            let read_write = Library(
                LoadLibraryExW(w!("mfreadwrite.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).map_err(|_| MSG)?,
            );
            macro_rules! lookup {
                ($library:expr,$name:literal,$sig:ty) => {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, $sig>(
                        GetProcAddress($library.0, s!($name)).ok_or(MSG)?,
                    )
                };
            }
            let startup = lookup!(platform, "MFStartup", Startup);
            let shutdown = lookup!(platform, "MFShutdown", Shutdown);
            let new_media_type = lookup!(platform, "MFCreateMediaType", CreateInterface);
            let new_sample = lookup!(platform, "MFCreateSample", CreateInterface);
            let new_buffer = lookup!(platform, "MFCreateMemoryBuffer", CreateBuffer);
            let new_writer = lookup!(read_write, "MFCreateSinkWriterFromURL", CreateWriter);
            let new_reader = lookup!(read_write, "MFCreateSourceReaderFromURL", CreateReader);
            startup(MF_VERSION, MFSTARTUP_FULL).ok().map_err(|_| MSG)?;
            Ok(Self {
                new_media_type,
                new_sample,
                new_buffer,
                new_writer,
                new_reader,
                shutdown,
                _read_write: read_write,
                _platform: platform,
                _com: com,
            })
        }
    }

    unsafe fn make<I: Interface>(&self, f: impl FnOnce(*mut Raw) -> HRESULT) -> windows::core::Result<I> {
        let mut result = std::ptr::null_mut();
        f(&mut result).ok()?;
        if result.is_null() {
            return Err(windows::core::Error::empty());
        }
        Ok(I::from_raw(result))
    }

    unsafe fn media_type(&self, major: GUID, subtype: GUID) -> windows::core::Result<IMFMediaType> {
        let t: IMFMediaType = self.make(|out| (self.new_media_type)(out))?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &major)?;
        t.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        Ok(t)
    }

    unsafe fn video(&self, movie: &Movie, output: bool) -> windows::core::Result<IMFMediaType> {
        let t = self.media_type(
            MFMediaType_Video,
            if output {
                MFVideoFormat_H264
            } else {
                MFVideoFormat_NV12
            },
        )?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(movie.w, movie.h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pair(movie.fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        if output {
            let rate = (movie.w * movie.h * movie.fps / 6).clamp(600_000, 14_000_000);
            t.SetUINT32(&MF_MT_AVG_BITRATE, rate)?;
        } else {
            t.SetUINT32(&MF_MT_DEFAULT_STRIDE, movie.w)?;
            t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        }
        Ok(t)
    }

    unsafe fn audio(&self, output: bool) -> windows::core::Result<IMFMediaType> {
        let t = self.media_type(
            MFMediaType_Audio,
            if output {
                MFAudioFormat_AAC
            } else {
                MFAudioFormat_PCM
            },
        )?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, HZ)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        if output {
            t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 16_000)?;
            t.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
        } else {
            t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, HZ * 4)?;
            t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        }
        Ok(t)
    }

    fn sample(&self, bytes: &[u8], start: i64, duration: i64) -> windows::core::Result<IMFSample> {
        unsafe {
            let buffer: IMFMediaBuffer = self.make(|out| (self.new_buffer)(bytes.len() as u32, out))?;
            let mut dst = std::ptr::null_mut();
            buffer.Lock(&mut dst, None, None)?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes.len() as u32)?;
            let s: IMFSample = self.make(|out| (self.new_sample)(out))?;
            s.AddBuffer(&buffer)?;
            s.SetSampleTime(start)?;
            s.SetSampleDuration(duration)?;
            Ok(s)
        }
    }
}

fn pair(a: u32, b: u32) -> u64 {
    ((a as u64) << 32) | b as u64
}

/// Native preview of the selected interval. Keep the optional playback DLL
/// alive until the player releases its final COM reference.
pub(super) struct Preview {
    player: IMFPMediaPlayer,
    _library: Library,
}
impl Drop for Preview {
    fn drop(&mut self) {
        unsafe {
            let _ = self.player.Shutdown();
        }
    }
}
impl Preview {
    pub fn open(hwnd: windows::Win32::Foundation::HWND, path: &Path, range: Trim) -> Outcome<Self> {
        use windows::Win32::Foundation::{BOOL, HWND};
        type Create =
            unsafe extern "system" fn(PCWSTR, BOOL, MFP_CREATION_OPTIONS, Raw, HWND, *mut Raw) -> HRESULT;
        let init = || -> windows::core::Result<Self> {
            unsafe {
                let lib = Library(LoadLibraryExW(
                    w!("mfplay.dll"),
                    None,
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )?);
                let create = std::mem::transmute::<unsafe extern "system" fn() -> isize, Create>(
                    GetProcAddress(lib.0, s!("MFPCreateMediaPlayer"))
                        .ok_or_else(windows::core::Error::empty)?,
                );
                let mut raw = std::ptr::null_mut();
                create(
                    PCWSTR::null(),
                    BOOL(0),
                    MFP_OPTION_NONE,
                    std::ptr::null_mut(),
                    hwnd,
                    &mut raw,
                )
                .ok()?;
                if raw.is_null() {
                    return Err(windows::core::Error::empty());
                }
                let view = Self {
                    player: IMFPMediaPlayer::from_raw(raw),
                    _library: lib,
                };
                let path = path_wide(path);
                let mut item = None;
                view.player
                    .CreateMediaItemFromURL(PCWSTR(path.as_ptr()), true, 0, Some(&mut item))?;
                let item = item.ok_or_else(windows::core::Error::empty)?;
                item.SetStartStopPosition(
                    Some(&MFP_POSITIONTYPE_100NS),
                    Some(&PROPVARIANT::from(range.start)),
                    Some(&MFP_POSITIONTYPE_100NS),
                    Some(&PROPVARIANT::from(range.end)),
                )?;
                view.player.SetMediaItem(&item)?;
                view.player.Play()?;
                Ok(view)
            }
        };
        init().map_err(|_| "Video preview unavailable")
    }
    pub fn refresh(&self) {
        unsafe {
            let _ = self.player.UpdateVideo();
        }
    }
    pub fn toggle(&self) {
        unsafe {
            let _ = if self.player.GetState().ok() == Some(MFP_MEDIAPLAYER_STATE_PLAYING) {
                self.player.Pause()
            } else {
                self.player.Play()
            };
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Movie {
    pub path: PathBuf,
    pub redirected: bool,
    pub interrupted: bool,
    pub w: u32,
    pub h: u32,
    pub fps: u32,
    pub audio: bool,
    pub duration: i64,
}

pub(super) struct Muxer<'a> {
    mf: &'a Foundation,
    writer: IMFSinkWriter,
    video: u32,
    audio: Option<u32>,
}

impl<'a> Muxer<'a> {
    pub fn create(mf: &'a Foundation, path: &Path, movie: &Movie) -> Outcome<Self> {
        let create = || -> windows::core::Result<Self> {
            unsafe {
                let file = path_wide(path);
                let writer: IMFSinkWriter = mf.make(|out| {
                    (mf.new_writer)(
                        PCWSTR(file.as_ptr()),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        out,
                    )
                })?;
                let video = writer.AddStream(&mf.video(movie, true)?)?;
                let audio = if movie.audio {
                    Some(writer.AddStream(&mf.audio(true)?)?)
                } else {
                    None
                };
                writer.SetInputMediaType(video, &mf.video(movie, false)?, None)?;
                if let Some(id) = audio {
                    writer.SetInputMediaType(id, &mf.audio(false)?, None)?;
                }
                writer.BeginWriting()?;
                Ok(Self {
                    mf,
                    writer,
                    video,
                    audio,
                })
            }
        };
        create().map_err(|_| ENCODE_ERROR)
    }

    pub fn video(&self, nv12: &[u8], time: i64, duration: i64) -> Outcome<()> {
        let s = self.mf.sample(nv12, time, duration).map_err(|_| ENCODE_ERROR)?;
        self.write(self.video, &s)
    }

    fn write(&self, id: u32, sample: &IMFSample) -> Outcome<()> {
        unsafe { self.writer.WriteSample(id, sample) }.map_err(|_| ENCODE_ERROR)
    }

    pub fn audio(&self, pcm: &[u8], time: i64, duration: i64) -> Outcome<()> {
        let id = self.audio.ok_or(ENCODE_ERROR)?;
        let s = self.mf.sample(pcm, time, duration).map_err(|_| ENCODE_ERROR)?;
        self.write(id, &s)
    }

    pub fn finish(self) -> Outcome<()> {
        unsafe { self.writer.Finalize() }.map_err(|_| ENCODE_ERROR)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Trim {
    pub start: i64,
    pub end: i64,
}
impl Trim {
    pub fn parse(start: &str, end: &str, total: i64) -> Option<Self> {
        fn ticks(s: &str) -> Option<i64> {
            let v = s.trim().replace(',', ".").parse::<f64>().ok()?;
            if !v.is_finite() || !(0.0..=86400.).contains(&v) {
                return None;
            }
            Some((v * CLOCK as f64).round() as i64)
        }
        let start = ticks(start)?;
        let end = ticks(end)?.min(total);
        (start < end).then_some(Self { start, end })
    }

    fn intersect(self, pts: i64, duration: i64) -> Option<(i64, i64)> {
        let first = pts.max(self.start);
        let last = pts.saturating_add(duration).min(self.end);
        (last > first).then_some((first - self.start, last - first))
    }
}

fn open_reader(mf: &Foundation, movie: &Movie, range: Trim, audio: bool) -> Outcome<IMFSourceReader> {
    let open = || -> windows::core::Result<IMFSourceReader> {
        unsafe {
            let source = path_wide(&movie.path);
            let reader: IMFSourceReader =
                mf.make(|out| (mf.new_reader)(PCWSTR(source.as_ptr()), std::ptr::null_mut(), out))?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            let video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
            reader.SetStreamSelection(video, true)?;
            reader.SetCurrentMediaType(
                video,
                None,
                &mf.media_type(MFMediaType_Video, MFVideoFormat_NV12)?,
            )?;
            if reader.GetCurrentMediaType(video)?.GetUINT64(&MF_MT_FRAME_SIZE)? != pair(movie.w, movie.h) {
                return Err(windows::core::Error::empty());
            }
            if audio {
                let audio = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
                reader.SetStreamSelection(audio, true)?;
                reader.SetCurrentMediaType(audio, None, &mf.audio(false)?)?;
            }
            if range.start > 0 {
                reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(range.start))?;
            }
            Ok(reader)
        }
    };
    open().map_err(|_| EXPORT_ERROR)
}

/// Decode from the previous keyframe, then re-encode the requested interval.
/// Never export compressed packets starting mid-GOP. The original recording
/// is kept intact even if the user cancels at the last moment.
pub(super) fn export(movie: &Movie, range: Trim, target: &Path, cancel: &AtomicBool) -> Outcome<Output> {
    if movie.path == target
        || std::fs::canonicalize(target).is_ok_and(|p| Some(p) == std::fs::canonicalize(&movie.path).ok())
    {
        return Err("Choose a different file for the clip");
    }
    let mf = Foundation::new()?;
    let file = Staging::new(target).ok_or(EXPORT_ERROR)?;
    let reader = open_reader(&mf, movie, range, movie.audio)?;
    let mux = Muxer::create(&mf, file.path(), movie)?;
    let (mut video_done, mut audio_done, mut wrote_video) = (false, !movie.audio, false);
    while !(video_done && audio_done) {
        if cancel.load(Ordering::Acquire) {
            return Err(CANCELLED);
        }
        let (mut id, mut flags, mut stamp, mut sample) = (0u32, 0u32, 0i64, None);
        unsafe {
            reader
                .ReadSample(
                    MF_SOURCE_READER_ANY_STREAM.0 as u32,
                    0,
                    Some(&mut id),
                    Some(&mut flags),
                    Some(&mut stamp),
                    Some(&mut sample),
                )
                .map_err(|_| EXPORT_ERROR)?;
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err(EXPORT_ERROR);
            }
            if id == MF_SOURCE_READER_ALL_STREAMS.0 as u32
                && flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0
            {
                break;
            }
            let ty = reader.GetCurrentMediaType(id).map_err(|_| EXPORT_ERROR)?;
            let audio = ty.GetGUID(&MF_MT_MAJOR_TYPE).map_err(|_| EXPORT_ERROR)? == MFMediaType_Audio;
            if stamp >= range.end || flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                if audio {
                    audio_done = true;
                } else {
                    video_done = true;
                }
                if !(video_done && audio_done) {
                    reader.SetStreamSelection(id, false).map_err(|_| EXPORT_ERROR)?;
                }
                continue;
            }
            let Some(sample) = sample else { continue };
            let duration = sample.GetSampleDuration().unwrap_or(if audio {
                CLOCK * 1024 / HZ as i64
            } else {
                CLOCK / movie.fps as i64
            });
            let Some((at, len)) = range.intersect(stamp, duration) else {
                continue;
            };
            if audio {
                let data = sample.ConvertToContiguousBuffer().map_err(|_| EXPORT_ERROR)?;
                let (mut ptr, mut available) = (std::ptr::null_mut(), 0u32);
                data.Lock(&mut ptr, None, Some(&mut available))
                    .map_err(|_| EXPORT_ERROR)?;
                let frame = |ticks: i64| ((ticks * HZ as i64 + CLOCK / 2) / CLOCK) as usize;
                let skip = frame(range.start.saturating_sub(stamp).max(0));
                let take = frame(len).min((available as usize / 4).saturating_sub(skip));
                let result = if !ptr.is_null() && take > 0 {
                    mux.audio(std::slice::from_raw_parts(ptr.add(skip * 4), take * 4), at, len)
                } else {
                    Ok(())
                };
                data.Unlock().map_err(|_| EXPORT_ERROR)?;
                result?;
            } else {
                sample.SetSampleTime(at).map_err(|_| EXPORT_ERROR)?;
                sample.SetSampleDuration(len).map_err(|_| EXPORT_ERROR)?;
                mux.write(mux.video, &sample)?;
                wrote_video = true;
            }
        }
    }
    if !wrote_video {
        return Err(EXPORT_ERROR);
    }
    mux.finish()?;
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED);
    }
    file.commit().ok_or(EXPORT_ERROR)
}

pub(super) const GIF_DURATION: &str = "Select at most 15 seconds for a GIF";
pub(super) fn gif_allowed(range: Trim) -> bool {
    range.end > range.start && range.end - range.start <= 15 * CLOCK
}

fn rgb(data: &[u8], w: usize, h: usize, out_w: usize, out_h: usize) -> Vec<u8> {
    // The encoder expects RGB, while our source reader decodes to NV12.
    let (luma, uv) = data.split_at(w * h);
    let mut pixels = Vec::with_capacity(out_w * out_h * 3);
    let byte = |n: i32| ((n + 128) >> 8).clamp(0, 255) as u8;
    for y in 0..out_h {
        let row = y * h / out_h;
        for x in 0..out_w {
            let col = x * w / out_w;
            let channel = row / 2 * w + (col & !1);
            let light = 298 * (luma[row * w + col] as i32 - 16);
            let u = uv[channel] as i32 - 128;
            let v = uv[channel + 1] as i32 - 128;
            pixels.extend_from_slice(&[
                byte(light + 409 * v),
                byte(light - 100 * u - 208 * v),
                byte(light + 516 * u),
            ]);
        }
    }
    pixels
}

fn read_pixels(sample: &IMFSample, output: &mut [u8]) -> Outcome<()> {
    unsafe {
        let data = sample.ConvertToContiguousBuffer().map_err(|_| EXPORT_ERROR)?;
        if let Ok(plane) = data.cast::<IMF2DBuffer>() {
            if plane.GetContiguousLength().map_err(|_| EXPORT_ERROR)? as usize != output.len() {
                return Err(EXPORT_ERROR);
            }
            return plane.ContiguousCopyTo(output).map_err(|_| EXPORT_ERROR);
        }
        let (mut ptr, mut size) = (std::ptr::null_mut(), 0u32);
        data.Lock(&mut ptr, None, Some(&mut size))
            .map_err(|_| EXPORT_ERROR)?;
        let valid = !ptr.is_null() && size as usize == output.len();
        if valid {
            std::ptr::copy_nonoverlapping(ptr, output.as_mut_ptr(), output.len());
        }
        data.Unlock().map_err(|_| EXPORT_ERROR)?;
        if valid {
            Ok(())
        } else {
            Err(EXPORT_ERROR)
        }
    }
}

pub(super) fn export_gif(movie: &Movie, range: Trim, path: &Path, cancel: &AtomicBool) -> Outcome<Output> {
    use std::io::{BufWriter, Write};
    if !gif_allowed(range) {
        return Err(GIF_DURATION);
    }
    let mf = Foundation::new()?;
    let reader = open_reader(&mf, movie, range, false)?;
    let file = Staging::new(path).ok_or(EXPORT_ERROR)?;
    let stream = BufWriter::new(std::fs::File::create(file.path()).map_err(|_| EXPORT_ERROR)?);
    let (w, h) = (movie.w as usize, movie.h as usize);
    let ratio = (800. / w as f64).min(640. / h as f64).min(1.);
    let (out_w, out_h) = (
        (ratio * w as f64).round().max(1.) as u16,
        (ratio * h as f64).round().max(1.) as u16,
    );
    let mut encoder = gif::Encoder::new(stream, out_w, out_h, &[]).map_err(|_| EXPORT_ERROR)?;
    encoder
        .set_repeat(gif::Repeat::Infinite)
        .map_err(|_| EXPORT_ERROR)?;
    let mut data = vec![0u8; w * h * 3 / 2];
    let step = CLOCK / 10;
    let mut next = range.start;
    let mut wrote = false;
    while next < range.end {
        if cancel.load(Ordering::Acquire) {
            return Err(CANCELLED);
        }
        let (mut flags, mut stamp, mut sample) = (0u32, 0i64, None);
        unsafe {
            reader
                .ReadSample(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut stamp),
                    Some(&mut sample),
                )
                .map_err(|_| EXPORT_ERROR)?;
        }
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return Err(EXPORT_ERROR);
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 || stamp >= range.end {
            break;
        }
        let Some(sample) = sample else { continue };
        let duration = unsafe { sample.GetSampleDuration() }.unwrap_or(CLOCK / movie.fps as i64);
        if stamp.saturating_add(duration) <= next {
            continue;
        }
        read_pixels(&sample, &mut data)?;
        let pixels = rgb(&data, w, h, out_w as usize, out_h as usize);
        let mut frame = gif::Frame::from_rgb_speed(out_w, out_h, &pixels, 15);
        // Hold a frame across a dropped recording deadline rather than running
        // the GIF faster than the selected portion of the recording.
        let finish = (next + step)
            .max(stamp.saturating_add(duration).min(range.end) - step)
            .min(range.end);
        frame.delay = ((finish - next + CLOCK / 200) / (CLOCK / 100)).max(1) as u16;
        encoder.write_frame(&frame).map_err(|_| EXPORT_ERROR)?;
        wrote = true;
        next = finish;
    }
    if !wrote {
        return Err(EXPORT_ERROR);
    }
    let mut sink = encoder.into_inner().map_err(|_| EXPORT_ERROR)?;
    sink.flush().map_err(|_| EXPORT_ERROR)?;
    drop(sink);
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED);
    }
    file.commit().ok_or(EXPORT_ERROR)
}

#[cfg(test)]
#[path = "media_native.rs"]
mod native_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clip_range_rebases_crossing_samples_and_rejects_nonfinite_times() {
        let range = Trim::parse("1,5", "4", 3 * CLOCK).unwrap();
        assert_eq!(
            range,
            Trim {
                start: CLOCK * 3 / 2,
                end: 3 * CLOCK
            }
        );
        assert_eq!(range.intersect(CLOCK, CLOCK), Some((0, CLOCK / 2)));
        assert_eq!(range.intersect(2 * CLOCK, 2 * CLOCK), Some((CLOCK / 2, CLOCK)));
        assert_eq!(range.intersect(3 * CLOCK, 1), None);
        for (a, b) in [("nan", "4"), ("0", "inf"), ("1", "1"), ("2", "0"), ("-1", "2")] {
            assert!(Trim::parse(a, b, 4 * CLOCK).is_none());
        }
    }

    #[test]
    fn gif_is_bounded_and_converts_nv12_to_full_rgb() {
        assert!(gif_allowed(Trim {
            start: CLOCK,
            end: 16 * CLOCK
        }));
        assert!(!gif_allowed(Trim {
            start: 0,
            end: 15 * CLOCK + 1
        }));
        let result = rgb(&[16, 235, 16, 235, 128, 128], 2, 2, 2, 2);
        assert_eq!(&result[..6], &[0, 0, 0, 255, 255, 255]);
    }
}
