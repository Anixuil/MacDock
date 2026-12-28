//! 音乐页从共享媒体工作线程取得不可变快照，拖动、暂停或切歌都绑定到原始曲目。
use super::api::{Action, Activity, Context, Effect, InputKind, Module, Page, Row, TrackCard};
use super::settings::preferred_player;
use crate::{
    i18n::t,
    music,
    widget_data::island::{self, Control, Request, Snapshot},
};
use serde_json::json;
use std::{path::PathBuf, sync::Arc};
use windows::{
    core::{w, PWSTR},
    Win32::{Foundation::HWND, UI::Controls::Dialogs::*},
};

const ENABLE: u32 = 1;
const PREVIOUS: u32 = 2;
const TOGGLE: u32 = 3;
const NEXT: u32 = 4;
const LYRICS: u32 = 5;
const PICK: u32 = 6;
const RESET: u32 = 7;
const OFFSET: u32 = 8;
const BROWSERS: u32 = 9;
const PAUSED: u32 = 10;
const AUTOMATIC: u32 = 11;
const PLAYERS: u32 = 12;
const RELOAD: u32 = 13;
const PLAYER: u32 = 100;

#[derive(Default)]
pub struct Player {
    state: Snapshot,
    request: Request,
    picker: bool,
    custom: Option<(u64, PathBuf)>,
    reload: u32,
    generation: u32,
    player_list: u32,
}

pub(crate) fn clock(ms: u64) -> String {
    let secs = ms / 1000;
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

fn select_lyrics(hwnd: isize) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut path = vec![0u16; 32768];
    let mut dlg = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: HWND(hwnd as _),
        lpstrFile: PWSTR(path.as_mut_ptr()),
        nMaxFile: path.len() as u32,
        lpstrFilter: w!("LRC / TTML\0*.lrc;*.ttml\0LRC\0*.lrc\0TTML\0*.ttml\0"),
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut dlg).as_bool() } {
        return None;
    }
    let file = PathBuf::from(std::ffi::OsString::from_wide(
        &path[..path.iter().position(|&c| c == 0)?],
    ));
    file.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("lrc") || e.eq_ignore_ascii_case("ttml"))
        .then_some(file)
}

fn offset(ctx: &Context<'_>) -> i64 {
    ctx.settings["lyric_offset"]
        .as_i64()
        .unwrap_or(0)
        .clamp(-30000, 30000)
}

fn current_lines(lines: &[(u64, String)], ms: u64, offset: i64) -> Option<(usize, usize)> {
    let end = lines.partition_point(|(stamp, _)| *stamp <= ms.saturating_add_signed(offset));
    let stamp = lines.get(end.checked_sub(1)?)?.0;
    let start = lines[..end].partition_point(|(time, _)| *time < stamp);
    Some((start, end))
}

impl Player {
    /// 只用实际曲目代次关联封面。同步歌词替换了曲名时不能把它变成曲名。
    pub(super) fn sharing(&self,settings:&serde_json::Value)->(u64,Option<String>){
        let Some(song)=self.state.song.as_ref().filter(|_|!self.state.reconnecting)else{return (0,None)};
        let offset=settings["lyric_offset"].as_i64().unwrap_or(0).clamp(-30000,30000);
        let showing_lyrics=super::settings::flag(settings,"lyrics") &&
            current_lines(&self.state.lines,self.state.position_ms(),offset)
                .and_then(|(index,_)|self.state.lines.get(index))
                .is_some_and(|(_,line)|!line.trim().is_empty());
        (self.state.token,(!showing_lyrics).then(||song.title.clone()))
    }

    pub fn cover(&self) -> Option<Arc<tiny_skia::Pixmap>> {
        self.state.song.as_ref()?.art.clone()
    }

    fn current(&self, ctx: &Context<'_>) -> Option<(usize, usize)> {
        if !ctx.on("lyrics") {
            return None;
        }
        current_lines(&self.state.lines, self.state.position_ms(), offset(ctx))
    }

    fn track_id(&self, id: u32) -> u32 {
        (self.generation << 8) | id
    }
    pub fn shortcut(&self, key: &str) -> Option<Action> {
        let button = match key {
            "key_play" => TOGGLE,
            "key_previous" => PREVIOUS,
            "key_next" => NEXT,
            _ => return None,
        };
        self.state
            .song
            .as_ref()
            .filter(|_| !self.state.reconnecting)
            .map(|_| Action::Click(self.track_id(button)))
    }
}

