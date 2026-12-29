//! 岛的偏好只占一个顶层键。向导草稿、已提交设置和访问授权需要分开处理。
use super::api::{Action, Effect, InputKind, Page, Row};
use super::theme::{material_choice, MATERIAL_LABELS};
use crate::{config, i18n::t};
use serde_json::{json, Value};

const KEY: &str = "Island";
pub(super) const PREVIEW_MODE_KEY: &str = "notice_preview_mode";
const FINISH: u32 = 100;
const SKIP: u32 = 101;
const PREVIOUS: u32 = 102;
const NEXT: u32 = 103;
const LOOK: u32 = 110;
const IDLE: u32 = 120;
const LIMIT: u32 = 130;
const TINT: u32 = 140;
const MATERIAL: u32 = 144;
const RESTART: u32 = 151;
const RESET: u32 = 152;
const EXPORT: u32 = 153;
const IMPORT: u32 = 154;
const RECOVER: u32 = 155;
const SHORTCUT: u32 = 160;
const ORDER: u32 = 180;
const SUBPAGES: &[Page] = &[
    Page::Appearance,
    Page::Permissions,
    Page::Shortcuts,
    Page::Diagnostics,
];
pub const SEARCH: u32 = 205;
const CLEAR_SEARCH: u32 = 206;
const FOUND_TOOL: u32 = 220;
const FOUND_PREF: u32 = 300;
const TOGGLE: u32 = 500;

/// 缺键视为关闭。升级不会基于其他模块的权限自动打开新数据来源。
const FLAGS: &[(&str, &str)] = &[
    ("enabled", "Enable Dynamic Island"),
    ("music", "Playback controls"),
    ("lyrics", "Show synced lyrics"),
    ("agents", "Read local AI sessions"),
    ("approvals", "Enable approval connections"),
    ("notifications", "Windows notification access"),
    ("messages", "Show message previews"),
    ("clipboard", "Keep clipboard history"),
    ("clipboard_rich", "Include images and files"),
    ("devices", "Read device battery levels"),
    ("focus", "Eye care reminders"),
    ("quiet", "Do not disturb in full screen"),
    ("motion_off", "Reduce island motion"),
    ("approval_keys", "Approval shortcuts while focused"),
    ("media_browser", "Include browser media"),
    ("mail", "Email accounts"),
    ("translate", "Online translation"),
    ("weather", "Online weather"),
    ("history", "Save notification history"),
    ("glass", "Translucent capsule"),
    ("always_show", "Keep paused media visible"),
    ("wechat", "WeChat activity alerts"),
    ("dingtalk", "DingTalk activity alerts"),
    ("feishu", "Feishu activity alerts"),
    ("wecom", "WeCom activity alerts"),
    ("music_cover", "Show album artwork"),
    ("wheel_tools", "Switch tools with the wheel"),
    ("home_first", "Open tools first when clicking an activity"),
    (
        "close_on_leave",
        "Close tools and music 5 seconds after leaving",
    ),
];

pub const HOTKEYS: &[(&str, Page)] = &[
    ("key_main", Page::Home),
    ("key_clipboard", Page::Clipboard),
    ("key_translate", Page::Translate),
    ("key_capture", Page::Capture),
    ("key_music", Page::Music),
    ("key_topmost", Page::Topmost),
    ("key_record", Page::Capture),
    ("key_previous", Page::Music),
    ("key_play", Page::Music),
    ("key_next", Page::Music),
];

/// 打开音乐页的快捷键允许在页面中重新启用音乐，只有直接控制播放的按键需要订阅。
pub(super) fn hotkey_enabled(values: &Value, key: &str) -> bool {
    !matches!(key, "key_previous" | "key_play" | "key_next") || flag(values, "music")
}

/// 旧版从权限页关闭浏览器时可能仍保存着浏览器的会话 ID。
pub(super) fn preferred_player(values: &Value) -> Option<&str> {
    values["media_player"]
        .as_str()
        .filter(|id| !id.is_empty() && (flag(values, "media_browser") || !crate::music::browser(id)))
}

fn hotkey_label(key: &str, page: Page) -> &'static str {
    match key {
        "key_main" => t("Open tools"),
        "key_record" => t("Record screen"),
        "key_previous" => t("Previous"),
        "key_play" => t("Play or pause"),
        "key_next" => t("Next"),
        "key_capture" => t("Take screenshot"),
        _ => page.label(),
    }
}

