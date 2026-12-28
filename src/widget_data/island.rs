//! 在现有媒体工作线程内选择灵动岛的会话。浏览器与视频偏好不影响 Dock 的播放器排序。
use super::{Lines, Media, MusicSession, Watch};
use crate::music;
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::Instant,
};
use windows::Media::{
    Control::GlobalSystemMediaTransportControlsSessionPlaybackStatus as Playback, MediaPlaybackType,
};

mod lyrics;
mod timed;

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Details {
    pub has_artist: bool,
    pub album: String,
    pub number: i32,
    pub subtitle: String,
}
type Shared = (MusicSession, Media, Details);

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Request {
    pub host: isize,
    pub browser: bool,
    pub preferred: String,
    pub lyrics: bool,
    pub custom: Option<(u64, PathBuf)>,
    pub reload: u32,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub token: u64,
    pub song: Option<Media>,
    pub players: Vec<(String, bool)>,
    pub album: String,
    pub lines: Lines,
    pub seek: bool,
    pub duration: u64,
    pub position: u64,
    pub sampled: Option<Instant>,
    pub rate: Option<f64>,
    pub reconnecting: bool,
    pub custom_failed: bool,
}

impl Snapshot {
    pub fn position_ms(&self) -> u64 {
        let elapsed = if self.song.as_ref().is_some_and(|s| s.playing) {
            self.sampled.map_or(0, |t| {
                (t.elapsed().as_secs_f64() * 1000. * self.rate.unwrap_or(1.)) as u64
            })
        } else {
            0
        };
        self.position.saturating_add(elapsed).min(self.duration)
    }
}

#[derive(Clone, Copy)]
pub enum Control {
    Previous,
    Toggle,
    Next,
    Seek(f32),
}

#[derive(Default)]
struct Link {
    epoch: u64,
    wanted: Request,
    state: Snapshot,
    command: Option<(u64, Control)>,
    error: bool,
}

static LINK: LazyLock<Mutex<Link>> = LazyLock::new(Default::default);

fn same_track(a: &Media, b: &Media, old: Option<&Details>, new: &Details) -> bool {
    a.source == b.source && a.title == b.title && a.artist == b.artist && old == Some(new)
}

pub fn listen(request: Request) {
    let mut link = LINK.lock().unwrap_or_else(|e| e.into_inner());
    if link.wanted == request {
        return;
    }
    link.epoch = link.epoch.wrapping_add(1);
    if request.host == 0
        || request.preferred != link.wanted.preferred
        || request.browser != link.wanted.browser
    {
        link.state = Snapshot::default();
    }
    if !request.lyrics || request.custom != link.wanted.custom {
        link.state.lines = Arc::default();
        link.state.custom_failed = false;
    }
    link.command = None;
    link.error = false;
    let on = request.host != 0;
    link.wanted = request;
    drop(link);
    if on {
        super::ensure_media();
    }
    super::kick_media();
}

pub(super) fn wanted() -> bool {
    LINK.lock().unwrap_or_else(|e| e.into_inner()).wanted.host != 0
}

pub fn snapshot() -> (Snapshot, bool) {
    let mut link = LINK.lock().unwrap_or_else(|e| e.into_inner());
    (link.state.clone(), std::mem::take(&mut link.error))
}

fn accepts(state: &Snapshot, key: u64) -> bool {
    key != 0 && state.token == key && state.song.is_some() && !state.reconnecting
}

pub fn command(key: u64, cmd: Control) -> bool {
    let mut link = LINK.lock().unwrap_or_else(|e| e.into_inner());
    if link.wanted.host == 0 || link.command.is_some() || !accepts(&link.state, key) {
        return false;
    }
    link.command = Some((key, cmd));
    drop(link);
    super::kick_media();
    true
}

/// 不按进程名发送全局媒体键。重新核对操作所对应的曲目和会话，几个播放器同时工作也不会串台。
fn control(s: &MusicSession, track: &Media, cmd: Control, can_seek: bool) -> bool {
    let action = match cmd {
        Control::Previous if track.can(0) => s.TrySkipPreviousAsync(),
        Control::Next if track.can(2) => s.TrySkipNextAsync(),
        Control::Toggle if track.can(1) => {
            let ok = s
                .GetPlaybackInfo()
                .and_then(|i| i.Controls())
                .and_then(|c| c.IsPlayPauseToggleEnabled())
                .unwrap_or(false);
            if ok {
                s.TryTogglePlayPauseAsync()
            } else if track.playing {
                s.TryPauseAsync()
            } else {
                s.TryPlayAsync()
            }
        }
        Control::Seek(fraction) if can_seek && fraction.is_finite() => {
            let Ok(clock) = s.GetTimelineProperties() else {
                return false;
            };
            let (Ok(start), Ok(end)) = (clock.StartTime(), clock.EndTime()) else {
                return false;
            };
            let span = end.Duration.saturating_sub(start.Duration);
            if span <= 0 {
                return false;
            }
            let position = start
                .Duration
                .saturating_add((span as f64 * fraction.clamp(0., 1.) as f64).round() as i64);
            s.TryChangePlaybackPositionAsync(position)
        }
        _ => return false,
    };
    action.ok().and_then(|a| music::wait(a, 1000)).unwrap_or(false)
}