impl Module for Player {
    fn poll(&mut self, ctx: &Context<'_>) -> Vec<Effect> {
        let req = if ctx.on("music") && ctx.visible {
            Request {
                host: ctx.host,
                browser: ctx.on("media_browser"),
                lyrics: ctx.on("lyrics"),
                preferred: preferred_player(ctx.settings).unwrap_or_default().into(),
                custom: self.custom.clone(),
                reload: self.reload,
            }
        } else {
            Request::default()
        };
        if self.request != req {
            self.request = req.clone();
            island::listen(req);
        }
        if self.request.host == 0 {
            self.state = Snapshot::default();
            if !ctx.on("music") {
                self.custom = None;
            }
            return Vec::new();
        }
        let (state, error) = island::snapshot();
        if self.state.token != state.token || self.state.reconnecting != state.reconnecting {
            self.generation = (self.generation % 0x00ff_ffff) + 1;
            if state.token != 0 && self.custom.as_ref().is_some_and(|(s, _)| *s != state.token) {
                self.custom = None;
            }
        }
        if self.state.players != state.players {
            self.player_list = (self.player_list % 0x00ff_ffff) + 1;
        }
        self.state = state;
        if error {
            return vec![Effect::Toast(t("Player no longer available").into())];
        }
        Vec::new()
    }

    fn activities(&self, ctx: &Context<'_>) -> Vec<Activity> {
        let Some(song) = &self.state.song else {
            return Vec::new();
        };
        if !ctx.on("music") || (!song.playing && !ctx.on("always_show")) {
            return Vec::new();
        }
        let line = self
            .current(ctx)
            .and_then(|(i, _)| self.state.lines.get(i))
            .map(|v| v.1.as_str())
            .filter(|s| !s.trim().is_empty());
        let title = line.map(str::to_owned).unwrap_or_else(|| {
            if song.artist.is_empty() {
                song.title.clone()
            } else {
                format!("{}  ·  {}", song.title, song.artist)
            }
        });
        vec![Activity::new(
            Page::Music,
            if song.playing { 20 } else { 5 },
            title,
            u32::from(song.playing),
        )]
    }