const ORDER_OPTIONS: &[(&str, &str)] = &[
    ("smart", "Pending items first"),
    ("work", "Work tools first"),
    ("media", "Media first"),
];
const PREVIEW: &[(&str, &str)] = &[("dark", "Dark"), ("light", "Light"), ("auto", "Automatic")];
const PALETTE: &[(&str, [u8; 3])] = &[
    ("Mint", [92, 226, 195]),
    ("Blue", [102, 179, 255]),
    ("Purple", [197, 156, 255]),
    ("Orange", [255, 168, 91]),
];

/// 通知和邮件共用展示方式。正文、发件人和主题仍由各自的数据源授权。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PreviewMode {
    #[default]
    Hover,
    Direct,
    Icon,
}

/// 旧配置或损坏的值均按悬停预览处理，只有明确选择直接预览才自动展示摘要。
pub(crate) fn preview_mode(v: &Value) -> PreviewMode {
    v.get(PREVIEW_MODE_KEY)
        .filter(|mode| mode.is_string())
        .and_then(|mode| serde::Deserialize::deserialize(mode).ok())
        .unwrap_or_default()
}

pub fn flag(settings: &Value, name: &str) -> bool {
    if name == "glass" {
        return super::theme::translucent(settings);
    }
    // 滚轮保持初版行为。所有数据源仍需明确启用。
    settings
        .get(name)
        .and_then(Value::as_bool)
        .unwrap_or(name == "wheel_tools")
}

pub fn tint(settings: &Value) -> [u8; 3] {
    PALETTE
        .get(settings["tint"].as_u64().unwrap_or(0) as usize)
        .unwrap_or(&PALETTE[0])
        .1
}

fn defaults() -> Value {
    json!({"version":1,"enabled":true,"music":true,"lyrics":true,"music_cover":true,
        "look":"auto","width":320,"idle":0,"order":"smart","wheel_tools":true})
}

fn allowed(value: &Value) -> bool {
    value["guide"] == "completed" && flag(value, "enabled")
}

/// 设置变更失败时保留旧状态和草稿。没有完成标记的旧配置不触发任何监听。
pub struct Settings {
    pub values: Value,
    pub step: usize,
    draft: Option<Value>,
    query: String,
    pub warning: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            values: json!({}),
            step: 0,
            draft: None,
            query: String::new(),
            warning: None,
        }
    }
}

impl Settings {
    pub fn load() -> Self {
        let values = config::read_disk()
            .and_then(|mut v| v.get_mut(KEY).map(Value::take))
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        Self {
            values,
            ..Self::default()
        }
    }

    pub fn first_run(&self) -> bool {
        !matches!(self.values["guide"].as_str(), Some("completed" | "skipped"))
    }

    pub fn enabled(&self) -> bool {
        allowed(&self.values)
    }

    pub fn begin(&mut self) {
        self.step = 0;
        self.warning = None;
        let mut draft = defaults();
        if let Some(old) = self.values.as_object() {
            draft.as_object_mut().unwrap().extend(old.clone());
        }
        draft["enabled"] = json!(true);
        self.draft = Some(draft);
    }

    pub(super) fn guide_active(&self) -> bool {
        self.draft.is_some()
    }

    /// 应用真的退出或显式重置时丢弃未提交内容。退出本身不算用户跳过首次向导。
    pub(super) fn discard_guide(&mut self) {
        if self.draft.take().is_some() {
            self.step = 0;
            self.warning = None;
        }
    }

    pub fn shown(&self, page: Page) -> &Value {
        if page == Page::Wizard {
            self.draft.as_ref().unwrap_or(&self.values)
        } else {
            &self.values
        }
    }

    fn result_pages(&self) -> Vec<Page> {
        let mut pages = SUBPAGES.to_vec();
        pages.extend_from_slice(&[Page::Wizard, Page::Settings]);
        if self.enabled() {
            pages.extend_from_slice(super::state::TOOLS);
        }
        pages
    }

