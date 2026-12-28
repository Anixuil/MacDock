//! Identities come from the originating tool. A title or folder can be shared
//! by several conversations, so neither may identify an approval or a click.

use super::super::api::Context;
use crate::i18n::t;
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU32, Ordering};

pub(super) const SESSION_AGE: i64 = 2 * 60 * 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
#[repr(u8)]
pub(super) enum Source {
    Claude,
    Codex,
    DeepSeek,
    WorkBuddy,
    Cursor,
    Kimi,
    CodeBuddy,
    Antigravity,
    ZCode,
    Hermes,
    Relay,
    MiniMax,
    Doubao,
}

pub(super) const ALL: [Source; 13] = [
    Source::Claude,
    Source::Codex,
    Source::DeepSeek,
    Source::WorkBuddy,
    Source::Cursor,
    Source::Kimi,
    Source::CodeBuddy,
    Source::Antigravity,
    Source::ZCode,
    Source::Hermes,
    Source::Relay,
    Source::MiniMax,
    Source::Doubao,
];

impl Source {
    pub(super) fn slug(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::DeepSeek => "dsh",
            Self::WorkBuddy => "workbuddy",
            Self::Cursor => "cursor",
            Self::Kimi => "kimi",
            Self::CodeBuddy => "codebuddy",
            Self::Antigravity => "antigravity",
            Self::ZCode => "zcode",
            Self::Hermes => "hermes",
            Self::Relay => "relay",
            Self::MiniMax => "minimax",
            Self::Doubao => "doubao",
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::DeepSeek => "DeepSeek Harness",
            Self::WorkBuddy => "WorkBuddy",
            Self::Cursor => "Cursor",
            Self::Kimi => "Kimi Code",
            Self::CodeBuddy => "CodeBuddy",
            Self::Antigravity => "Antigravity",
            Self::ZCode => "Z Code",
            Self::Hermes => "Hermes",
            Self::Relay => t("API relay"),
            Self::MiniMax => "MiniMax Code",
            Self::Doubao => t("Doubao"),
        }
    }

    pub(super) fn from_slug(slug: &str) -> Option<Self> {
        ALL.into_iter().find(|source| source.slug() == slug)
    }

    pub(super) fn sessions(self) -> bool {
        !matches!(self, Self::Relay | Self::ZCode)
    }

    pub(super) fn quotas(self) -> bool {
        !matches!(self, Self::Cursor | Self::CodeBuddy | Self::Hermes | Self::Doubao)
    }

    pub(super) fn approvals(self) -> bool {
        matches!(self, Self::Claude | Self::Codex)
    }

    pub(super) fn setting(self) -> String {
        format!("agent_source_{}", self.slug())
    }

    pub(super) fn enabled(self, ctx: &Context<'_>) -> bool {
        ctx.on("agents")
            && ctx
                .settings
                .get(self.setting())
                .and_then(Value::as_bool)
                .unwrap_or(matches!(
                    self,
                    Self::Claude | Self::Codex | Self::DeepSeek | Self::WorkBuddy
                ))
    }

    pub(super) fn enabled_set(ctx: &Context<'_>) -> BTreeSet<Self> {
        ALL.into_iter().filter(|s| s.enabled(ctx)).collect()
    }

    pub(super) fn capabilities(self) -> &'static str {
        match self {
            Self::Claude | Self::Codex => t("Sessions, usage and optional approvals"),
            Self::DeepSeek | Self::WorkBuddy => t("Sessions and separate account balance"),
            Self::Relay | Self::ZCode => t("Account balance only"),
            Self::Kimi | Self::Antigravity | Self::MiniMax => t("Sessions and usage"),
            Self::Doubao => t("Desktop conversations and completion notices"),
            _ => t("Local sessions"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub(super) enum Phase {
    #[default]
    Idle,
    Running,
    Waiting,
    Ready,
    Done,
    Failed,
    Stale,
}

impl Phase {
    pub(super) fn label(self) -> &'static str {
        t(match self {
            Self::Idle => "No recent activity",
            Self::Running => "Running",
            Self::Waiting => "Waiting for you",
            Self::Ready => "Reply requested",
            Self::Done => "Completed",
            Self::Failed => "Failed",
            Self::Stale => "No recent update",
        })
    }

    pub(super) fn attention(self) -> bool {
        matches!(self, Self::Waiting | Self::Ready | Self::Failed)
    }

    pub(super) fn rank(self) -> u8 {
        match self {
            Self::Waiting => 0,
            Self::Ready | Self::Failed => 1,
            Self::Running => 2,
            Self::Stale => 3,
            Self::Done | Self::Idle => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Host {
    #[default]
    Unknown,
    Desktop,
    Terminal,
    Editor,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub(super) struct Key {
    pub source: Source,
    pub id: String,
}

impl Key {
    pub(super) fn new(source: Source, id: &str) -> Option<Self> {
        let id = id.trim();
        if id.is_empty() || id.len() > 180 || id.chars().any(char::is_control) {
            return None;
        }
        Some(Self {
            source,
            id: id.to_owned(),
        })
    }

    /// Never interpolate free-form file metadata into a shell URI.
    pub(super) fn link_id(&self) -> Option<&str> {
        self.id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            .then_some(self.id.as_str())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Session {
    pub key: Key,
    pub host: Host,
    pub title: String,
    pub project: String,
    pub model: String,
    pub tool: String,
    pub phase: Phase,
    pub updated: i64,
    /// Stable across token updates. Archive/seen state is scoped to a single turn.
    pub turn: String,
    pub user_turn: bool,
    pub pid: Option<u32>,
}

impl Session {
    pub(super) fn new(key: Key) -> Self {
        Self {
            key,
            host: Host::Unknown,
            title: String::new(),
            project: String::new(),
            model: String::new(),
            tool: String::new(),
            phase: Phase::Idle,
            updated: 0,
            turn: String::new(),
            user_turn: false,
            pid: None,
        }
    }

    pub(super) fn title(&self) -> &str {
        if !self.title.is_empty() {
            &self.title
        } else if !self.project.is_empty() {
            &self.project
        } else {
            t("Session")
        }
    }

    pub(super) fn begin(&mut self, turn: Option<&str>, now: i64, from_user: bool) {
        self.phase = Phase::Running;
        self.turn = turn
            .filter(|s| !s.is_empty())
            .map(|s| short(s, 100))
            .unwrap_or_else(|| now.to_string());
        self.user_turn = from_user;
        self.updated = now;
        self.tool.clear();
    }

    pub(super) fn finish(&mut self, phase: Phase, now: i64) {
        self.phase = phase;
        self.updated = now;
        self.tool.clear();
    }

    pub(super) fn expire(&mut self, now: i64) {
        let threshold = if self.key.source == Source::Codex {
            1800
        } else {
            600
        };
        if self.phase == Phase::Running && now.saturating_sub(self.updated) > threshold {
            self.phase = Phase::Stale;
        }
    }
}

/// Hook JSON and session data are external input. Keep UI geometry stable,
/// including for directional controls that could obscure the command shown.
pub(super) fn short(text: &str, limit: usize) -> String {
    let mut chars = text.chars().map(|c| {
        if c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            ' '
        } else {
            c
        }
    });
    let mut result: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result.trim().to_owned()
}

pub(super) fn folder(path: &str) -> String {
    short(
        path.trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(""),
        72,
    )
}

pub(super) fn stamp(v: &Value) -> Option<i64> {
    let value = v
        .as_i64()
        .or_else(|| v.as_str()?.parse().ok())
        .map(|n| {
            if n > 10_000_000_000_000 {
                n / 1_000_000
            } else if n > 10_000_000_000 {
                n / 1_000
            } else {
                n
            }
        })
        .or_else(|| crate::ai_usage::parse_iso(v.as_str()?))?;
    (1..=253_402_300_799).contains(&value).then_some(value)
}

/// Never reuse a control ID when a row changes position or an approval
/// expires. The high byte identifies the verb and the low 24 bits the item.
pub(super) fn fresh_id() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed) % 0x00ff_ffff + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_are_distinct_and_do_not_infer_approval_from_status() {
        assert_eq!(ALL.iter().filter(|s| s.sessions()).count(), 11);
        assert_eq!(ALL.iter().filter(|s| s.quotas()).count(), 9);
        assert_eq!(ALL.iter().filter(|s| s.approvals()).count(), 2);
        assert!(!Source::MiniMax.approvals());
        assert!(!Source::Relay.sessions());
        assert!(!Source::Doubao.quotas());
        for source in ALL {
            assert_eq!(Source::from_slug(source.slug()), Some(source));
        }
    }

    #[test]
    fn an_idle_turn_can_go_stale_but_a_pending_approval_never_does() {
        let mut row = Session::new(Key::new(Source::Codex, "thread").unwrap());
        row.begin(Some("turn"), 100, true);
        row.expire(1000);
        assert_eq!(row.phase, Phase::Running);
        row.expire(1901);
        assert_eq!(row.phase, Phase::Stale);
        row.phase = Phase::Waiting;
        row.expire(10_000);
        assert_eq!(row.phase, Phase::Waiting);
    }

    #[test]
    fn unsafe_session_ids_cannot_become_links() {
        for id in ["a/b", "../../file", "id?command=go", "%2e", "ok&next"] {
            assert!(Key::new(Source::Codex, id).unwrap().link_id().is_none());
        }
        assert_eq!(short("a\u{202e}bc\n", 20), "a bc");
    }
}
