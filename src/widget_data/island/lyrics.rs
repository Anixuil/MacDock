use super::super::parse_lrc;
use super::{selected_file, Lines, Media, MediaPlaybackType, Path, Snapshot};
use std::sync::mpsc::{self, Receiver, TryRecvError};

pub(super) fn eligible(source: &str, kind: Option<MediaPlaybackType>) -> bool {
    !crate::music::browser(source)
        && (kind == Some(MediaPlaybackType::Music) || kind.is_none() && crate::music::known(source))
}

pub(super) fn local(dir: &Path, track: &Media) -> Option<Lines> {
    for name in [
        format!("{} - {}", track.artist, track.title),
        track.title.clone(),
    ] {
        if name.len() > 240 || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) {
            continue;
        }
        for ext in ["lrc", "ttml"] {
            if let Some(lines) = selected_file(&dir.join(format!("{name}.{ext}"))) {
                if lines.iter().any(|(_, text)| !text.is_empty()) {
                    return Some(lines);
                }
            }
        }
    }
    None
}

fn select(body: &str, title: &str, artist: &str, duration: u64) -> Option<Lines> {
    let rows: serde_json::Value = serde_json::from_str(body).ok()?;
    let matches = |value: &serde_json::Value, expected: &str| {
        value
            .as_str()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case(expected.trim()))
    };
    rows.as_array()?
        .iter()
        .filter_map(|row| {
            if !matches(&row["trackName"], title) || !matches(&row["artistName"], artist) {
                return None;
            }
            let delta = duration.abs_diff((row["duration"].as_f64()? * 1000.).round() as u64);
            if delta > 2500 {
                return None;
            }
            let lines = parse_lrc(row["syncedLyrics"].as_str()?);
            lines
                .iter()
                .any(|(ms, text)| *ms < duration && !text.is_empty())
                .then_some((delta, lines))
        })
        .min_by_key(|(delta, _)| *delta)
        .map(|(_, lines)| lines)
}

fn search(title: &str, artist: &str, duration: u64) -> Option<Lines> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("track_name", title.trim())
        .append_pair("artist_name", artist.trim())
        .finish();
    let path = format!("/api/search?{query}");
    let (status, body) =
        crate::claude_oauth::get("lrclib.net", &path, "Accept: application/json\r\n").ok()?;
    if status != 200 {
        return None;
    }
    select(&body, title, artist, duration)
}

// One outstanding request at most. An epoch change includes file overrides and reloads.
#[derive(Default)]
pub(super) struct Lookup {
    attempted: Option<(u64, u64)>,
    pending: Option<Receiver<Option<Lines>>>,
}

impl Lookup {
    fn needs_search(&mut self, epoch: u64, next: &mut Snapshot) -> bool {
        let key = (epoch, next.token);
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => return false,
                Ok(Some(lines)) if self.attempted == Some(key) => next.lines = lines,
                _ => {}
            }
            self.pending = None;
        }
        self.attempted != Some(key)
    }

    pub(super) fn update(&mut self, epoch: u64, track: &Media, next: &mut Snapshot) {
        if !self.needs_search(epoch, next) || track.title.len() + track.artist.len() > 1024 {
            return;
        }
        self.attempted = Some((epoch, next.token));
        let (tx, rx) = mpsc::channel();
        let (title, artist, duration) = (track.title.clone(), track.artist.clone(), next.duration);
        if std::thread::Builder::new()
            .name("island-lyrics".into())
            .spawn(move || {
                let _ = tx.send(search(&title, &artist, duration));
                super::super::kick_media();
            })
            .is_ok()
        {
            self.pending = Some(rx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_results_are_discarded_after_track_or_settings_changes() {
        for (epoch, token) in [(1, 2), (2, 1), (1, 1)] {
            let (tx, rx) = mpsc::channel();
            let mut job = Lookup {
                attempted: Some((1, 1)),
                pending: Some(rx),
            };
            let mut state = Snapshot {
                token,
                ..Default::default()
            };
            assert!(!job.needs_search(epoch, &mut state));
            tx.send(Some(parse_lrc("[00:00]Example"))).unwrap();
            let stale = (epoch, token) != (1, 1);
            assert_eq!(job.needs_search(epoch, &mut state), stale);
            assert_eq!(state.lines.is_empty(), stale);
        }
    }

    #[test]
    fn browser_and_video_never_trigger_search() {
        assert!(!eligible("chrome.exe", Some(MediaPlaybackType::Music)));
        assert!(!eligible("MusicBee.exe", Some(MediaPlaybackType::Video)));
        assert!(eligible("MusicBee.exe", None));
    }

    #[test]
    fn search_requires_matching_track_artist_duration_and_timestamps() {
        let data = r#"[{"trackName":"Test","artistName":"Demo","duration":120,"syncedLyrics":"[00:01]Example"}]"#;
        assert!(select(data, "Test", "Other", 120000).is_none());
        assert!(select(data, "Other", "Demo", 120000).is_none());
        assert!(select(data, "Test", "Demo", 130000).is_none());
        assert!(select(&data.replace("[00:01]", ""), "Test", "Demo", 120000).is_none());
        assert_eq!(select(data, "Test", "Demo", 120000).unwrap()[0].0, 1000);
    }
}
