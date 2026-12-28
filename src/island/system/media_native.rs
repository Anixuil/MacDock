//! Opt-in Windows codec integration. No HWND, device, screen, microphone,
//! playback sink or user file participates in these tests.
use super::*;
use crate::island::system::record::synthetic_nv12;
use std::{
    fs, io,
    os::windows::fs::MetadataExt,
    time::{SystemTime, UNIX_EPOCH},
};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

struct Scratch {
    dir: PathBuf,
    outputs: Vec<PathBuf>,
    cleaned: bool,
}

fn plain_directory(p: &Path) -> io::Result<()> {
    let info = fs::symlink_metadata(p)?;
    if info.is_dir() && info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 {
        return Ok(());
    }
    Err(io::Error::other(
        "Expected a normal project directory without reparse points",
    ))
}

impl Scratch {
    fn create() -> io::Result<Self> {
        let root =
            option_env!("CARGO_MANIFEST_DIR").ok_or_else(|| io::Error::other("Missing project root"))?;
        let target = Path::new(root).join("target");
        plain_directory(&target)?;
        let base = target.join("island-native-check");
        if let Err(e) = fs::create_dir(&base) {
            if e.kind() != io::ErrorKind::AlreadyExists {
                return Err(e);
            }
        }
        plain_directory(&base)?;
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = base.join(format!("mf-{}-{nonce}", std::process::id()));
        fs::create_dir(&dir)?;
        Ok(Self {
            dir,
            outputs: Vec::new(),
            cleaned: false,
        })
    }

    fn saved(&mut self, output: Output, filename: &str) {
        let expected = self.dir.join(filename);
        assert_eq!(
            output.path.parent(),
            Some(self.dir.as_path()),
            "Codec escaped its test folder"
        );
        self.outputs.push(output.path.clone());
        assert!(
            !output.redirected,
            "Unexpected output redirection in private codec folder"
        );
        assert_eq!(output.path, expected);
        assert!(
            fs::metadata(expected).unwrap().len() > 0,
            "Encoded {filename} is empty"
        );
    }

    fn cleanup(&mut self) -> io::Result<()> {
        if self.cleaned {
            return Ok(());
        }
        plain_directory(&self.dir)?;
        // Only remove outputs returned by our encoder in this newly created
        // directory. Never enumerate, glob or recursively remove anything.
        for path in &self.outputs {
            if path.parent() != Some(self.dir.as_path()) {
                return Err(io::Error::other("Unexpected cleanup target"));
            }
            if let Err(e) = fs::remove_file(path) {
                if e.kind() != io::ErrorKind::NotFound {
                    return Err(e);
                }
            }
        }
        fs::remove_dir(&self.dir)?;
        self.cleaned = true;
        Ok(())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(err) = self.cleanup() {
            eprintln!("Synthetic codec fixture cleanup failed: {err}");
        }
    }
}

fn write_synthetic(movie: &Movie) -> Output {
    let file = Staging::new(&movie.path).expect("Cannot create local test writer");
    let mf =
        Foundation::new().expect("Windows Media Foundation is required (Media Feature Pack on Windows N)");
    let mux = Muxer::create(&mf, file.path(), movie).expect("Cannot start Windows H.264 / AAC MP4 encoder");
    let frames = [[255, 0, 0], [0, 255, 0], [0, 0, 255]].map(|rgb| synthetic_nv12(movie.w, movie.h, rgb));
    // Two seconds at 30 fps. Each frame has exactly 1,600 stereo sample pairs,
    // all zero, produced as bytes and sent straight to the sink writer.
    let silence = vec![0u8; 4 * (HZ / movie.fps) as usize];
    for index in 0..movie.fps * 2 {
        let at = |n: u32| i64::from(n) * CLOCK / i64::from(movie.fps);
        let pts = at(index);
        let duration = at(index + 1) - pts;
        let color = if pts < CLOCK / 2 {
            0
        } else if pts < 3 * CLOCK / 2 {
            1
        } else {
            2
        };
        mux.video(&frames[color], pts, duration)
            .expect("Windows H.264 rejected the generated NV12 frame");
        mux.audio(&silence, pts, duration)
            .expect("Windows AAC rejected the generated digital silence");
    }
    mux.finish()
        .expect("Windows Media Foundation could not finalize the MP4 index");
    file.commit().expect("Could not publish the finalized test MP4")
}