fn rank(wanted: &Request, id: &str, playing: bool, is_music: bool, is_default: bool) -> u8 {
    let selected = wanted.preferred == id;
    if !wanted.preferred.is_empty() && !selected {
        return 0;
    }
    if !is_music && !selected && !wanted.browser {
        return 0;
    }
    1 + (selected as u8) * 16 + (playing as u8) * 8 + (is_default as u8) * 4 + (is_music as u8) * 2
}

struct Candidate<S> {
    session: S,
    name: String,
    playing: bool,
    is_music: bool,
    shared: bool,
}

fn choose_session<S>(wanted: &Request, hidden_video: bool, candidates: Vec<Candidate<S>>) -> Option<S> {
    // 明确指定的播放器离线时继续等待它。只有偏好与当前筛选冲突才临时改为自动。
    // 同一应用可能同时提供音频和视频会话，可用的音频仍应优先。
    let blocked = !wanted.browser
        && !wanted.preferred.is_empty()
        && (music::browser(&wanted.preferred)
            || hidden_video && !candidates.iter().any(|item| item.name == wanted.preferred));
    let automatic = Request::default();
    let prefs = if blocked { &automatic } else { wanted };
    let mut best = 0;
    let mut selected = None;
    for item in candidates {
        let score = rank(prefs, &item.name, item.playing, item.is_music, item.shared);
        if score > best {
            best = score;
            selected = Some(item.session);
        }
    }
    selected
}

fn sessions(wanted: &Request, shared: Option<&Shared>) -> (Vec<(String, bool)>, Option<(MusicSession, bool)>) {
    let Some(list) = music::manager().and_then(|m| m.GetSessions().ok()) else {
        return (Vec::new(), None);
    };
    let mut rows: Vec<(String, bool)> = Vec::new();
    let mut candidates = Vec::new();
    let mut hidden_video = false;
    for i in 0..list.Size().unwrap_or(0).min(128) {
        let Ok(session) = list.GetAt(i) else { continue };
        let Ok(id) = session.SourceAppUserModelId() else {
            continue;
        };
        let name = id.to_string();
        if name.is_empty() || (!wanted.browser && music::browser(&name)) {
            continue;
        }
        let Ok(info) = session.GetPlaybackInfo() else {
            continue;
        };
        let Ok(status) = info.PlaybackStatus() else {
            continue;
        };
        if status == Playback::Closed {
            continue;
        }
        let playing = status == Playback::Playing;
        let kind = info.PlaybackType().and_then(|v| v.Value()).ok();
        if kind == Some(MediaPlaybackType::Video) && !wanted.browser {
            hidden_video |= name == wanted.preferred;
            continue;
        }
        let is_music = music::known(&name) || kind == Some(MediaPlaybackType::Music);
        if let Some(row) = rows.iter_mut().find(|(label, _)| *label == name) {
            row.1 |= playing;
        } else {
            rows.push((name.clone(), playing));
        }
        let shared = shared.is_some_and(|pair| pair.0 == session);
        candidates.push(Candidate {
            session: (session, lyrics::eligible(&name, kind)),
            name,
            playing,
            is_music,
            shared,
        });
    }
    (rows, choose_session(wanted, hidden_video, candidates))
}

/// 只接收用户选择的本地时间文本。限制在实际读取处生效，文件发生变化也不会无限占用内存。
fn local_text(bytes: &[u8]) -> Option<String> {
    if bytes.len() > 512 * 1024 {
        return None;
    }
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        if bytes.len() % 2 != 0 {
            return None;
        }
        let le = bytes[0] == 0xff;
        let text = bytes[2..].chunks_exact(2).map(|a| {
            if le {
                u16::from_le_bytes([a[0], a[1]])
            } else {
                u16::from_be_bytes([a[0], a[1]])
            }
        });
        return char::decode_utf16(text).collect::<Result<String, _>>().ok();
    }
    std::str::from_utf8(bytes)
        .ok()
        .map(|s| s.trim_start_matches('\u{feff}').to_owned())
}

