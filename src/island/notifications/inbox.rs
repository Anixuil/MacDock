//! Rules are keyed by the Windows AppUserModelID, never by display name.
//! Shell flashes carry no sender or body. They can be combined with a toast
//! from the same client but must never stand in for a conversation.
use super::super::api::Context;
use super::telegram::Username;
use crate::i18n::t;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(super) const HISTORY_LIMIT: usize = 200;
pub(super) const SESSION_LIMIT: usize = 20;
const MAX_APPS: usize = 256;
const TICKS_PER_SECOND: i64 = 10_000_000;
const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
const FLASH_DEDUP_TICKS: u64 = (4 * TICKS_PER_SECOND) as u64;

/// 与 Windows 通知的 CreationTime 同一时间轴，保留同一秒内多条消息的先后顺序。
pub(super) fn windows_time_now() -> i64 {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    UNIX_EPOCH_TICKS + (since_epoch.as_nanos() / 100) as i64
}

pub(super) fn token() -> u32 {
    static SEQ: AtomicU32 = AtomicU32::new(1);
    SEQ.fetch_add(1, Ordering::Relaxed) % 0x00ff_ffff + 1
}

pub(super) fn clean(text: &str, max: usize) -> String {
    let mut result = String::new();
    let mut space = false;
    for c in text.chars().take(max) {
        if c.is_control()
            || c.is_whitespace()
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            space = true;
            continue;
        }
        if space && !result.is_empty() {
            result.push(' ');
        }
        result.push(c);
        space = false;
    }
    result
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub(super) enum Client {
    #[default]
    Other,
    QQ,
    Telegram,
    WeChat,
    DingTalk,
    Feishu,
    WeCom,
}

impl Client {
    pub(super) const IM: [Self; 4] = [Self::WeChat, Self::DingTalk, Self::Feishu, Self::WeCom];