    fn rows(&self, ctx: &Context<'_>, _: Page) -> Vec<Row> {
        let mut rows = Vec::new();
        let snap = &self.state;
        if !ctx.on("music") {
            return vec![Row::toggle(ENABLE, t("Playback controls"), false)];
        }
        if let Some(song) = &snap.song {
            let subtitle = if snap.album.is_empty() {
                song.artist.clone()
            } else if song.artist.is_empty() {
                snap.album.clone()
            } else {
                format!("{}   ·   {}", song.artist, snap.album)
            };
            rows.push(Row::NowPlaying(Box::new(TrackCard {
                key:snap.token,
                title: song.title.clone(),
                subtitle,
                playing: song.playing,
                buttons: std::array::from_fn(|i| {
                    (song.can(i as u8) && !snap.reconnecting)
                        .then(|| self.track_id([PREVIOUS, TOGGLE, NEXT][i]))
                }),
                art: song.art.clone().filter(|_| ctx.on("music_cover")),
            })));
            if snap.duration > 0 {
                rows.push(Row::Timeline {
                    track: self.generation,
                    position_ms: snap.position_ms(),
                    duration_ms: snap.duration,
                    seek: snap.seek,
                });
            }
            if snap.reconnecting {
                rows.push(Row::text(t("Reconnecting to player…")));
            }
            if let Some((start, end)) = self.current(ctx) {
                if start > 0 {
                    rows.push(Row::text(&snap.lines[start - 1].1));
                }
                for (_, line) in snap.lines[start..end].iter().take(2) {
                    rows.push(Row::heading(line));
                }
                if let Some((_, line)) = snap.lines.get(end) {
                    rows.push(Row::text(line));
                }
            }
        } else {
            rows.push(Row::text(t("Start playback in a music app")));
        }
        let player = snap
            .song
            .as_ref()
            .map(|s| music::label(&s.source))
            .unwrap_or_else(|| {
                preferred_player(ctx.settings).map_or_else(
                    || t("Choose Player Automatically").into(),
                    |s| format!("{} · {}", music::label(s), t("Offline")),
                )
            });
        rows.push(Row::item(PLAYERS, t("Player"), player));
        if self.picker {
            rows.push(Row::item(AUTOMATIC, t("Choose Player Automatically"), ""));
            for (i, (name, playing)) in snap.players.iter().take(64).enumerate() {
                rows.push(Row::item(
                    (self.player_list << 8) | (PLAYER + i as u32),
                    music::label(name),
                    if *playing { t("Playing") } else { t("Paused") },
                ));
            }
        }
        rows.push(Row::toggle(LYRICS, t("Show synced lyrics"), ctx.on("lyrics")));
        if ctx.on("lyrics") && snap.song.is_some() {
            if snap.custom_failed {
                rows.push(Row::text(t("This file has no readable timed lyrics.")));
            } else if snap.lines.is_empty() {
                rows.push(Row::text(t(
                    "Choose a local LRC or TTML file, or put a matching LRC in your Music folder.",
                )));
            } else if snap.duration == 0 {
                rows.push(Row::text(t("This player does not report its timeline.")));
            }
            if let Some((_, path)) = self.custom.as_ref().filter(|(token, _)| *token == snap.token) {
                if let Some(name) = path.file_name() {
                    rows.push(Row::text(name.to_string_lossy()));
                }
            }
            rows.push(Row::buttons([
                (self.track_id(PICK), t("Open LRC / TTML…")),
                (RELOAD, t("Reload lyrics")),
                (RESET, t("Automatic")),
            ]));
            rows.push(Row::item(OFFSET, t("Lyric offset (ms)"), offset(ctx).to_string()));
        }
        rows.push(Row::toggle(
            BROWSERS,
            t("Include browser media"),
            ctx.on("media_browser"),
        ));
        rows.push(Row::toggle(
            PAUSED,
            t("Keep paused media visible"),
            ctx.on("always_show"),
        ));
        rows
    }

    fn act(&mut self, ctx: &Context<'_>, _: Page, action: Action) -> Vec<Effect> {
        let change = |k: &str| vec![Effect::Set(k.into(), json!(!ctx.on(k)))];
        let command = match action {
            Action::Click(ENABLE) => return change("music"),
            _ if !ctx.on("music") => return vec![],
            Action::Click(PLAYERS) => {
                self.picker = !self.picker;
                return vec![Effect::Refresh];
            }
            Action::Click(BROWSERS) => return change("media_browser"),
            Action::Click(AUTOMATIC) => {
                self.picker = false;
                return vec![Effect::Set("media_player".into(), json!(""))];
            }
            Action::Click(id) if id >> 8 == self.player_list && (PLAYER..=163).contains(&(id & 255)) => {
                self.picker = false;
                return self
                    .state
                    .players
                    .get(((id & 255) - PLAYER) as usize)
                    .map(|(name, _)| vec![Effect::Set("media_player".into(), json!(name))])
                    .unwrap_or_default();
            }
            Action::Click(PAUSED) => return change("always_show"),
            Action::Click(LYRICS) => return change("lyrics"),
            Action::Click(RESET) => {
                self.custom = None;
                return vec![Effect::Refresh];
            }
            Action::Click(RELOAD) if ctx.on("lyrics") => {
                self.reload = self.reload.wrapping_add(1);
                return vec![Effect::Refresh];
            }
            Action::Click(OFFSET) => {
                return vec![Effect::Edit(
                    OFFSET,
                    t("Lyric offset (ms)").into(),
                    offset(ctx).to_string(),
                    InputKind::Line,
                )]
            }
            Action::Edited(OFFSET, input) => {
                if let Ok(ms) = input.trim().parse::<i64>() {
                    return vec![Effect::Set("lyric_offset".into(), json!(ms.clamp(-30000, 30000)))];
                }
                return vec![Effect::Toast(t("Enter a number").into())];
            }
            Action::Click(id) if id >> 8 == self.generation => match id & 255 {
                PICK => {
                    if self.state.song.is_some() && ctx.on("lyrics") {
                        if let Some(path) = select_lyrics(ctx.window) {
                            self.custom = Some((self.state.token, path));
                            self.reload = self.reload.wrapping_add(1);
                        }
                    }
                    return vec![Effect::Refresh];
                }
                PREVIOUS => Control::Previous,
                NEXT => Control::Next,
                TOGGLE => Control::Toggle,
                _ => return vec![],
            },
            Action::Seek(track, value) if self.state.seek && track == self.generation => Control::Seek(value),
            _ => return vec![],
        };
        if self.state.song.is_some() && !self.state.reconnecting && island::command(self.state.token, command)
        {
            vec![]
        } else {
            vec![Effect::Toast(t("Player no longer available").into())]
        }
    }
    fn shutdown(&mut self) {
        if self.request.host != 0 {
            island::listen(Request::default());
        }
    }
}