fn read_stream(reader: &IMFSourceReader, stream: u32, mut on_sample: impl FnMut(&IMFSample, i64)) {
    for _ in 0..512 {
        let (mut flags, mut pts, mut sample) = (0u32, 0i64, None);
        unsafe {
            reader
                .ReadSample(
                    stream,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut pts),
                    Some(&mut sample),
                )
                .expect("Media Foundation failed while decoding a synthetic sample");
        }
        assert_eq!(
            flags & MF_SOURCE_READERF_ERROR.0 as u32,
            0,
            "Media Foundation source reader reported an error"
        );
        if let Some(sample) = sample {
            on_sample(&sample, pts);
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return;
        }
    }
    panic!("Synthetic MP4 did not reach end-of-stream within 512 reads");
}

fn silence_samples(sample: &IMFSample) -> usize {
    unsafe {
        let buffer = sample
            .ConvertToContiguousBuffer()
            .expect("Could not read the decoded PCM buffer");
        let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
        buffer
            .Lock(&mut ptr, None, Some(&mut len))
            .expect("Could not lock decoded PCM");
        let valid = !ptr.is_null() && len > 0 && len % 4 == 0 && len <= HZ * 4;
        let peak = if valid {
            std::slice::from_raw_parts(ptr, len as usize)
                .chunks_exact(2)
                .map(|v| i16::from_le_bytes([v[0], v[1]]).unsigned_abs())
                .max()
                .unwrap_or(0)
        } else {
            0
        };
        buffer.Unlock().expect("Could not unlock decoded PCM");
        assert!(valid, "Invalid PCM byte count: {len}");
        assert!(
            peak < 1024,
            "Unexpected signal in digitally silent AAC data: {peak}"
        );
        (len / 4) as usize
    }
}

/// Preview decoding deliberately terminates in memory. No interactive player
/// or audio endpoint is created, even when the clip carries an audio stream.
fn verify_mp4(movie: &Movie, trimmed: bool) {
    let mf = Foundation::new().expect("Windows Media Foundation is required for preview decoding");
    let range = Trim {
        start: 0,
        end: movie.duration,
    };
    let reader =
        open_reader(&mf, movie, range, true).expect("Cannot open the H.264 and AAC streams for decoding");
    let mut nv12 = vec![0u8; movie.w as usize * movie.h as usize * 3 / 2];
    let mut count = 0usize;
    let mut last_pts = None;
    let mut colors = [false; 3];
    read_stream(
        &reader,
        MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
        |sample, pts| {
            assert!(
                last_pts.is_none_or(|old| pts >= old),
                "Video timestamps are not monotonic"
            );
            if count == 0 {
                assert!(
                    pts.abs() < CLOCK / 10,
                    "First preview frame did not rebase to zero: {pts}"
                );
            }
            read_pixels(sample, &mut nv12).expect("Cannot map the decoded NV12 preview");
            let image = rgb(&nv12, movie.w as usize, movie.h as usize, 4, 4);
            let centre = &image[30..33];
            let key = centre.iter().enumerate().max_by_key(|(_, v)| **v).unwrap().0;
            assert!(
                centre[key] > 150,
                "The synthetic color frame was lost: {centre:?}"
            );
            colors[key] = true;
            if trimmed && pts > CLOCK / 8 && pts < 7 * CLOCK / 8 {
                assert_eq!(
                    key, 1,
                    "A frame outside the green interval was included: {centre:?}"
                );
            }
            last_pts = Some(pts);
            count += 1;
        },
    );
    let expected = (movie.duration * movie.fps as i64 / CLOCK) as usize;
    assert!(
        count.abs_diff(expected) <= 2,
        "Expected about {expected} video samples, got {count}"
    );
    assert!(
        colors[1] && (trimmed || (colors[0] && colors[2])),
        "The source or clip has incorrect colors"
    );
    let mut samples = 0usize;
    read_stream(&reader, MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, |s, _| {
        samples += silence_samples(s)
    });
    let expected = (movie.duration * HZ as i64 / CLOCK) as usize;
    // Allow for AAC priming and a padded final frame.
    assert!(
        samples.abs_diff(expected) < HZ as usize / 5,
        "Expected about {expected} stereo samples, got {samples}"
    );
    eprintln!("{} decoded frames, {samples} stereo silence samples", count);
}