    pub(super) fn setting(self) -> &'static str {
        match self {
            Self::QQ => "notice_qq",
            Self::Telegram => "notice_telegram",
            Self::WeChat => "wechat",
            Self::DingTalk => "dingtalk",
            Self::Feishu => "feishu",
            Self::WeCom => "wecom",
            Self::Other => "notice_other",
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::WeChat => t("WeChat"),
            Self::DingTalk => t("DingTalk"),
            Self::Feishu => t("Feishu"),
            Self::WeCom => t("WeCom"),
            Self::QQ => "QQ",
            Self::Telegram => "Telegram",
            Self::Other => t("Other applications"),
        }
    }

    pub(super) fn process(exe: &str) -> Self {
        match exe
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "wechat.exe" | "weixin.exe" => Self::WeChat,
            "dingtalk.exe" => Self::DingTalk,
            "feishu.exe" | "lark.exe" => Self::Feishu,
            "wxwork.exe" => Self::WeCom,
            "telegram.exe" | "telegramdesktop.exe" => Self::Telegram,
            "qq.exe" | "qqnt.exe" => Self::QQ,
            _ => Self::Other,
        }
    }

    pub(super) fn app_id(id: &str) -> Self {
        let lower = id.to_ascii_lowercase();
        let package = lower.split(['!', '_']).next().unwrap_or_default();
        match package {
            "qq" | "qq.exe" | "qqnt" | "tencent.qq" | "com.tencent.qq" | "tencent.qqnt"
            | "com.tencent.qqnt" => Self::QQ,
            "telegram"
            | "telegramdesktop"
            | "telegram.desktop"
            | "org.telegram.desktop"
            | "telegrammessengerllp.telegramdesktop"
            | "telegram.telegramdesktop"
            | "telegram.telegramdesktop.store" => Self::Telegram,
            id if id
                .strip_prefix("telegram.telegramdesktop.")
                .is_some_and(|suffix| {
                    suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
                }) =>
            {
                Self::Telegram
            }
            "wechat" | "weixin" | "tencent.wechat" | "tencent.weixin" | "com.tencent.weixin" => Self::WeChat,
            "wxwork" | "wecom" | "tencent.wechatwork" | "com.tencent.wxwork" => Self::WeCom,
            "dingtalk" | "com.alibaba.dingtalk" | "alibaba.dingtalk" => Self::DingTalk,
            "feishu" | "lark" | "com.bytedance.feishu" | "com.bytedance.lark" => Self::Feishu,
            _ => Self::Other,
        }
    }

    pub(super) fn enabled(self, ctx: &Context<'_>) -> bool {
        match self {
            Self::QQ | Self::Other => {
                ctx.on("notifications") && ctx.settings[self.setting()].as_bool().unwrap_or(true)
            }
            Self::Telegram => ctx.on("notifications") && ctx.on(self.setting()),
            _ => ctx.on(self.setting()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct App {
    pub id: String,
    pub name: String,
    pub client: Client,
}

impl App {
    pub(super) fn from_id(id: &str, name: &str) -> Option<Self> {
        if id.is_empty() || id.len() > 512 || id.chars().any(char::is_control) {
            return None;
        }
        let client = Client::app_id(id);
        let label = clean(name, 96);
        let name = if client != Client::Other {
            client.label().to_owned()
        } else if label.is_empty() {
            clean(id, 72)
        } else {
            label
        };
        Some(Self {
            id: id.to_owned(),
            name,
            client,
        })
    }

    pub(super) fn flash(client: Client) -> Self {
        Self {
            id: format!("shell.{}", client.setting()),
            name: client.label().to_owned(),
            client,
        }
    }

    pub(super) fn group(&self) -> &str {
        if self.client == Client::Other {
            &self.id
        } else {
            self.client.setting()
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Rule {
    pub receive: Option<bool>,
    pub include: Vec<String>,
    pub mute: Vec<String>,
    pub sound: Option<bool>,
}

fn words(value: &str) -> Vec<String> {
    let mut terms = Vec::new();
    for keyword in value.split([',', '，', '\n', ';', '；']) {
        let term = clean(keyword.trim(), 64);
        if !term.is_empty() && !terms.iter().any(|s: &String| s.eq_ignore_ascii_case(&term)) {
            terms.push(term);
        }
        if terms.len() >= 24 {
            break;
        }
    }
    terms
}

impl Rule {
    pub(super) fn edit(&mut self, include: bool, value: &str) {
        if include {
            self.include = words(value);
        } else {
            self.mute = words(value);
        }
    }

    fn filtered(&self, title: &str, body: &str, messages: bool) -> bool {
        if !messages || (self.include.is_empty() && self.mute.is_empty()) {
            return false;
        }
        let text = format!("{title}\n{body}").to_lowercase();
        let matches = |s: &String| text.contains(&s.to_lowercase());
        self.mute.iter().any(matches) || !self.include.is_empty() && !self.include.iter().any(matches)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Policy {
    pub messages: bool,
    pub history: bool,
    pub other: bool,
    pub qq: bool,
    pub telegram: bool,
    pub sound: bool,
    pub rules: BTreeMap<String, Rule>,
    pub seconds: u64,
}

impl Policy {
    pub(super) fn read(ctx: &Context<'_>) -> Self {
        let mut rules = BTreeMap::new();
        for (id, value) in ctx.settings["notice_rules"]
            .as_object()
            .into_iter()
            .flatten()
            .take(MAX_APPS)
        {
            if id.is_empty() || id.len() > 512 || !value.is_object() {
                continue;
            }
            rules.insert(
                id.clone(),
                Rule {
                    receive: value["receive"].as_bool(),
                    include: words(value["include"].as_str().unwrap_or_default()),
                    mute: words(value["mute"].as_str().unwrap_or_default()),
                    sound: value["sound"].as_bool(),
                },
            );
        }
        Self {
            messages: ctx.on("notifications") && ctx.on("messages"),
            history: ctx.on("notifications") && ctx.on("history"),
            other: Client::Other.enabled(ctx),
            qq: Client::QQ.enabled(ctx),
            telegram: Client::Telegram.enabled(ctx),
            sound: ctx.on("notice_sound"),
            seconds: ctx.settings["notice_seconds"].as_u64().unwrap_or(5).clamp(3, 30),
            rules,
        }
    }

    pub(super) fn save_rule(&self, app: &App, rule: Rule) -> Value {
        let mut rules = self.rules.clone();
        if rule == Rule::default() {
            rules.remove(&app.id);
        } else {
            rules.insert(app.id.clone(), rule);
        }
        let mut result = json!({});
        for (key, rule) in rules {
            result[&key] = json!({"receive":rule.receive,"include":rule.include.join("\n"),
                "mute":rule.mute.join("\n"),"sound":rule.sound});
        }
        result
    }

    pub(super) fn accepts(&self, app: &App) -> bool {
        let explicit = self.rules.get(&app.id).and_then(|r| r.receive);
        match app.client {
            Client::QQ => self.qq && explicit != Some(false),
            Client::Telegram => self.telegram && explicit != Some(false),
            // These clients have separate, metadata-only flash switches.
            // Only explicit generic capture may opt one into Windows text.
            Client::WeChat | Client::DingTalk | Client::Feishu | Client::WeCom => explicit == Some(true),
            Client::Other => explicit.unwrap_or(self.other),
        }
    }

    pub(super) fn silent(&self, entry: &Notice) -> bool {
        !self
            .rules
            .get(&entry.app.id)
            .and_then(|r| r.sound)
            .unwrap_or(self.sound)
    }

    pub(super) fn filters(&self, entry: &Notice) -> bool {
        self.rules
            .get(&entry.app.id)
            .is_some_and(|r| r.filtered(&entry.title, &entry.body, self.messages))
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct Stamp {
    pub id: u32,
    pub created: i64,
}

#[derive(Clone, Debug)]
pub(super) struct Notice {
    pub id: u32,
    pub app: App,
    pub stamp: Option<Stamp>,
    pub created: i64,
    /// 用本地单调时钟区别切换前后的消息，防止延迟的前台识别吞掉新到通知。
    pub received: Instant,
    pub title: String,
    pub body: String,
    pub public_chat: Option<Username>,
    pub unread: bool,
    pub filtered: bool,
    pub window: Option<(isize, u32)>,
    // Keep dismissed records in memory for deduplication and the existing
    // opt-in history. A dismissal never calls the Windows notification API.
    pub dismissed: bool,
    last_flash: Option<i64>,
    /// 已处理前生成的同一条 Windows 通知可能晚到。处理后的新消息不能并入旧记录。
    handled_at: Option<i64>,
    // Captured once at arrival. Re-enabling history never opts an earlier
    // in-memory notification into a later snapshot.
    retained: bool,
}

impl Notice {
    /// 过滤或忽略的记录不参与常驻提醒，也不占用未读的保留名额。
    pub(super) fn visible_unread(&self) -> bool {
        self.unread && !self.filtered && !self.dismissed
    }

    /// 只记录首次处理的时间，重复点击旧消息不应吞掉此后新到的通知。
    pub(super) fn acknowledge(&mut self, at: i64) {
        if self.unread {
            self.unread = false;
            self.handled_at = Some(at);
        }
    }

    pub(super) fn at(&self) -> i64 {
        self.created.saturating_sub(UNIX_EPOCH_TICKS) / TICKS_PER_SECOND
    }

    pub(super) fn from_toast(app: App, stamp: Stamp, lines: &[String]) -> Self {
        // Validate the complete, unmodified first text node. A display title
        // that became a username through whitespace cleanup is not a target.
        let public_chat = lines
            .first()
            .filter(|_| app.client == Client::Telegram)
            .and_then(|title| Username::parse(title));
        Self {
            id: token(),
            app,
            stamp: Some(stamp),
            created: stamp.created,
            received: Instant::now(),
            title: lines.first().map(|s| clean(s, 240)).unwrap_or_default(),
            body: clean(
                &lines
                    .iter()
                    .skip(1)
                    .take(8)
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
                2048,
            ),
            unread: true,
            public_chat,
            filtered: false,
            window: None,
            dismissed: false,
            last_flash: None,
            handled_at: None,
            retained: false,
        }
    }

    #[cfg(test)]
    pub(super) fn from_flash(client: Client, hwnd: isize, pid: u32, at: i64) -> Self {
        Self::from_shell_event(client, hwnd, pid, UNIX_EPOCH_TICKS + at * TICKS_PER_SECOND, Instant::now())
    }

    /// 闪烁时间在主线程收到事件时记录，不使用等待后台识别进程后的时间。
    pub(super) fn from_shell_event(client: Client, hwnd: isize, pid: u32, created: i64, received: Instant) -> Self {
        Self {
            id: token(),
            app: App::flash(client),
            stamp: None,
            created,
            received,
            title: String::new(),
            body: String::new(),
            public_chat: None,
            unread: true,
            filtered: false,
            window: Some((hwnd, pid)),
            dismissed: false,
            last_flash: Some(created),
            handled_at: None,
            retained: false,
        }
    }

    fn redact(&mut self) {
        self.title.clear();
        self.body.clear();
        self.public_chat = None;
    }

    pub(super) fn description(&self, messages: bool, max: usize) -> String {
        if !messages || self.title.is_empty() && self.body.is_empty() {
            return t("New notification").to_owned();
        }
        let text = [&self.title, &self.body]
            .into_iter()
            .filter(|s| !s.is_empty())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" · ");
        let mut chars = text.chars();
        let mut preview: String = chars.by_ref().take(max).collect();
        if chars.next().is_some() {
            preview.push('…');
        }
        preview
    }

    pub(super) fn persistent(&self) -> bool {
        self.retained && self.stamp.is_some() && self.app.client == Client::Other
    }

    pub(super) fn restored(mut self) -> Option<Self> {
        self.retained = true;
        self.unread = false;
        self.persistent().then_some(self)
    }
}

struct Preview {
    item: u32,
    arrived: Instant,
    deadline: Instant,
    burst_limit: Instant,
    // 只累计带 Windows 标识的通知。任务栏闪烁只能证明来源应用请求关注。
    count: usize,
    hovered: Option<Instant>,
    pending: Option<(u32, Instant)>,
}

impl Preview {
    fn active(&self, now: Instant) -> bool {
        self.hovered.is_some() || now < self.deadline
    }

    fn release(&mut self, now: Instant) {
        if let Some(start) = self.hovered.take() {
            let paused = now.saturating_duration_since(start);
            self.deadline += paused;
            self.burst_limit += paused;
            if let Some((next, arrived)) = self.pending.take() {
                self.item = next;
                self.arrived = arrived;
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Inbox {
    pub items: VecDeque<Notice>,
    pub catalog: BTreeMap<String, (u32, App)>,
    preview: Option<Preview>,
    latest: i64,
    pub changed: bool,
}

impl Inbox {
    pub(super) fn remember(&mut self, app: &App) {
        if !self.catalog.contains_key(&app.id) && self.catalog.len() < MAX_APPS {
            self.catalog.insert(app.id.clone(), (token(), app.clone()));
        }
    }

    pub(super) fn by_id(&self, id: u32) -> Option<&Notice> {
        self.items.iter().find(|entry| entry.id == id && !entry.dismissed)
    }

    pub(super) fn app(&self, id: u32) -> Option<&App> {
        self.catalog
            .values()
            .find(|(token, _)| *token == id)
            .map(|(_, app)| app)
    }

    #[cfg(test)]
    pub(super) fn unread(&self) -> usize {
        self.items.iter().filter(|e| e.visible_unread()).count()
    }

    pub(super) fn preview(&self) -> Option<&Notice> {
        self.by_id(self.preview.as_ref()?.item)
            .filter(|n| n.unread && !n.filtered)
    }

    pub(super) fn burst_count(&self) -> usize {
        self.preview.as_ref().map_or(0, |p| p.count)
    }

    pub(super) fn preview_at(&self) -> Option<Instant> {
        self.preview()?;
        Some(self.preview.as_ref()?.arrived)
    }

    pub(super) fn hover(&mut self, hovered: bool, now: Instant) {
        if let Some(p) = &mut self.preview {
            if !hovered {
                p.release(now);
            } else if p.hovered.is_none() && now < p.deadline {
                p.hovered = Some(now);
            }
        }
    }

    /// Another source replaced this card. Keep the list and its unread
    /// state intact, including a newer arrival held behind the pointer.
    pub(super) fn retire_preview(&mut self, id: u32) {
        if self.preview.as_ref().is_some_and(|p| p.item == id) {
            self.advance_preview(Instant::now());
        }
    }

    fn advance_preview(&mut self, now: Instant) {
        if self.preview.as_ref().is_some_and(|p| p.pending.is_some()) {
            self.hover(false, now);
            if self.preview().is_some() {
                return;
            }
        }
        self.preview = None;
    }

    pub(super) fn expire(&mut self, now: Instant, quiet: bool) -> bool {
        let Some(preview) = &self.preview else { return false };
        if quiet || !preview.active(now) {
            self.preview = None;
            return true;
        }
        if self.preview().is_none() {
            // The pinned entry was dismissed, opened or filtered. Only a
            // newer arrival may replace it, never an older unread entry.
            self.advance_preview(now);
            return true;
        }
        false
    }

    fn present(&mut self, item: &Notice, hold: Duration, now: Instant) {
        let id = item.id;
        let count = usize::from(item.stamp.is_some());
        if let Some(p) = self.preview.as_mut().filter(|p| p.active(now)) {
            let start = if let Some(paused) = p.hovered {
                p.pending = Some((id, now));
                paused
            } else {
                p.item = id;
                p.arrived = now;
                now
            };
            p.deadline = (start + hold).min(p.burst_limit);
            p.count += count;
        } else {
            self.preview = Some(Preview {
                item: id,
                arrived: now,
                deadline: now + hold,
                burst_limit: now + hold * 2,
                count,
                hovered: None,
                pending: None,
            });
        }
    }

    /// 关闭聊天后句柄不再有效，但同一进程的主窗口或托盘仍可用。保留进程约束，
    /// 防止另一账号恰好是唯一可见窗口时接收这次点击。
    pub(super) fn window_destroyed(&mut self, hwnd: isize) {
        for item in &mut self.items {
            if let Some((handle, pid)) = item.window {
                if handle == hwnd {
                    item.window = Some((0, pid));
                    item.last_flash = None;
                }
            }
        }
    }

    /// 不要打断用户切换到应用之后才开始的新一轮闪烁。
    pub(super) fn end_flashes(&mut self, client: Client, pid: u32, observed: Instant) {
        for item in &mut self.items {
            if item.received <= observed && item.app.client == client
                && item.window.is_some_and(|(_, owner)| owner == pid)
            {
                item.last_flash = None;
            }
        }
    }

    /// A repeated pulse belongs to the same run only for the exact source
    /// window and process. An independent toast has its own Windows stamp.
    fn coalesce(&mut self, incoming: &Notice, policy: &Policy) -> bool {
        let client = incoming.app.client;
        if !Client::IM.contains(&client) {
            return false;
        }
        if let Some(at) = incoming.last_flash {
            if let Some(previous) = self.items.iter_mut().find(|old| {
                old.app.client == client
                    && old.window == incoming.window
                    && old.last_flash.is_some_and(|last| last.abs_diff(at) < FLASH_DEDUP_TICKS)
            }) {
                previous.last_flash = previous.last_flash.max(Some(at));
                return true;
            }
        }
        // Never choose a conversation or account by display name. Enrich a
        // flash only if there is a single, recent, unambiguous counterpart.
        let mut recent = self.items.iter_mut().filter(|old| {
            old.app.client == client
                && old.created.abs_diff(incoming.created) < FLASH_DEDUP_TICKS
                && old.handled_at.is_none_or(|at| incoming.created <= at)
                && (old.stamp.is_some()
                    || old.window.is_some() && (old.last_flash.is_some() || old.handled_at.is_some()))
        });
        let Some(old) = recent.next() else { return false };
        if recent.next().is_some()
            || old.stamp.is_some() == incoming.stamp.is_some()
            || old.window.zip(incoming.window).is_some_and(|(a, b)| a != b)
        {
            return false;
        }
        if old.stamp.is_none() {
            old.stamp = incoming.stamp;
            old.created = incoming.created;
            old.app = incoming.app.clone();
            if old.dismissed {
                return true;
            }
            old.title.clone_from(&incoming.title);
            old.body.clone_from(&incoming.body);
            old.filtered = policy.filters(old);
            // 闪烁先到、真实通知后到时，仅补计一次，不改变悬停目标和过期时间。
            if let Some(p) = self.preview.as_mut().filter(|_| old.unread && !old.filtered) {
                if p.item == old.id || p.pending.is_some_and(|(id, _)| id == old.id) {
                    p.count += 1;
                }
            }
        } else if old.window.is_none() && old.last_flash.is_none() {
            old.window = incoming.window;
            old.last_flash = incoming.last_flash;
        } else {
            return false;
        }
        true
    }

    /// Returns true only when a new visible preview may produce a sound.
    pub(super) fn push(&mut self, mut item: Notice, policy: &Policy, now: Instant, quiet: bool) -> bool {
        if item.stamp.is_some() && !policy.accepts(&item.app) {
            return false;
        }
        if !policy.messages {
            item.redact();
        }
        self.remember(&item.app);
        if item.stamp.is_some() && self.items.iter().any(|e| e.stamp == item.stamp) {
            return false;
        }
        if self.coalesce(&item, policy) {
            return false;
        }
        item.filtered = policy.filters(&item);
        let show = !quiet && !item.filtered && item.at() >= self.latest;
        self.latest = self.latest.max(item.at());
        let sound = show && !policy.silent(&item);
        if show {
            self.present(&item, Duration::from_secs(policy.seconds.clamp(3, 30)), now);
        }
        let client = item.app.client;
        item.retained = policy.history && item.stamp.is_some() && client == Client::Other;
        self.changed |= item.persistent();
        self.items.push_front(item);
        self.enforce_limit(client);
        sound
    }

    /// 历史限额只淘汰已处理的记录。未读即使超过限额也要能逐条打开，磁盘快照仍单独限长。
    fn enforce_limit(&mut self, client: Client) {
        let max = if client == Client::Other {
            HISTORY_LIMIT
        } else {
            SESSION_LIMIT
        };
        if self.items.len() <= max {
            return;
        }
        let mut pending = [0usize; 2];
        for item in &self.items {
            if item.app.client == client && item.visible_unread() {
                pending[usize::from(item.persistent())] += 1;
            }
        }
        let mut processed_slots = pending.map(|n| max.saturating_sub(n));
        self.items.retain(|item| {
            if item.app.client != client || item.visible_unread() {
                return true;
            }
            let available = &mut processed_slots[usize::from(item.persistent())];
            if *available == 0 {
                return false;
            }
            *available -= 1;
            true
        });
    }

    pub(super) fn snapshot(&self) -> Vec<Notice> {
        self.items
            .iter()
            .filter(|item| item.persistent())
            .take(HISTORY_LIMIT)
            .cloned()
            .collect()
    }

    pub(super) fn restore(&mut self, items: Vec<Notice>, policy: &Policy) {
        if !policy.history {
            return;
        }
        for mut item in items.into_iter().take(HISTORY_LIMIT) {
            if !item.persistent()
                || !policy.accepts(&item.app)
                || self.items.iter().any(|old| old.stamp == item.stamp)
            {
                continue;
            }
            if !policy.messages {
                item.redact();
            }
            item.filtered = policy.filters(&item);
            item.unread = false;
            self.remember(&item.app);
            self.items.push_back(item);
        }
        self.enforce_limit(Client::Other);
    }

    pub(super) fn apply(&mut self, policy: &Policy, connected: bool, ctx: &Context<'_>) {
        self.items.retain_mut(|item| {
            if item.stamp.is_none() {
                return item.app.client.enabled(ctx);
            }
            if !connected || !policy.accepts(&item.app) {
                return false;
            }
            if !policy.messages {
                item.redact();
            }
            item.filtered = policy.filters(item);
            true
        });
        if !connected {
            self.catalog.retain(|_, (_, app)| app.id.starts_with("shell."));
        }
    }

    pub(super) fn mark(&mut self, id: u32) {
        if let Some(entry) = self.items.iter_mut().find(|e| e.id == id) {
            entry.acknowledge(windows_time_now());
        }
    }

    pub(super) fn dismiss(&mut self, id: u32) {
        self.dismiss_matching(|item| item == id);
    }

    pub(super) fn dismiss_matching(&mut self, matches: impl Fn(u32) -> bool) {
        let handled_at = windows_time_now();
        for entry in &mut self.items {
            if matches(entry.id) {
                entry.acknowledge(handled_at);
                entry.dismissed = true;
                if !entry.persistent() {
                    entry.redact();
                }
            }
        }
        if let Some(p) = &mut self.preview {
            if p.pending.is_some_and(|(id, _)| matches(id)) {
                p.pending = None;
            }
            if matches(p.item) {
                self.expire(Instant::now(), false);
            }
        }
    }

    pub(super) fn delete(&mut self, item: u32) {
        self.changed |= self.by_id(item).is_some_and(Notice::persistent);
        self.items.retain(|e| e.id != item);
    }

    pub(super) fn clear_filtered(&mut self) {
        self.changed |= self.items.iter().any(|item| item.filtered && item.persistent());
        self.items.retain(|item| !item.filtered);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toast(id: u32) -> Notice {
        let app = App::from_id("example.app", "Example").unwrap();
        Notice::from_toast(
            app,
            Stamp {
                id,
                created: 133_000_000_000_000_000 + i64::from(id),
            },
            &["Team".into(), "Update".into()],
        )
    }

    fn wechat_policy() -> Policy {
        let mut policy = Policy {
            messages: true,
            sound: true,
            seconds: 5,
            ..Default::default()
        };
        policy.rules.entry("wechat".into()).or_default().receive = Some(true);
        policy
    }

    fn wechat_toast(id: u32) -> Notice {
        let mut item = toast(id);
        item.app = App::from_id("wechat", "WeChat").unwrap();
        item
    }

    #[test]
    fn capsule_burst_counts_only_confirmed_notifications_including_a_pending_flash() {
        let now = Instant::now();
        let mut inbox = Inbox::default();
        let policy = Policy { other: true, ..wechat_policy() };
        let message = wechat_toast(2);
        let at = message.at();
        inbox.push(Notice::from_flash(Client::Feishu, 2, 3, at), &policy, now, false);
        assert_eq!(inbox.burst_count(), 0);
        let first = toast(1);
        let first_id = first.id;
        inbox.push(first, &policy, now, false);
        assert_eq!(inbox.burst_count(), 1);
        inbox.hover(true, now);
        inbox.push(Notice::from_flash(Client::WeChat, 3, 6, at), &policy, now, false);
        assert_eq!(inbox.burst_count(), 1);
        inbox.push(message, &policy, now, false);
        inbox.push(wechat_toast(2), &policy, now, false);
        assert_eq!(inbox.burst_count(), 2);
        assert_eq!(inbox.preview().unwrap().id, first_id);
        inbox.hover(false, now);
        assert_eq!(inbox.preview().unwrap().stamp.unwrap().id, 2);
    }

    #[test]
    fn toast_and_flash_in_either_order_share_target_and_deadline() {
        let now = Instant::now();
        let policy = wechat_policy();
        for flash_first in [true, false] {
            let mut inbox = Inbox::default();
            let message = wechat_toast(1);
            let flash = Notice::from_flash(Client::WeChat, 3, 6, message.at());
            let (first, next) = if flash_first { (flash, message) } else { (message, flash) };
            let id = first.id;
            assert!(inbox.push(first, &policy, now, false));
            assert!(!inbox.push(next, &policy, now + Duration::from_secs(2), false));
            let active = inbox.preview().unwrap();
            assert_eq!((active.id, active.window), (id, Some((3, 6))));
            assert_eq!(active.body, "Update");
            assert_eq!(inbox.burst_count(), 1);
            assert_eq!(inbox.preview_at(), Some(now));
            assert!(inbox.expire(now + Duration::from_secs(5), false));
            assert!(inbox.preview_at().is_none());
        }
    }

    #[test]
    fn dismissed_flash_suppresses_its_body_and_pulses_but_not_another_toast() {
        let now = Instant::now();
        let policy = wechat_policy();
        let mut inbox = Inbox::default();
        let message = wechat_toast(1);
        let at = message.at();
        let flash = Notice::from_flash(Client::WeChat, 3, 6, at);
        let id = flash.id;
        assert!(inbox.push(flash, &policy, now, false));
        inbox.dismiss(id);
        assert!(!inbox.push(message, &policy, now, false));
        assert!(inbox.items[0].title.is_empty() && inbox.items[0].body.is_empty());
        for second in 1..=12 {
            let pulse = Notice::from_flash(Client::WeChat, 3, 6, at + second);
            assert!(!inbox.push(pulse, &policy, now + Duration::from_secs(second as u64), false));
        }
        assert_eq!(inbox.unread(), 0);
        assert!(inbox.preview().is_none());
        assert!(inbox.push(wechat_toast(2), &policy, now + Duration::from_secs(13), false));
        assert_eq!(inbox.preview().unwrap().stamp.unwrap().id, 2);
        assert_eq!(inbox.burst_count(), 1);
    }

    #[test]
    fn separate_windows_and_reused_handles_never_share_a_click_target() {
        let now = Instant::now();
        let policy = wechat_policy();
        let mut inbox = Inbox::default();
        let message = wechat_toast(1);
        for (hwnd, pid) in [(3, 6), (3, 7), (4, 7)] {
            let flash = Notice::from_flash(Client::WeChat, hwnd, pid, message.at());
            assert!(inbox.push(flash, &policy, now, false));
        }
        assert!(inbox.push(message, &policy, now, false));
        assert_eq!(inbox.preview().unwrap().window, None);
        assert!(inbox.items.iter().skip(1).all(|entry| entry.body.is_empty()));
        inbox.end_flashes(Client::WeChat, 6, Instant::now());
        let next = |pid| Notice::from_flash(Client::WeChat, 3, pid, wechat_toast(1).at() + 1);
        assert!(!inbox.push(next(7), &policy, now, false));
        assert!(inbox.push(next(6), &policy, now, false));
    }

    #[test]
    fn hover_pins_the_displayed_notice_and_releases_to_the_newest_only() {
        let now = Instant::now();
        let second = |n| now + Duration::from_secs(n);
        let mut inbox = Inbox::default();
        let policy = Policy { other: true, seconds: 5, ..Default::default() };
        inbox.push(toast(1), &policy, now, false);
        inbox.hover(true, second(1));
        inbox.push(toast(2), &policy, second(4), false);
        inbox.hover(true, second(6));
        inbox.push(toast(3), &policy, second(9), false);
        assert!(!inbox.expire(second(18), false));
        assert_eq!(inbox.preview().unwrap().stamp.unwrap().id, 1);
        assert_eq!(inbox.preview_at(), Some(now));
        assert_eq!(inbox.burst_count(), 3);
        inbox.hover(false, second(20));
        assert_eq!(inbox.preview().unwrap().stamp.unwrap().id, 3);
        assert_eq!(inbox.preview_at(), Some(second(9)));
        assert!(!inbox.expire(second(24), false));
        assert!(inbox.expire(second(25), false));
        assert!(inbox.preview().is_none());
        assert_eq!(inbox.unread(), 3);
    }

    #[test]
    fn session_limit_keeps_an_older_unread_before_newer_handled_records() {
        let mut inbox = Inbox::default();
        let now = Instant::now();
        let policy = wechat_policy();
        let oldest = wechat_toast(1);
        let oldest_id = oldest.id;
        inbox.push(oldest, &policy, now, true);
        for n in 2..=(SESSION_LIMIT as u32 + 3) {
            let next = wechat_toast(n);
            let id = next.id;
            inbox.push(next, &policy, now, true);
            if n % 2 == 0 {
                inbox.mark(id);
            } else {
                inbox.dismiss(id);
            }
        }
        assert_eq!(inbox.items.len(), SESSION_LIMIT);
        assert_eq!(inbox.unread(), 1);
        assert!(inbox.by_id(oldest_id).unwrap().unread);
        assert!(inbox.items.iter().all(|item| item.stamp.unwrap().id != 2));
    }

    #[test]
    fn long_bursts_keep_all_unread_including_the_pinned_target_until_handled() {
        let now = Instant::now();
        let mut inbox = Inbox::default();
        let policy = wechat_policy();
        let first = wechat_toast(0);
        let id = first.id;
        inbox.push(first, &policy, now, false);
        inbox.hover(true, now);
        let last = SESSION_LIMIT as u32 + 2;
        for n in 1..=last {
            inbox.push(wechat_toast(n), &policy, now, false);
        }
        assert_eq!(inbox.unread(), last as usize + 1);
        assert_eq!(inbox.preview().unwrap().id, id);
        inbox.dismiss(id);
        assert_eq!(inbox.unread(), last as usize);
        assert_eq!(inbox.preview().unwrap().stamp.unwrap().id, last);
        inbox.hover(true, now);
        assert!(inbox.expire(now, true));
        inbox.hover(false, now);
        assert!(inbox.preview().is_none());
    }

    #[test]
    fn retiring_a_replaced_card_keeps_unread_and_advances_only_to_a_pending_arrival() {
        let now = Instant::now();
        let mut inbox = Inbox::default();
        let policy = Policy { other: true, seconds: 5, ..Default::default() };
        let first = toast(1);
        let second = toast(2);
        let (shown, pending) = (first.id, second.id);
        inbox.push(first, &policy, now, false);
        inbox.hover(true, now);
        inbox.push(second, &policy, now, false);
        inbox.retire_preview(pending);
        assert_eq!(inbox.preview().unwrap().id, shown);
        inbox.retire_preview(shown);
        assert_eq!(inbox.preview().unwrap().id, pending);
        inbox.retire_preview(shown);
        assert_eq!(inbox.preview().unwrap().id, pending);
        inbox.retire_preview(pending);
        assert!(inbox.preview().is_none());
        assert_eq!(inbox.unread(), 2);
        assert_eq!(inbox.items.len(), 2);
    }

    #[test]
    fn separate_app_ids_do_not_confuse_qq_music_and_business_wechat() {
        assert_eq!(Client::app_id("QQMusic"), Client::Other);
        assert_eq!(Client::app_id("Tencent.QQ_abc!App"), Client::QQ);
        assert_eq!(Client::app_id("Tencent.WeChatWork"), Client::WeCom);
        assert_eq!(Client::process("WeChatAppEx.exe"), Client::Other);
        assert_eq!(Client::process("WXWork.exe"), Client::WeCom);
        assert_eq!(
            Client::app_id("TelegramMessengerLLP.TelegramDesktop_abc!Telegram"),
            Client::Telegram
        );
        assert_eq!(Client::app_id("Telegram.TelegramDesktop.Store"), Client::Telegram);
        assert_eq!(
            Client::app_id("Telegram.TelegramDesktop.0123456789abcdef0123456789abcdef"),
            Client::Telegram
        );
        assert_eq!(Client::app_id("Telegram.TelegramDesktop.Fake"), Client::Other);
    }

    #[test]
    fn body_consent_and_app_rules_are_enforced_before_preview_or_storage() {
        let mut inbox = Inbox::default();
        let mut policy = Policy {
            other: true,
            history: true,
            sound: true,
            ..Default::default()
        };
        let now = Instant::now();
        assert!(inbox.push(toast(1), &policy, now, false));
        assert_eq!(inbox.preview().unwrap().title, "");
        assert_eq!(inbox.preview().unwrap().body, "");
        assert!(!inbox.push(toast(1), &policy, now, false));
        policy.messages = true;
        policy.rules.insert(
            "example.app".into(),
            Rule {
                mute: words("update, other"),
                ..Default::default()
            },
        );
        assert!(!inbox.push(toast(2), &policy, now, false));
        assert_eq!(inbox.unread(), 1);
        assert!(inbox.items[0].filtered);
        assert_eq!(inbox.preview().unwrap().stamp.unwrap().id, 1);
    }

    #[test]
    fn flashes_are_debounced_and_never_persisted() {
        let mut inbox = Inbox::default();
        let policy = Policy {
            history: true,
            sound: true,
            ..Default::default()
        };
        let now = Instant::now();
        for second in [10, 11, 12, 16] {
            inbox.push(
                Notice::from_flash(Client::WeChat, 2, 6, second),
                &policy,
                now,
                false,
            );
        }
        assert_eq!(inbox.unread(), 2);
        assert!(inbox.items.iter().all(|n| !n.persistent()));
        assert!(!inbox.changed);
    }

    #[test]
    fn a_burst_is_bounded_and_expiry_never_replays_an_older_notice() {
        let mut inbox = Inbox::default();
        let now = Instant::now();
        let policy = Policy {
            other: true,
            seconds: 5,
            ..Default::default()
        };
        for n in 0..10 {
            inbox.push(toast(n), &policy, now + Duration::from_secs(u64::from(n)), false);
        }
        assert_eq!(inbox.preview().unwrap().stamp.unwrap().id, 9);
        assert!(inbox.expire(now + Duration::from_secs(10), false));
        assert!(inbox.preview().is_none());
        assert_eq!(inbox.unread(), 10);
        inbox.push(toast(100), &policy, now, true);
        assert!(inbox.preview().is_none());
    }
}