#[cfg(test)]
pub(crate) fn sample_rows(art: Arc<tiny_skia::Pixmap>, options: &serde_json::Value) -> Vec<Row> {
    let ctx = Context {
        settings: options,
        enabled: true,
        visible: true,
        host: 0,
        window: 0,
        page: Some(Page::Music),
        quiet: false,
        typing: false,
        foreground: 0,
    };
    let player = Player {
        generation: 7,
        state: Snapshot {
            song: Some(crate::widget_data::Media {
                source: "AppleMusic.exe".into(),
                title: "海边散步".into(),
                artist: "示例艺人".into(),
                playing: true,
                liked: None,
                buttons: 7,
                art: Some(art),
            }),
            token: 7,
            album: "晴朗午后".into(),
            position: 78_000,
            duration: 213_000,
            seek: true,
            ..Default::default()
        },
        ..Default::default()
    };
    player.rows(&ctx, Page::Music)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timestamps_keep_bilingual_lines_and_allow_negative_offset() {
        let lines = vec![(1000, "A".into()), (1000, "B".into()), (3100, "C".into())];
        assert_eq!(current_lines(&lines, 200, -1200), None);
        assert_eq!(current_lines(&lines, 1300, 0), Some((0, 2)));
        assert_eq!(current_lines(&lines, 3000, 100), Some((2, 3)));
        assert_eq!(clock(3_601_230), "1:00:01");
    }

    #[test]
    fn browser_toggle_is_atomic_and_legacy_browser_pins_display_automatic_selection() {
        let options = json!({"music":true,"media_browser":false,"media_player":"Firefox.exe"});
        let mut ctx = Context {
            settings: &options,
            enabled: true,
            visible: true,
            host: 0,
            window: 0,
            page: Some(Page::Music),
            quiet: false,
            typing: false,
            foreground: 0,
        };
        let mut player = Player::default();
        assert_eq!(preferred_player(ctx.settings), None);
        assert!(player.rows(&ctx, Page::Music).iter().any(|row| matches!(
            row,Row::Item{id:PLAYERS,detail,..} if detail==t("Choose Player Automatically")
        )));
        let allowed = json!({"music":true,"media_browser":true,"media_player":"Spotify.exe"});
        ctx.settings = &allowed;
        assert!(
            matches!(player.act(&ctx,Page::Music,Action::Click(BROWSERS)).as_slice(),
            [Effect::Set(key,value)] if key=="media_browser" && value==false)
        );
    }

    #[test]
    fn previous_track_and_stale_player_list_controls_are_inert() {
        let options = json!({"music":true});
        let ctx = Context {
            settings: &options,
            enabled: true,
            visible: true,
            host: 0,
            window: 0,
            page: Some(Page::Music),
            quiet: false,
            typing: false,
            foreground: 0,
        };
        let mut player = Player {
            generation: 22,
            player_list: 5,
            ..Default::default()
        };
        player.state.players.push(("current".into(), true));
        player.state.seek = true;
        assert!(player.act(&ctx, Page::Music, Action::Seek(21, 0.62)).is_empty());
        assert!(player
            .act(&ctx, Page::Music, Action::Click((4 << 8) | PLAYER))
            .is_empty());
        assert!(player
            .act(&ctx, Page::Music, Action::Click((21 << 8) | NEXT))
            .is_empty());
        assert!(
            matches!(player.act(&ctx,Page::Music,Action::Click((5<<8)|PLAYER)).as_slice(),
            [Effect::Set(name,value)] if name=="media_player"&&value=="current")
        );
    }
}