    fn result_rows(&self, rows: &mut Vec<Row>) {
        let query = self.query.trim().to_lowercase();
        rows.push(Row::item(
            SEARCH,
            t("Search"),
            if query.is_empty() {
                t("Type a name or keyword")
            } else {
                &self.query
            },
        ));
        if !query.is_empty() {
            rows.push(Row::buttons([(CLEAR_SEARCH, t("Clear search"))]));
        }
        let start = rows.len();
        for (i, p) in self.result_pages().iter().enumerate() {
            let name = p.label();
            let detail = p.description();
            if query.is_empty()
                || [name, detail, super::state::tool_name(*p)]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&query))
            {
                rows.push(Row::item(
                    FOUND_TOOL + i as u32,
                    name,
                    if name == detail { "" } else { detail },
                ));
            }
        }
        if !query.is_empty() {
            for (i, &(key, label)) in FLAGS.iter().enumerate() {
                if ![key, label, t(label)]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&query))
                {
                    continue;
                }
                let page = preference_page(key);
                rows.push(Row::item(FOUND_PREF + i as u32, t(label), page.label()));
            }
        }
        if rows.len() == start {
            rows.push(Row::text(t("No matching tools or settings")));
        }
    }

    fn finish_value(&self, accept: bool) -> Value {
        if accept {
            let mut next = self.draft.clone().unwrap_or_else(defaults);
            next["guide"] = json!("completed");
            next
        } else {
            let mut next = self.values.clone();
            if self.first_run() {
                next["guide"] = json!("skipped");
            }
            next
        }
    }

    pub fn finish(&mut self, accept: bool) -> bool {
        if !self.commit(self.finish_value(accept)) {
            return false;
        }
        self.draft = None;
        true
    }

    pub fn commit(&mut self, next: Value) -> bool {
        self.commit_with(next, |value| config::try_save_key(KEY, value))
    }

    fn commit_with(&mut self, mut next: Value, save: impl FnOnce(Value) -> std::io::Result<()>) -> bool {
        // AI 用量由 WinDock 原有开关管理，不能把临时投影存成另一份用户设置。
        let usage = flag(&self.values, "ai_usage");
        if let Some(obj) = next.as_object_mut() {
            obj.remove("ai_usage");
        } else {
            return false;
        }
        match save(next.clone()) {
            Ok(()) => {
                next["ai_usage"] = json!(usage);
                self.values = next;
                self.warning = None;
                true
            }
            Err(_) => {
                self.warning = Some(t("Could not save settings. Check write access and try again.").into());
                false
            }
        }
    }

    pub fn reset(&mut self) -> bool {
        self.commit(json!({"version":1,"guide":"skipped","enabled":false}))
    }

    pub fn change(&mut self, page: Page, key: &str, value: Value) -> bool {
        if page == Page::Wizard {
            if let Some(v) = &mut self.draft {
                change_flag(v, key, value);
                return true;
            }
            return false;
        }
        let mut next = self.values.clone();
        change_flag(&mut next, key, value);
        if key == "enabled" && flag(&next, key) {
            next["guide"] = json!("completed");
        }
        self.commit(next)
    }

    pub fn rows(&self, page: Page) -> Vec<Row> {
        let mut rows = Vec::new();
        let v = self.shown(page);
        if let Some(w) = &self.warning {
            rows.push(Row::text(w));
        }
        match page {
            Page::Wizard => {
                rows.push(Row::progress("", (self.step + 1) as f32 / 3.));
                match self.step {
                    0 => {
                        rows.push(Row::heading(t("Preview your menu bar")));
                        rows.push(Row::text(t(
                            "Click to see unread notifications or, if there are none, the weather. Select ··· for tools.",
                        )));
                        appearance(&mut rows, v, false);
                    }
                    1 => {
                        rows.push(Row::heading(t("Choose features")));
                        rows.push(Row::text(t(
                            "Tasks, notes and the file shelf are built in. Choose any additional sources.",
                        )));
                        flags(
                            &mut rows,
                            v,
                            &[
                                "music",
                                "lyrics",
                                "agents",
                                "notifications",
                                "wechat",
                                "mail",
                                "clipboard",
                                "translate",
                                "devices",
                                "focus",
                            ],
                        );
                    }
                    _ => {
                        rows.push(Row::heading(t("Review access")));
                        rows.push(Row::text(t("New choices take effect after setup. Existing connections stay active. Windows access and account sign-in are separate.")));
                        if flag(v, "agents") {
                            rows.push(Row::text(t("Local AI session titles and status may appear on your desktop. Hooks require a separate confirmation.")));
                            flags(&mut rows, v, &["approvals"]);
                        }
                        if flag(v, "notifications") {
                            rows.push(Row::text(t("Notification access can expose private messages. Choose what the island may display or retain.")));
                            flags(&mut rows, v, &["messages", "history"]);
                        }
                        if flag(v, "clipboard") {
                            rows.push(Row::text(t("Clipboard history stores copied text on this computer. Pause or clear it at any time.")));
                            flags(&mut rows, v, &["clipboard_rich"]);
                        }
                        if flag(v, "translate") {
                            rows.push(Row::text(t(
                                "Only submitted text is sent to the selected translation service.",
                            )));
                        }
                        flags(&mut rows, v, &["quiet"]);
                    }
                }
                let mut controls = vec![(SKIP, t("Skip"))];
                if self.step > 0 {
                    controls.push((PREVIOUS, t("Back")));
                }
                if self.step == 2 {
                    controls.push((FINISH, t("Enable island")))
                } else {
                    controls.push((NEXT, t("Continue")))
                }
                rows.push(Row::buttons(controls));
            }
            Page::Appearance => appearance(&mut rows, v, true),
            Page::Search => self.result_rows(&mut rows),
            Page::Permissions => {
                rows.push(Row::text(t(
                    "Choose data sources individually. Turning a source off stops its listener.",
                )));
                for (heading, keys) in [
                    ("AI tools", &["agents", "approvals"][..]),
                    (
                        "Notifications",
                        &[
                            "notifications",
                            "messages",
                            "history",
                            "wechat",
                            "dingtalk",
                            "feishu",
                            "wecom",
                            "mail",
                        ],
                    ),
                    ("Clipboard", &["clipboard", "clipboard_rich"]),
                    (
                        "Music",
                        &["music", "music_cover", "lyrics", "media_browser", "always_show"],
                    ),
                    ("Online services", &["translate", "weather"]),
                    ("System tools", &["devices", "focus"]),
                ] {
                    rows.push(Row::heading(t(heading)));
                    flags(&mut rows, v, keys);
                }
            }
            Page::Shortcuts => {
                rows.push(Row::text(t(
                    "Use Ctrl, Alt, Shift or Win with a letter, a digit or F1–F12. Leave blank to remove.",
                )));
                for (i, (key, section)) in HOTKEYS.iter().enumerate() {
                    let label = match v[*key].as_str().filter(|s| !s.is_empty()) {
                        Some(value) if !hotkey_enabled(v, key) => format!("{} · {}", value, t("Paused")),
                        Some(value) => value.to_owned(),
                        None => t("Not assigned").to_owned(),
                    };
                    rows.push(Row::item(SHORTCUT + i as u32, hotkey_label(key, *section), label));
                }
                flags(&mut rows, v, &["approval_keys"]);
                rows.push(Row::text(t(
                    "Ctrl+Shift+Y / N / T applies only to a focused approval card.",
                )));
            }
            _ => {
                flags(&mut rows, v, &["enabled"]);
                rows.push(Row::item(
                    RESTART,
                    t("Run setup again"),
                    t("Preview appearance, features and access"),
                ));
                for (i, p) in SUBPAGES.iter().enumerate() {
                    rows.push(Row::item(200 + i as u32, p.label(), p.description()));
                }
                flags(&mut rows, v, &["quiet"]);
                rows.push(Row::heading(t("Backup and migration")));
                rows.push(Row::text(t("Export display, shortcuts and selected tool preferences. Accounts, permissions and history stay on this computer.")));
                rows.push(Row::buttons([
                    (EXPORT, t("Export…")),
                    (IMPORT, t("Import…")),
                    (RESET, t("Reset…")),
                ]));
                rows.push(Row::item(
                    RECOVER,
                    t("Undo preference import"),
                    t("Restore preferences and keep merged data"),
                ));
            }
        }
        rows
    }

    pub fn act(&mut self, page: Page, action: Action) -> Vec<Effect> {
        let v = self.shown(page);
        let mut result = Vec::new();
        let set = |k: &str, v: Value| Effect::Set(k.to_owned(), v);
        match action {
            Action::Click(id) if id >= TOGGLE => {
                if let Some((k, _)) = FLAGS.get((id - TOGGLE) as usize) {
                    let on = !flag(v, k);
                    if page != Page::Wizard
                        && on
                        && matches!(
                            *k,
                            "clipboard"
                                | "clipboard_rich"
                                | "agents"
                                | "notifications"
                                | "messages"
                                | "history"
                                | "approvals"
                                | "devices"
                                | "translate"
                                | "weather"
                        )
                    {
                        let msg = format!(
                            "{}\n\n{}",
                            t(FLAGS[(id - TOGGLE) as usize].1),
                            t("Enable this source for Dynamic Island on this computer?")
                        );
                        return vec![Effect::Confirm(id, msg)];
                    }
                    result.push(set(k, json!(on)));
                }
            }
            Action::Confirmed(id) if id >= TOGGLE => {
                if let Some((k, _)) = FLAGS.get((id - TOGGLE) as usize) {
                    result.push(set(k, json!(true)))
                }
            }
            Action::Click(id) if (LOOK..LOOK + PREVIEW.len() as u32).contains(&id) => {
                result.push(set("look", json!(PREVIEW[(id - LOOK) as usize].0)))
            }
            Action::Click(id) if (IDLE..IDLE + 3).contains(&id) => result.push(set("idle", json!(id - IDLE))),
            Action::Click(id) if (LIMIT..LIMIT + 3).contains(&id) => {
                result.push(set("width", json!([220, 320, 440][(id - LIMIT) as usize])))
            }
            Action::Click(id) if (TINT..TINT + PALETTE.len() as u32).contains(&id) => {
                result.push(set("tint", json!(id - TINT)))
            }
            Action::Click(id) if (MATERIAL..MATERIAL + MATERIAL_LABELS.len() as u32).contains(&id) => {
                result.push(set("panel_material", json!(id - MATERIAL)))
            }
            Action::Click(id) if (ORDER..ORDER + ORDER_OPTIONS.len() as u32).contains(&id) => {
                result.push(set("order", json!(ORDER_OPTIONS[(id - ORDER) as usize].0)))
            }
            Action::Click(id) if (SHORTCUT..SHORTCUT + HOTKEYS.len() as u32).contains(&id) => {
                let (key, p) = HOTKEYS[(id - SHORTCUT) as usize];
                result.push(Effect::Edit(
                    id,
                    hotkey_label(key, p).to_owned(),
                    v[key].as_str().unwrap_or("").into(),
                    InputKind::Line,
                ));
            }
            Action::Edited(id, value) if (SHORTCUT..SHORTCUT + HOTKEYS.len() as u32).contains(&id) => {
                let key = HOTKEYS[(id - SHORTCUT) as usize].0;
                result.push(set(key, json!(value.trim())));
            }
            Action::Click(RESTART) => result.push(Effect::Open(Page::Wizard)),
            Action::Click(SEARCH) => result.push(Effect::Edit(
                SEARCH,
                t("Find tools and settings").into(),
                self.query.clone(),
                InputKind::Line,
            )),
            Action::Edited(SEARCH, text) => {
                self.query = text.trim().chars().take(96).collect();
                result.push(Effect::Refresh);
            }
            Action::Click(CLEAR_SEARCH) => {
                self.query.clear();
                result.push(Effect::Refresh);
            }
            Action::Click(id) if page == Page::Search && (FOUND_TOOL..FOUND_PREF).contains(&id) => {
                if let Some(p) = self.result_pages().get((id - FOUND_TOOL) as usize) {
                    result.push(Effect::Open(*p));
                }
            }
            Action::Click(id) if page == Page::Search && (FOUND_PREF..TOGGLE).contains(&id) => {
                if let Some(&(key, _)) = FLAGS.get((id - FOUND_PREF) as usize) {
                    result.push(Effect::Open(preference_page(key)));
                }
            }
            Action::Click(FINISH) => result.push(Effect::FinishWizard(true)),
            Action::Click(SKIP) => result.push(Effect::FinishWizard(false)),
            Action::Click(PREVIOUS) => {
                self.step = self.step.saturating_sub(1);
                result.push(Effect::Refresh);
            }
            Action::Click(NEXT) => {
                self.step = (self.step + 1).min(2);
                result.push(Effect::Refresh);
            }
            Action::Click(RESET) => result.push(Effect::Confirm(
                RESET,
                t("Reset island preferences and stop active sources? Saved files and notes will be kept.")
                    .into(),
            )),
            Action::Confirmed(RESET) => result.push(Effect::Reset),
            Action::Click(EXPORT) => result.push(Effect::Export),
            Action::Click(IMPORT) => result.push(Effect::Import),
            Action::Click(RECOVER) => result.push(Effect::Recover),
            Action::Click(id @ 200..=203) => result.push(Effect::Open(SUBPAGES[(id - 200) as usize])),
            _ => {}
        }
        result
    }
}