fn verify_gif(path: &Path, expected_width: u16, expected_height: u16) {
    let mut settings = gif::DecodeOptions::new();
    settings.set_color_output(gif::ColorOutput::RGBA);
    let file = fs::File::open(path).expect("The test GIF is missing");
    let mut reader = settings.read_info(file).expect("Invalid GIF header");
    assert_eq!(
        (reader.width(), reader.height()),
        (expected_width, expected_height)
    );
    let (mut frames, mut delay, mut green) = (0u32, 0u32, 0u32);
    while let Some(frame) = reader.read_next_frame().expect("Could not decode GIF frame") {
        let cx = frame.width as usize / 2;
        let cy = frame.height as usize / 2;
        let offset = (cy * frame.width as usize + cx) * 4;
        let pixel = &frame.buffer[offset..offset + 4];
        if pixel[1] > 150 && pixel[0] < 100 && pixel[2] < 100 {
            green += 1;
        }
        frames += 1;
        delay += u32::from(frame.delay);
        assert!(frames <= 16, "One-second GIF contained too many frames");
    }
    assert!(
        frames >= 8 && green + 1 >= frames,
        "Unexpected GIF content ({green}/{frames} green frames)"
    );
    assert!(
        delay.abs_diff(100) <= 12,
        "Unexpected GIF duration: {delay} hundredths"
    );
    eprintln!("{frames} GIF frames, {delay} hundredths");
}

#[test]
#[ignore = "Requires local Windows Media Foundation H.264/AAC codecs. Only synthetic inputs and project-local temporary files."]
fn synthetic_mp4_decodes_and_exports_trimmed_mp4_and_gif() {
    assert!(
        std::env::var("WINDOCK_ISLAND_NATIVE").as_deref() == Ok("1"),
        "Explicit opt-in required: WINDOCK_ISLAND_NATIVE=1"
    );
    let mut files = Scratch::create().expect("Cannot create target/island-native-check test folder");
    let source = Movie {
        path: files.dir.join("source.mp4"),
        redirected: false,
        interrupted: false,
        w: 320,
        h: 192,
        fps: 30,
        audio: true,
        duration: 2 * CLOCK,
    };
    files.saved(write_synthetic(&source), "source.mp4");
    verify_mp4(&source, false);
    let before = fs::read(&source.path).unwrap();
    let range = Trim {
        start: CLOCK / 2,
        end: 3 * CLOCK / 2,
    };
    let clip = Movie {
        path: files.dir.join("trim.mp4"),
        duration: range.end - range.start,
        ..source.clone()
    };
    let cancel = AtomicBool::new(false);
    let output = export(&source, range, &clip.path, &cancel).expect("Native MP4 trim and re-encode failed");
    files.saved(output, "trim.mp4");
    verify_mp4(&clip, true);
    let gif = files.dir.join("trim.gif");
    let output = export_gif(&source, range, &gif, &cancel).expect("Native GIF export failed");
    files.saved(output, "trim.gif");
    verify_gif(&gif, source.w as u16, source.h as u16);
    assert!(
        before == fs::read(&source.path).unwrap(),
        "Source MP4 changed during export"
    );
    files.cleanup().expect("Synthetic outputs could not be removed");
    assert!(
        !files.dir.exists(),
        "Synthetic codec folder remained after cleanup"
    );
}