fn selected_file(path: &Path) -> Option<Lines> {
    let ext = path.extension()?.to_str()?;
    let tt = ext.eq_ignore_ascii_case("ttml");
    if !tt && !ext.eq_ignore_ascii_case("lrc") {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 512 * 1024 {
        return None;
    }
    let mut data = Vec::new();
    file.take(512 * 1024 + 1).read_to_end(&mut data).ok()?;
    let text = local_text(&data)?;
    Some(if tt {
        timed::parse(&text)
    } else {
        super::parse_lrc(&text)
    })
}

fn read_lyrics(request: &Request, track: &Media, token: u64) -> (Lines, bool) {
    if !request.lyrics {
        return (Arc::default(), false);
    }
    if let Some((_, path)) = request.custom.as_ref().filter(|(key, _)| *key == token) {
        let lines = selected_file(path).unwrap_or_default();
        let missing = lines.is_empty();
        return (lines, missing);
    }
    let lines = std::env::var_os("USERPROFILE")
        .and_then(|home| lyrics::local(&PathBuf::from(home).join("Music"), track))
        .unwrap_or_default();
    (lines, false)
}

#[derive(Default)]
pub(super) struct Reader {
    watch: Option<Watch>,
    epoch: u64,
    session: Option<MusicSession>,
    details: Option<Details>,
    next_token: u64,
    gap: Option<Instant>,
    lookup: lyrics::Lookup,
}

impl Reader {
    /// 返回值表示元数据短暂中断，须用媒体线程现有的短重试周期。保留展示，不转发旧控制。
    pub(super) fn sample(&mut self, shared: Option<&Shared>) -> bool {
        let (epoch, request, old, action) = {
            let mut link = LINK.lock().unwrap_or_else(|e| e.into_inner());
            if link.wanted.host == 0 {
                drop(link);
                self.watch = None;
                self.session = None;
                self.details = None;
                self.gap = None;
                return false;
            }
            (
                link.epoch,
                link.wanted.clone(),
                link.state.clone(),
                link.command.take(),
            )
        };
        let (players, selected) = sessions(&request, shared);
        let mut next = Snapshot {
            players,
            ..Default::default()
        };
        let mut success = action.is_none();
        if let Some((session, music)) = selected {
            let reuse = shared.filter(|pair| pair.0 == session);
            let previous = old
                .song
                .as_ref()
                .filter(|_| self.session.as_ref() == Some(&session));
            let item = reuse
                .map(|pair| (pair.1.clone(), pair.2.clone()))
                .or_else(|| super::read_media_item(&session, previous, true, self.details.as_ref()));
            if let Some((track, details)) = item {
                let same = previous.is_some_and(|p| same_track(p, &track, self.details.as_ref(), &details));
                if !same {
                    self.next_token = self.next_token.wrapping_add(1).max(1);
                }
                next.token = self.next_token;
                next.album = details.album.clone();
                if same && self.epoch == epoch {
                    next.lines = old.lines.clone();
                    next.custom_failed = old.custom_failed;
                } else {
                    (next.lines, next.custom_failed) = read_lyrics(&request, &track, next.token);
                }
                if let Ok(clock) = session.GetTimelineProperties() {
                    if let (Ok(start), Ok(end), Ok(pos)) =
                        (clock.StartTime(), clock.EndTime(), clock.Position())
                    {
                        next.duration = (end.Duration.saturating_sub(start.Duration).max(0) / 10_000) as u64;
                        next.position = ((pos.Duration.saturating_sub(start.Duration).max(0) / 10_000)
                            as u64)
                            .min(next.duration);
                        let playback = session.GetPlaybackInfo().ok();
                        next.rate = playback
                            .as_ref()
                            .and_then(|info| info.PlaybackRate().and_then(|r| r.Value()).ok())
                            .filter(|r| r.is_finite() && (0.0..=16.).contains(r));
                        next.sampled = if same
                            && track.playing
                            && old.song.as_ref().is_some_and(|x| x.playing)
                            && old.position == next.position
                            && old.duration == next.duration
                            && old.rate == next.rate
                        {
                            old.sampled.or_else(|| Some(Instant::now()))
                        } else {
                            Some(Instant::now())
                        };
                        next.seek = next.duration > 0
                            && playback
                                .and_then(|i| i.Controls().ok())
                                .and_then(|c| c.IsPlaybackPositionEnabled().ok())
                                .unwrap_or(false);
                    }
                }
                if music && details.has_artist && request.lyrics && !next.custom_failed
                    && next.lines.is_empty() && next.duration > 0 && track.playing
                {
                    self.lookup.update(epoch, &track, &mut next);
                }
                next.song = Some(track);
                if let Some((expected, cmd)) = action.as_ref() {
                    let current = LINK.lock().unwrap_or_else(|e| e.into_inner()).epoch == epoch;
                    if current && accepts(&next, *expected) {
                        if let Some(track) = &next.song {
                            success = control(&session, track, *cmd, next.seek);
                        }
                    }
                }
                if reuse.is_some() {
                    self.watch = None;
                } else if self.watch.as_ref().is_none_or(|w| w.0 != session) {
                    self.watch = Watch::new(&session);
                }
                self.session = Some(session);
                self.details = Some(details);
            }
        }
        let retry = super::keep_last(
            &mut self.gap,
            self.epoch == epoch && old.song.is_some() && next.song.is_none(),
            Instant::now(),
        );
        if retry {
            next = old.clone();
            next.seek = false;
            next.reconnecting = true;
        } else if next.song.is_none() {
            self.watch = None;
            self.session = None;
            self.details = None;
        }
        let changed = self.epoch != epoch
            || old.token != next.token
            || !super::same(&old.song, &next.song)
            || next.lines != old.lines
            || next.players != old.players
            || next.reconnecting != old.reconnecting
            || action.is_some();
        self.epoch = epoch;
        let mut link = LINK.lock().unwrap_or_else(|e| e.into_inner());
        if link.epoch != epoch {
            return false;
        }
        link.state = next;
        link.error |= !success;
        drop(link);
        if changed {
            crate::island::api::wake(request.host);
        }
        if action.is_some() {
            super::kick_media();
        }
        retry
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_title_on_a_different_release_is_never_the_same_control_target() {
        let song = Media {
            artist: "Example".into(),
            title: "Test".into(),
            source: "player".into(),
            buttons: 7,
            playing: true,
            liked: None,
            art: None,
        };
        let first = Details {
            has_artist: true,
            album: "A".into(),
            number: 2,
            subtitle: "".into(),
        };
        let mut second = first.clone();
        assert!(same_track(&song, &song, Some(&first), &second));
        second.album = "B".into();
        assert!(!same_track(&song, &song, Some(&first), &second));
        second = first.clone();
        second.number = 3;
        assert!(!same_track(&song, &song, Some(&first), &second));
        let mut snapshot = Snapshot {
            song: Some(song),
            token: 7,
            ..Default::default()
        };
        assert!(!accepts(&snapshot, 6));
        assert!(accepts(&snapshot, 7));
        snapshot.reconnecting = true;
        assert!(!accepts(&snapshot, 7));
    }
    #[test]
    fn local_timing_files_accept_unicode_boms_and_reject_truncated_or_oversized_input() {
        let plain = "[00:00.3]测试 🙂";
        assert_eq!(local_text(plain.as_bytes()).as_deref(), Some(plain));
        for little in [true, false] {
            let bytes = format!("\u{feff}{plain}")
                .encode_utf16()
                .flat_map(|s| if little { s.to_le_bytes() } else { s.to_be_bytes() })
                .collect::<Vec<_>>();
            assert_eq!(local_text(&bytes).as_deref(), Some(plain));
            assert!(local_text(&bytes[..bytes.len() - 1]).is_none());
        }
        assert!(local_text(&vec![0; 512 * 1024 + 1]).is_none());
    }
    #[test]
    fn filtered_player_falls_back_without_replacing_an_offline_or_still_eligible_pin() {
        let mut prefs = Request {
            preferred: "msedge.exe".into(),
            ..Default::default()
        };
        let active = || Candidate {
            session: 1,
            name: "Spotify.exe".into(),
            playing: true,
            is_music: true,
            shared: true,
        };
        let audio = || Candidate {
            session: 2,
            name: "MyPlayer.exe".into(),
            playing: false,
            is_music: true,
            shared: false,
        };
        assert_eq!(choose_session(&prefs, false, vec![active()]), Some(1));
        prefs.preferred = "MyPlayer.exe".into();
        assert_eq!(choose_session(&prefs, false, vec![active()]), None);
        assert_eq!(choose_session(&prefs, true, vec![active()]), Some(1));
        assert_eq!(choose_session(&prefs, true, vec![active(), audio()]), Some(2));
        assert_eq!(prefs.preferred, "MyPlayer.exe");
    }

    #[test]
    fn player_choice_stays_local_to_the_island() {
        let mut prefs = Request::default();
        assert_eq!(rank(&prefs, "browser", true, false, false), 0);
        prefs.browser = true;
        assert!(rank(&prefs, "browser", true, false, false) > rank(&prefs, "player", false, true, true));
        prefs.preferred = "player".into();
        assert_eq!(rank(&prefs, "browser", true, false, false), 0);
        assert!(rank(&prefs, "player", false, false, false) > 0);
    }
    #[test]
    fn idle_track_does_not_advance_without_playback() {
        let mut sample = Snapshot {
            position: 1200,
            duration: 4000,
            sampled: Some(Instant::now() - std::time::Duration::from_secs(3)),
            ..Default::default()
        };
        assert_eq!(sample.position_ms(), 1200);
        sample.song = Some(Media {
            artist: String::new(),
            title: "Test".into(),
            source: "player".into(),
            buttons: 0,
            playing: true,
            liked: None,
            art: None,
        });
        assert_eq!(sample.position_ms(), 4000);
    }
}