fn preference_page(key: &str) -> Page {
    match key {
        "enabled" | "quiet" => Page::Settings,
        "motion_off" | "glass" | "wheel_tools" | "home_first" | "close_on_leave" => Page::Appearance,
        "approval_keys" => Page::Shortcuts,
        _ => Page::Permissions,
    }
}

fn change_flag(value: &mut Value, key: &str, setting: Value) {
    value[key] = setting;
    if key == "order" {
        value["custom_order"] = Value::Null;
    }
    if matches!(key, "media_browser" | "media_player")
        && value.get("media_player").is_some()
        && preferred_player(value).is_none()
    {
        value["media_player"] = json!("");
    }
    if !flag(value, key) {
        let dependent: &[&str] = match key {
            "clipboard" => &["clipboard_rich"],
            "agents" => &["approvals", "approval_keys"],
            "approvals" => &["approval_keys"],
            "notifications" => &["messages", "history"],
            _ => &[],
        };
        for name in dependent {
            value[*name] = json!(false);
        }
    }
}

fn flags(rows: &mut Vec<Row>, v: &Value, keys: &[&str]) {
    for &key in keys {
        let parent = match key {
            "approvals" => Some("agents"),
            "approval_keys" => Some("approvals"),
            "clipboard_rich" => Some("clipboard"),
            "messages" | "history" => Some("notifications"),
            "music_cover" | "lyrics" | "media_browser" | "always_show" => Some("music"),
            _ => None,
        };
        if parent.is_some_and(|p| !flag(v, p)) {
            continue;
        }
        if let Some(i) = FLAGS.iter().position(|&(k, _)| k == key) {
            rows.push(Row::toggle(TOGGLE + i as u32, t(FLAGS[i].1), flag(v, key)));
        }
    }
}

fn appearance(rows: &mut Vec<Row>, v: &Value, advanced: bool) {
    let options = |start: u32, labels: &[&str], index: usize| {
        Row::Buttons(
            labels
                .iter()
                .enumerate()
                .map(|(i, label)| {
                    (
                        start + i as u32,
                        format!("{}{}", if i == index { "✓ " } else { "" }, t(label)),
                    )
                })
                .collect(),
        )
    };
    rows.push(Row::heading(t("Capsule appearance")));
    rows.push(options(
        LOOK,
        &["Dark", "Light", "Automatic"],
        PREVIEW.iter().position(|(k, _)| v["look"] == *k).unwrap_or(2),
    ));
    rows.push(options(
        TINT,
        &["Mint", "Blue", "Purple", "Orange"],
        v["tint"].as_u64().unwrap_or(0) as usize,
    ));
    rows.push(Row::heading(t("When idle")));
    rows.push(options(
        IDLE,
        &["Line", "Capsule", "Hidden"],
        v["idle"].as_u64().unwrap_or(0) as usize,
    ));
    if advanced {
        rows.push(Row::heading(t("Panel material")));
        rows.push(options(MATERIAL, &MATERIAL_LABELS, material_choice(v) as usize));
        rows.push(Row::heading(t("Maximum width")));
        rows.push(options(
            LIMIT,
            &["Compact", "Standard", "Wide"],
            match v["width"].as_u64() {
                Some(220) => 0,
                Some(440) => 2,
                _ => 1,
            },
        ));
        rows.push(Row::heading(t("Tool order")));
        let custom = v["custom_order"].as_array().is_some_and(|o| !o.is_empty());
        rows.push(options(
            ORDER,
            &["Pending items first", "Work tools first", "Media first"],
            if custom {
                usize::MAX
            } else {
                ORDER_OPTIONS
                    .iter()
                    .position(|(k, _)| v["order"] == *k)
                    .unwrap_or(0)
            },
        ));
        if custom {
            rows.push(Row::text(t("Custom order. Select a preset to reset it.")));
        }
    }
    flags(rows, v, &["glass", "motion_off"]);
    if advanced {
        rows.push(Row::heading(t("Panel behavior")));
        flags(rows, v, &["wheel_tools", "home_first", "close_on_leave"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capsule_preview_defaults_to_hover_and_preserves_permissions_on_save() {
        assert_eq!(preview_mode(&defaults()), PreviewMode::Hover);
        for invalid in [json!(null), json!(true), json!(1), json!("unknown"), json!({"direct": null})] {
            assert_eq!(preview_mode(&json!({PREVIEW_MODE_KEY: invalid})), PreviewMode::Hover);
        }
        let original = json!({"messages":false, "mail_preview":true, "notice_rules":{"example":{"receive":false}}});
        let mut settings = Settings::default();
        settings.values = original.clone();
        for mode in [PreviewMode::Direct, PreviewMode::Icon, PreviewMode::Hover] {
            let mut next = settings.values.clone();
            change_flag(&mut next, PREVIEW_MODE_KEY, json!(mode));
            let mut saved = Vec::new();
            assert!(settings.commit_with(next, |value| {
                saved = serde_json::to_vec(&value).unwrap();
                Ok(())
            }));
            let mut loaded: Value = serde_json::from_slice(&saved).unwrap();
            assert_eq!(preview_mode(&loaded), mode);
            loaded.as_object_mut().unwrap().remove(PREVIEW_MODE_KEY);
            assert_eq!(loaded, original);
        }
        let mut next = settings.values.clone();
        change_flag(&mut next, PREVIEW_MODE_KEY, json!(PreviewMode::Direct));
        assert!(!settings.commit_with(next, |_| Err(std::io::ErrorKind::PermissionDenied.into())));
        assert_eq!(preview_mode(&settings.values), PreviewMode::Hover);
    }

    #[test]
    fn material_buttons_keep_stable_ids_and_capsule_override_survives_follow_mode() {
        let mut settings = Settings::default();
        for choice in [None, Some(0), Some(1), Some(2), Some(3)] {
            settings.values = json!({});
            if let Some(id) = choice {
                settings.values["panel_material"] = json!(id);
            }
            let rows = settings.rows(Page::Appearance);
            let expected = choice.unwrap_or(3) as usize;
            let buttons = rows
                .iter()
                .find_map(|r| match r {
                    Row::Buttons(items) if items.first().is_some_and(|(id, _)| *id == MATERIAL) => {
                        Some(items)
                    }
                    _ => None,
                })
                .unwrap();
            assert_eq!(buttons.len(), 4);
            for (i, (id, name)) in buttons.iter().enumerate() {
                assert_eq!(*id, MATERIAL + i as u32);
                assert_eq!(name.starts_with("✓ "), i == expected);
                assert_eq!(name.trim_start_matches("✓ "), t(MATERIAL_LABELS[i]));
                assert!(
                    matches!(settings.act(Page::Appearance,Action::Click(*id)).as_slice(),
                    [Effect::Set(k,v)] if k=="panel_material"&&*v==json!(i))
                );
            }
            assert_eq!(flag(&settings.values, "glass"), expected != 0);
        }
        settings.values = json!({"glass":false,"panel_material":0,"look":"dark"});
        change_flag(&mut settings.values, "panel_material", json!(3));
        assert!(!flag(&settings.values, "glass"));
        assert_eq!(settings.values["look"], "dark");
        settings.begin();
        assert_eq!(settings.shown(Page::Wizard)["panel_material"], 3);
        assert!(!flag(settings.shown(Page::Wizard), "glass"));
    }

    #[test]
    #[ignore = "Runs alone with a fresh PID-scoped temporary configuration. No live profile or services."]
    fn first_launch_upgrade_and_concurrent_dock_saves_preserve_existing_preferences() {
        use std::{fs, path::PathBuf};
        assert_eq!(std::env::var("WINDOCK_ISLAND_NATIVE").as_deref(), Ok("1"));
        let root = PathBuf::from(config::dir());
        assert_eq!(
            root,
            std::env::temp_dir().join(format!("macdock-test-{}", std::process::id()))
        );
        fs::create_dir(&root).unwrap();
        let file = root.join("config.json");
        let base = json!({"AppsInDock":true,"FutureDockSetting":{"preserve":17},"WidgetPosition":[10,12]});
        fs::write(&file, serde_json::to_vec(&base).unwrap()).unwrap();
        let mut dock = config::Config::load();
        let mut first = Settings::load();
        assert!(first.first_run() && !first.enabled());
        first.begin();
        assert!(first.change(Page::Wizard, "clipboard", true.into()));
        assert!(first.finish(false));
        let mut again = Settings::load();
        assert!(!again.first_run() && !again.enabled() && !flag(&again.values, "clipboard"));
        again.begin();
        assert!(again.change(Page::Wizard, "music", false.into()));
        assert!(again.change(Page::Wizard, "width", 440.into()));
        assert!(again.finish(true));
        dock.pinned = vec!["Test.exe".into()];
        dock.save();
        let enabled = Settings::load();
        assert!(enabled.enabled() && !enabled.first_run());
        assert!(!flag(&enabled.values, "clipboard") && !flag(&enabled.values, "music"));
        assert_eq!(enabled.values["width"], 440);
        let saved = config::read_disk().unwrap();
        assert_eq!(saved["FutureDockSetting"], base["FutureDockSetting"]);
        assert_eq!(saved["WidgetPosition"], base["WidgetPosition"]);
        assert_eq!(saved["Pinned"], json!(["Test.exe"]));
        // 锁被另一个写入者持有时向导保留草稿，允许稍后重试。
        let mut retry = Settings::load();
        retry.begin();
        retry.change(Page::Wizard, "width", 220.into());
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.join("config.json.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        assert!(!retry.finish(true));
        assert_eq!(retry.shown(Page::Wizard)["width"], 220);
        assert_eq!(config::read_disk().unwrap(), saved);
        drop(lock);
        assert!(retry.finish(true));
        assert_eq!(Settings::load().values["width"], 220);
        for leaf in ["config.json", "config.json.bak", "config.json.lock"] {
            fs::remove_file(root.join(leaf)).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn skipping_does_not_apply_pending_permissions() {
        let mut s = Settings::default();
        s.begin();
        s.change(Page::Wizard, "agents", json!(true));
        s.change(Page::Wizard, "approvals", json!(true));
        let skipped = s.finish_value(false);
        assert_eq!(skipped, json!({"guide":"skipped"}));
        assert!(!allowed(&skipped));
        let accepted = s.finish_value(true);
        assert!(allowed(&accepted) && flag(&accepted, "agents") && flag(&accepted, "approvals"));
        assert!(!flag(&accepted, "clipboard"));
    }

    #[test]
    fn failed_wizard_save_retains_draft_without_starting_sources_or_persisting_dock_settings() {
        let mut settings = Settings::default();
        settings.values = json!({"version":1,"ai_usage":true,"guide":"skipped","unknown":13});
        let previous = settings.values.clone();
        settings.begin();
        assert!(settings.change(Page::Wizard, "clipboard", true.into()));
        assert!(!settings.commit_with(settings.finish_value(true), |value| {
            assert!(value.get("ai_usage").is_none());
            assert_eq!(value["unknown"], 13);
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        }));
        assert_eq!(settings.values, previous);
        assert!(!settings.enabled());
        assert!(settings.warning.is_some());
        assert!(flag(settings.shown(Page::Wizard), "clipboard"));
        assert!(settings.commit_with(settings.finish_value(true), |_| Ok(())));
        assert!(settings.enabled());
        assert!(flag(&settings.values, "ai_usage") && flag(&settings.values, "clipboard"));
        assert!(settings.warning.is_none());
    }

    #[test]
    fn diagnostics_open_even_when_setup_was_skipped() {
        let mut s = Settings::default();
        s.values = json!({"guide":"skipped"});
        let rows = s.rows(Page::Settings);
        let link = rows
            .iter()
            .find_map(|r| match r {
                Row::Item { id, title, .. } if title == Page::Diagnostics.label() => Some(*id),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            s.act(Page::Settings, Action::Click(link)).as_slice(),
            [Effect::Open(Page::Diagnostics)]
        ));
        assert!(Page::Diagnostics.is_setting() && !s.enabled());
    }

    #[test]
    fn disabling_browser_media_releases_only_incompatible_player_pins() {
        let mut prefs = json!({"music":true,"media_browser":true,"media_player":"msedge.exe"});
        assert_eq!(preferred_player(&prefs), Some("msedge.exe"));
        change_flag(&mut prefs, "media_browser", json!(false));
        assert_eq!(prefs["media_player"], "");
        change_flag(&mut prefs, "media_browser", json!(true));
        assert_eq!(preferred_player(&prefs), None);
        change_flag(&mut prefs, "media_player", json!("QQMusic.exe"));
        change_flag(&mut prefs, "media_browser", json!(false));
        assert_eq!(preferred_player(&prefs), Some("QQMusic.exe"));
        // 延迟抵达的播放器选择也不能把已禁用的浏览器再次写入。
        change_flag(&mut prefs, "media_player", json!("chrome.exe"));
        assert_eq!(prefs["media_player"], "");
    }

    #[test]
    fn revoked_source_does_not_reactivate_dependent_permissions() {
        let mut opts = json!({"agents":true,"approvals":true,"approval_keys":true,"other":4});
        change_flag(&mut opts, "agents", json!(false));
        change_flag(&mut opts, "agents", json!(true));
        assert!(!flag(&opts, "approvals") && !flag(&opts, "approval_keys"));
        assert_eq!(opts["other"], 4);
    }
    #[test]
    fn search_does_not_enable_a_sensitive_source() {
        let mut s = Settings::default();
        s.act(Page::Search, Action::Edited(SEARCH, "clipboard".into()));
        let rows = s.rows(Page::Search);
        let id = rows
            .iter()
            .find_map(|row| match row {
                Row::Item { id, .. } if *id >= FOUND_PREF => Some(*id),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            s.act(Page::Search, Action::Click(id)).as_slice(),
            [Effect::Open(Page::Permissions)]
        ));
        assert!(!flag(&s.values, "clipboard"));
    }
}
