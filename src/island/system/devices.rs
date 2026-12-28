//! Reuse the same wireless sampling and audio controls as the Dock.
#[path = "battery_history.rs"]
mod history;

use super::super::api::{wake, Action, Context, Effect, Page, Row};
use crate::{i18n::t, sysctl, wireless};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
        Arc,
    },
    time::{Duration, Instant},
};
use windows::Win32::Security::Cryptography::{
    BCryptGenRandom, BCryptHash, BCRYPT_HMAC_SHA256_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};
use windows::Win32::System::{
    Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED},
    Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
};

const ENABLE: u32 = 1;
const LOW: u32 = 2;
const LIMIT: u32 = 3;
const REFRESH: u32 = 4;
const DOWN: u32 = 5;
const UP: u32 = 6;
const SOUND: u32 = 7;
const BLE: u32 = 8;
const HISTORY: u32 = 9;
const CHOOSE: u32 = 10;
const DONE: u32 = 11;
const PC_ALERT: u32 = 12;
const RESET: u32 = 13;
const PC: &str = "local:pc";
const CHOICES: &str = "system_battery_choices";
const HIDDEN: u8 = 1;
const MUTED: u8 = 2;

fn seed() -> Option<String> {
    let mut key = [0u8; 16];
    unsafe { BCryptGenRandom(None, &mut key, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
        .ok()
        .ok()?;
    Some(format!("{:032x}", u128::from_be_bytes(key)))
}

fn valid_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|c| c.is_ascii_hexdigit())
}

// The settings file never receives a Bluetooth address, HID path, display
// name or Windows endpoint ID. The random namespace is local to this profile.
fn anonymous(key: &str, id: &str) -> Option<String> {
    let mut digest = [0u8; 32];
    unsafe {
        BCryptHash(
            BCRYPT_HMAC_SHA256_ALG_HANDLE,
            Some(key.as_bytes()),
            id.as_bytes(),
            &mut digest,
        )
    }
    .ok()
    .ok()?;
    Some(format!(
        "{:032x}",
        u128::from_be_bytes(digest[..16].try_into().ok()?)
    ))
}

fn flags(choices: &Value, id: &str) -> u8 {
    let Some(key) = choices["key"].as_str().filter(|s| valid_id(s)) else {
        return 0;
    };
    let Some(name) = anonymous(key, id) else {
        return HIDDEN | MUTED;
    };
    choices["devices"][&name]
        .as_u64()
        .filter(|&n| n <= 3)
        .unwrap_or(0) as u8
}

fn toggle(choices: &Value, id: &str, flag: u8) -> Option<Value> {
    let key = choices["key"]
        .as_str()
        .filter(|s| valid_id(s))
        .map(str::to_owned)
        .or_else(seed)?;
    let name = anonymous(&key, id)?;
    let mut devices = serde_json::Map::new();
    if let Some(previous) = choices["devices"].as_object() {
        for (key, mode) in previous {
            if key != &name && valid_id(key) && mode.as_u64().is_some_and(|n| (1..=3).contains(&n)) {
                devices.insert(key.clone(), mode.clone());
            }
        }
    }
    let mode = flags(choices, id) ^ flag;
    if mode != 0 {
        devices.insert(name, json!(mode));
    }
    (devices.len() <= 256).then(|| json!({"key":key, "devices":devices}))
}

struct Entry {
    device: wireless::Device,
    display: u32,
    alert: u32,
}

// The shared Dock tile maps XInput's four charge bands to drawing positions.
// They never represent measured percentages in the island or its reminders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Charge {
    Empty,
    Percent(u8),
    Low,
    Medium,
    Full,
}

impl Charge {
    fn from_device(d: &wireless::Device) -> Option<Self> {
        if !d.known || d.level > 100 {
            return None;
        }
        if d.id.starts_with("xinput:") {
            return match d.level {
                5 => Some(Self::Empty),
                30 => Some(Self::Low),
                65 => Some(Self::Medium),
                100 => Some(Self::Full),
                _ => None,
            };
        }
        Some(Self::Percent(d.level))
    }

    fn low(self, limit: u8) -> bool {
        match self {
            Self::Percent(n) => n <= limit,
            Self::Low | Self::Empty => true,
            _ => false,
        }
    }

    fn label(self) -> String {
        t(match self {
            Self::Percent(n) => return format!("{n}%"),
            Self::Empty => "Battery empty",
            Self::Low => "Low battery",
            Self::Medium => "Medium battery level",
            Self::Full => "Battery full",
        })
        .into()
    }
}

#[derive(Default)]
struct Alerts {
    low: Vec<(String, String, Charge)>,
    warned: HashSet<String>,
}

impl Alerts {
    fn update(&mut self, ctx: &Context, pc: Option<(u8, bool)>, entries: &[Entry]) {
        self.low.clear();
        if !ctx.on("devices") || !ctx.on("system_battery_alerts") {
            self.warned.clear();
            return;
        }
        let limit = threshold(ctx);
        let choices = &ctx.settings[CHOICES];
        let mut retain = HashSet::new();
        // A lost reading is not evidence of a recharge. Suppress stale prompts
        // during sleep, while keeping any already delivered warning latched.
        let mut consider = |id: &str, name: &str, reading: Option<(Charge, bool)>| {
            if flags(choices, id) & MUTED != 0 {
                return;
            }
            if let Some((level, powered)) = reading {
                if powered || !level.low(limit) {
                    return;
                }
                if !self.warned.contains(id) {
                    self.low.push((id.to_owned(), name.to_owned(), level));
                }
            }
            retain.insert(id.to_owned());
        };
        consider(PC, t("Computer"), pc.map(|(n, ac)| (Charge::Percent(n), ac)));
        for entry in entries {
            let d = &entry.device;
            let reading = Charge::from_device(d)
                .filter(|_| !d.asleep)
                .map(|level| (level, d.charging));
            consider(&d.id, &d.name, reading);
        }
        self.warned.retain(|id| retain.contains(id));
        self.low.sort_by_key(|(_, _, level)| *level);
    }

    fn take(&mut self) -> Option<String> {
        let (id, name, level) = self.low.first()?;
        let text = match level {
            Charge::Percent(n) => format!("{} · {n}% · {name}", t("Low battery")),
            band => format!("{} · {name}", band.label()),
        };
        self.warned.insert(id.clone());
        self.low.remove(0);
        Some(text)
    }
}

fn threshold(ctx: &Context) -> u8 {
    ctx.settings["system_battery_limit"]
        .as_u64()
        .unwrap_or(20)
        .clamp(5, 50) as u8
}
fn laptop() -> Option<(u8, bool)> {
    let mut power = SYSTEM_POWER_STATUS::default();
    unsafe {
        GetSystemPowerStatus(&mut power).ok()?;
    }
    computer_status(&power)
}

fn computer_status(power: &SYSTEM_POWER_STATUS) -> Option<(u8, bool)> {
    if power.BatteryFlag & 128 != 0 || power.BatteryLifePercent > 100 || power.ACLineStatus > 1 {
        return None;
    }
    Some((power.BatteryLifePercent, power.ACLineStatus == 1))
}

enum AudioCommand {
    Read,
    Switch(String, super::writes::Gate),
    Level(f32, super::writes::Gate),
}
struct AudioResult {
    outputs: Vec<sysctl::AudioOut>,
    volume: Option<f32>,
    failed: bool,
}

#[derive(Default)]
pub(super) struct Devices {
    ble: super::battery::Probe,
    subscribed: bool,
    current: Vec<Entry>,
    generation: u64,
    pc: Option<(u8, bool)>,
    next_id: u32,
    outputs: Vec<(u32, sysctl::AudioOut)>,
    volume: Option<f32>,
    pending: Option<(Receiver<AudioResult>, Arc<AtomicBool>)>,
    due: Option<Instant>,
    alerts: Alerts,
    history: history::History,
    choosing: bool,
    was_open: bool,
}

impl Devices {
    /// 只使用已授权的本机读数，不将外设低电量或一次性横幅当作持续的系统状态。
    pub(super) fn computer_low(&self, ctx: &Context) -> bool {
        ctx.on("devices")
            && ctx.on("system_battery_alerts")
            && self.pc.is_some_and(|(level, plugged)| !plugged && level <= threshold(ctx))
            && flags(&ctx.settings[CHOICES], PC) & MUTED == 0
    }

    pub fn battery_banner(&mut self) -> Option<String> {
        self.alerts.take()
    }

    pub fn back(&mut self) -> Option<Vec<Effect>> {
        std::mem::take(&mut self.choosing).then(|| vec![Effect::PopScroll, Effect::Refresh])
    }

    pub fn leaving(&mut self) {
        self.choosing = false;
    }

    fn next_control(&mut self) -> u32 {
        self.next_id = self.next_id.wrapping_add(1).max(256);
        self.next_id
    }

    fn update_devices(&mut self, items: Vec<wireless::Device>) {
        let previous = std::mem::take(&mut self.current);
        let mut seen = HashSet::new();
        for device in items {
            if device.id.is_empty() || !seen.insert(device.id.clone()) {
                continue;
            }
            let (display, alert) = previous
                .iter()
                .find(|old| old.device.id == device.id)
                .map(|old| (old.display, old.alert))
                .unwrap_or_else(|| (self.next_control(), self.next_control()));
            self.current.push(Entry {
                device,
                display,
                alert,
            });
        }
    }

    pub fn stop(&mut self) {
        if self.subscribed {
            wireless::want_island(false);
        }
        if let Some((_, stop)) = self.pending.take() {
            stop.store(true, Ordering::Release);
        }
        *self = Self {
            next_id: self.next_id,
            ..Self::default()
        };
    }

    fn audio(&mut self, ctx: &Context, request: AudioCommand) -> Vec<Effect> {
        if self.pending.is_some() {
            return vec![];
        }
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let host = ctx.host;
        let job = std::thread::Builder::new()
            .name("island-audio".into())
            .spawn(move || {
                let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
                if !cancel.load(Ordering::Acquire) {
                    let failed = match request {
                        AudioCommand::Read => false,
                        AudioCommand::Switch(id, gate) => !gate.acquire(host).is_some_and(|_permit| {
                            !cancel.load(Ordering::Acquire) && sysctl::set_audio_output(&id)
                        }),
                        AudioCommand::Level(delta, gate) => {
                            if let Some(value) = sysctl::volume() {
                                !gate.acquire(host).is_some_and(|_permit| {
                                    if cancel.load(Ordering::Acquire) {
                                        return false;
                                    }
                                    sysctl::set_volume((value + delta).clamp(0., 1.));
                                    true
                                })
                            } else {
                                true
                            }
                        }
                    };
                    let result = AudioResult {
                        outputs: sysctl::audio_outputs(),
                        volume: sysctl::volume(),
                        failed,
                    };
                    if tx.send(result).is_ok() {
                        wake(host);
                    }
                }
                if initialized {
                    unsafe {
                        CoUninitialize();
                    }
                }
            });
        if job.is_err() {
            return vec![Effect::Toast(t("Audio controls unavailable").into())];
        }
        self.pending = Some((rx, stop));
        self.due = Some(Instant::now() + Duration::from_secs(10));
        vec![Effect::Refresh]
    }

    pub fn poll(&mut self, ctx: &Context, changed: bool) -> Vec<Effect> {
        if !ctx.on("devices") {
            if self.subscribed {
                self.stop();
            }
            return Vec::new();
        }
        let initial = !self.subscribed;
        if initial {
            self.subscribed = true;
            wireless::want_island(true);
        }
        if initial || changed {
            wireless::refresh_island();
            self.due = None;
        }
        let mut effects = Vec::new();
        let open = ctx.page == Some(Page::Devices);
        let ble_changed = self.ble.poll(ctx, changed);
        let (mut items, gen) = wireless::devices();
        let computer = laptop();
        if initial || ble_changed || gen != self.generation || self.pc != computer {
            self.ble.merge(&mut items);
            self.update_devices(items);
            self.generation = gen;
            self.pc = computer;
            if open {
                effects.push(Effect::Refresh);
            }
        }
        if self.history.poll(ctx, self.pc) && open {
            effects.push(Effect::Refresh);
        }
        self.alerts.update(ctx, self.pc, &self.current);
        if let Some((rx, _)) = &self.pending {
            match rx.try_recv() {
                Ok(audio) => {
                    self.pending = None;
                    let previous = std::mem::take(&mut self.outputs);
                    for endpoint in audio.outputs {
                        let id = previous
                            .iter()
                            .find(|(_, old)| old.id == endpoint.id)
                            .map(|pair| pair.0)
                            .unwrap_or_else(|| self.next_control());
                        self.outputs.push((id, endpoint));
                    }
                    self.volume = audio.volume;
                    if audio.failed {
                        effects.push(Effect::Toast(t("Audio controls unavailable").into()));
                    }
                    if open {
                        effects.push(Effect::Refresh);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if open && (!self.was_open || self.due.is_none_or(|v| Instant::now() >= v)) && self.pending.is_none()
        {
            effects.extend(self.audio(ctx, AudioCommand::Read));
        }
        self.was_open = open;
        effects
    }

    fn choices(&self, ctx: &Context) -> Vec<Row> {
        let choices = &ctx.settings[CHOICES];
        let alerts = ctx.on("system_battery_alerts");
        let mut rows = vec![Row::heading(t("Choose devices"))];
        if !alerts {
            rows.push(Row::text(t(
                "Enable low battery reminders to choose which devices can alert you.",
            )));
        }
        if self.pc.is_some() && alerts {
            rows.push(Row::toggle(
                PC_ALERT,
                format!("{} · {}", t("Remind me"), t("Computer")),
                flags(choices, PC) & MUTED == 0,
            ));
        }
        if self.current.is_empty() {
            rows.push(Row::text(t("No wireless battery data yet")));
        }
        for entry in &self.current {
            let d = &entry.device;
            let mode = flags(choices, &d.id);
            rows.push(Row::toggle(
                entry.display,
                format!("{} · {}", t("Show battery"), d.name),
                mode & HIDDEN == 0,
            ));
            if alerts {
                rows.push(Row::toggle(
                    entry.alert,
                    format!("{} · {}", t("Remind me"), d.name),
                    mode & MUTED == 0,
                ));
            }
        }
        rows.push(Row::buttons([(DONE, t("Back")), (RESET, t("Reset choices"))]));
        rows
    }

    pub fn rows(&self, ctx: &Context) -> Vec<Row> {
        let mut rows = vec![Row::toggle(
            ENABLE,
            t("Read device battery levels"),
            ctx.on("devices"),
        )];
        if !ctx.on("devices") {
            rows.push(Row::text(t(
                "Enable to read connected devices and choose an audio output.",
            )));
            return rows;
        }
        if self.choosing {
            return self.choices(ctx);
        }
        rows.push(Row::toggle(
            LOW,
            t("Low battery reminders"),
            ctx.on("system_battery_alerts"),
        ));
        if ctx.on("system_battery_alerts") {
            rows.push(Row::item(
                LIMIT,
                t("Notify below"),
                format!("{}%", threshold(ctx)),
            ));
        }
        rows.push(Row::toggle(
            BLE,
            t("Use the standard Bluetooth LE battery service"),
            ctx.on("system_ble_battery"),
        ));
        if ctx.on("system_ble_battery") {
            if self.ble.pending() {
                rows.push(Row::text(t("Checking connected BLE devices…")));
            } else if self.ble.failed() {
                rows.push(Row::text(t("No BLE levels available. Refresh to check access.")));
            }
        }
        rows.push(Row::heading(t("Batteries")));
        if let Some((level, powered)) = self.pc {
            rows.push(Row::Progress {
                title: format!("{}{}  {level}%", t("Computer"), if powered { " ⚡" } else { "" }),
                fraction: level as f32 / 100.,
            });
        }
        let record = ctx.on(history::PREF);
        rows.push(Row::toggle(
            HISTORY,
            t("Keep 24 hours of computer battery history"),
            record,
        ));
        self.history.rows(record, &mut rows);
        let choices = &ctx.settings[CHOICES];
        let visible: Vec<_> = self
            .current
            .iter()
            .map(|entry| &entry.device)
            .filter(|d| flags(choices, &d.id) & HIDDEN == 0)
            .collect();
        rows.push(Row::item(
            CHOOSE,
            t("Choose devices"),
            format!("{} / {}", visible.len(), self.current.len()),
        ));
        if self.current.is_empty() {
            rows.push(Row::text(t("No wireless battery data yet")));
        }
        for d in visible {
            match Charge::from_device(d) {
                Some(Charge::Percent(n)) if !d.asleep => rows.push(Row::Progress {
                    title: format!("{}    {}", d.name, d.status()),
                    fraction: n as f32 / 100.,
                }),
                Some(Charge::Percent(_)) => rows.push(Row::text(format!("{}    {}", d.name, d.status()))),
                Some(band) => rows.push(Row::text(format!("{}    {}", d.name, band.label()))),
                None => rows.push(Row::text(format!(
                    "{}    {}",
                    d.name,
                    t(if d.asleep { "asleep" } else { "Connected" })
                ))),
            }
        }
        rows.push(Row::buttons([
            (REFRESH, t("Refresh")),
            (SOUND, t("Sound settings")),
        ]));
        rows.push(Row::heading(t("Audio output")));
        if let Some(level) = self.volume {
            rows.push(Row::Progress {
                title: format!("{}  {:.0}%", t("Volume"), level * 100.),
                fraction: level,
            });
            rows.push(Row::buttons([(DOWN, "− 5%"), (UP, "+ 5%")]));
        }
        if self.outputs.is_empty() {
            rows.push(Row::text(t(if self.pending.is_some() {
                "Working…"
            } else {
                "No audio outputs found"
            })));
        }
        for (id, out) in &self.outputs {
            rows.push(Row::item(
                *id,
                &out.name,
                t(if out.default {
                    "Current output"
                } else {
                    "Use this output"
                }),
            ));
        }
        rows
    }

    pub fn act(&mut self, ctx: &Context, action: Action, gate: &super::writes::Gate) -> Vec<Effect> {
        if ctx.on("devices") {
            match action {
                Action::Confirmed(HISTORY) if ctx.on(history::PREF) && !self.choosing => {
                    return vec![Effect::Set(history::PREF.into(), json!(false))];
                }
                Action::Confirmed(RESET) if self.choosing => {
                    return vec![Effect::Set(CHOICES.into(), Value::Null)];
                }
                _ => {}
            }
        }
        let Action::Click(id) = action else {
            return Vec::new();
        };
        if id == ENABLE {
            return vec![if ctx.on("devices") {
                Effect::Set("devices".into(), json!(false))
            } else {
                Effect::Open(Page::Permissions)
            }];
        }
        if !ctx.on("devices") {
            return vec![];
        }
        if self.choosing {
            match id {
                DONE => return self.back().unwrap_or_default(),
                RESET => {
                    return vec![Effect::Confirm(
                        RESET,
                        t("Reset all device display and reminder choices?").into(),
                    )]
                }
                _ => {}
            }
            let alerts = ctx.on("system_battery_alerts");
            let target = if id == PC_ALERT && self.pc.is_some() && alerts {
                Some((PC, MUTED))
            } else {
                self.current.iter().find_map(|entry| {
                    let key = entry.device.id.as_str();
                    if id == entry.display {
                        Some((key, HIDDEN))
                    } else if id == entry.alert && alerts {
                        Some((key, MUTED))
                    } else {
                        None
                    }
                })
            };
            let Some((key, flag)) = target else { return vec![] };
            return match toggle(&ctx.settings[CHOICES], key, flag) {
                Some(v) => vec![Effect::Set(CHOICES.into(), v)],
                None => vec![Effect::Toast(t("Could not save device choices").into())],
            };
        }
        match id {
            CHOOSE => {
                self.choosing = true;
                vec![Effect::PushScroll, Effect::Refresh]
            }
            HISTORY if ctx.on(history::PREF) => vec![Effect::Confirm(
                HISTORY,
                t("Stop recording and clear computer battery history?").into(),
            )],
            HISTORY => vec![Effect::Set(history::PREF.into(), json!(true))],
            BLE => {
                if !ctx.on("system_ble_battery") {
                    self.ble.manual();
                }
                vec![Effect::Set(
                    "system_ble_battery".into(),
                    json!(!ctx.on("system_ble_battery")),
                )]
            }
            LOW => vec![Effect::Set(
                "system_battery_alerts".into(),
                json!(!ctx.on("system_battery_alerts")),
            )],
            LIMIT => {
                let current = threshold(ctx);
                let next = [10, 15, 20, 25, 30, 40, 50]
                    .into_iter()
                    .find(|&i| i > current)
                    .unwrap_or(5);
                vec![Effect::Set("system_battery_limit".into(), json!(next))]
            }
            REFRESH => {
                self.history.retry(ctx.host);
                if ctx.on("system_ble_battery") {
                    self.ble.manual();
                }
                wireless::refresh_island();
                self.audio(ctx, AudioCommand::Read)
            }
            DOWN | UP => self.audio(
                ctx,
                AudioCommand::Level(if id == DOWN { -0.05 } else { 0.05 }, gate.clone()),
            ),
            SOUND => {
                crate::shell::launch("ms-settings:sound");
                vec![Effect::Close]
            }
            _ => {
                let Some((_, output)) = self.outputs.iter().find(|(code, _)| *code == id) else {
                    return vec![];
                };
                self.audio(ctx, AudioCommand::Switch(output.id.clone(), gate.clone()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Value {
        json!({
            "devices": true, "system_battery_alerts": true, "system_battery_limit": 20,
            "system_battery_choices": {"key":"000102030405060708090a0b0c0d0e0f", "devices":{}}
        })
    }

    fn context(settings: &Value) -> Context<'_> {
        Context {
            host: 0,
            window: 0,
            foreground: 0,
            page: Some(Page::Devices),
            settings,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
        }
    }

    #[test]
    fn capsule_low_battery_requires_a_confirmed_unplugged_reading_and_permission() {
        let mut prefs = settings();
        let mut devices = Devices::default();
        assert!(!devices.computer_low(&context(&prefs)));
        devices.pc = Some((20, false));
        assert!(devices.computer_low(&context(&prefs)));
        devices.pc = Some((21, false));
        assert!(!devices.computer_low(&context(&prefs)));
        devices.pc = Some((8, true));
        assert!(!devices.computer_low(&context(&prefs)));
        devices.pc = Some((8, false));
        prefs["system_battery_alerts"] = json!(false);
        assert!(!devices.computer_low(&context(&prefs)));
        prefs["system_battery_alerts"] = json!(true);
        prefs[CHOICES] = toggle(&prefs[CHOICES], PC, MUTED).unwrap();
        assert!(!devices.computer_low(&context(&prefs)));
    }

    fn device(id: &str, level: u8) -> wireless::Device {
        wireless::Device {
            id: id.into(),
            name: format!("Test {id}"),
            kind: wireless::Kind::Other,
            level,
            charging: false,
            asleep: false,
            known: true,
        }
    }

    #[test]
    fn history_needs_explicit_consent_and_clearing_requires_confirmation() {
        let mut options = settings();
        let mut devices = Devices::default();
        let gate = super::super::writes::Gate::default();
        assert!(!devices.history.poll(&context(&options), Some((70, true))));
        assert!(!devices
            .rows(&context(&options))
            .iter()
            .any(|row| matches!(row, Row::BatteryHistory(_))));
        assert!(matches!(
            devices.act(&context(&options), Action::Click(HISTORY), &gate).as_slice(),
            [Effect::Set(k, Value::Bool(true))] if k == history::PREF
        ));
        options[history::PREF] = json!(true);
        assert!(matches!(
            devices
                .act(&context(&options), Action::Click(HISTORY), &gate)
                .as_slice(),
            [Effect::Confirm(HISTORY, _)]
        ));
        assert!(matches!(
            devices.act(&context(&options), Action::Confirmed(HISTORY), &gate).as_slice(),
            [Effect::Set(k, Value::Bool(false))] if k == history::PREF
        ));
        options["devices"] = json!(false);
        assert!(devices
            .act(&context(&options), Action::Confirmed(HISTORY), &gate)
            .is_empty());
    }

    #[test]
    fn choices_are_local_opaque_and_independent_of_display_names_and_order() {
        let mut options = settings();
        let id = "bt:000000000001";
        let hidden = toggle(&options[CHOICES], id, HIDDEN).unwrap();
        assert!(!hidden.to_string().contains(id));
        assert_eq!(flags(&hidden, id), HIDDEN);
        assert_eq!(flags(&hidden, "bt:000000000002"), 0);
        assert_ne!(anonymous("A", id), anonymous("B", id));
        let both = toggle(&hidden, id, MUTED).unwrap();
        assert_eq!(flags(&both, id), HIDDEN | MUTED);
        options[CHOICES] = toggle(&both, id, HIDDEN).unwrap();
        let mut devices = Devices::default();
        let mut sample = device(id, 15);
        devices.update_devices(vec![sample.clone(), device("B", 99)]);
        let original = devices.current[0].alert;
        sample.name = "Test".into();
        devices.update_devices(vec![device("B", 99), sample.clone(), sample]);
        assert_eq!(devices.current.len(), 2);
        assert_eq!(devices.current[1].alert, original);
        devices.choosing = true;
        let rows = devices.rows(&context(&options));
        assert!(rows
            .iter()
            .any(|row| matches!(row, Row::Toggle{id,on:false,..} if *id==original)));
        devices.update_devices(vec![device("C", 4)]);
        assert!(devices
            .act(&context(&options), Action::Click(original), &Default::default())
            .is_empty());
        assert!(matches!(
            devices.back().unwrap().as_slice(),
            [Effect::PopScroll, Effect::Refresh]
        ));
        assert!(devices.back().is_none());
    }

    #[test]
    fn blocked_banners_do_not_mark_a_warning_until_the_host_takes_it() {
        let options = settings();
        let mut ctx = context(&options);
        let mut devices = Devices::default();
        devices.update_devices(vec![device("A", 9), device("B", 10)]);
        ctx.visible = false;
        ctx.quiet = true;
        devices.alerts.update(&ctx, Some((18, false)), &devices.current);
        // During quiet mode, then a higher priority approval, no text slot
        // was assigned. A recharged device must also leave the pending list.
        ctx.visible = true;
        ctx.quiet = false;
        devices.update_devices(vec![device("A", 95), device("B", 7)]);
        devices.alerts.update(&ctx, Some((18, false)), &devices.current);
        assert!(devices.alerts.warned.is_empty());
        assert!(devices.battery_banner().unwrap().contains("7%"));
        assert_eq!(devices.alerts.warned.len(), 1);
        devices.alerts.update(&ctx, Some((16, false)), &devices.current);
        assert!(devices.battery_banner().unwrap().contains("16%"));
        assert!(devices.battery_banner().is_none());
        devices.current[1].device.asleep = true;
        devices.alerts.update(&ctx, None, &devices.current);
        devices.current[1].device.asleep = false;
        devices.alerts.update(&ctx, Some((16, false)), &devices.current);
        assert!(devices.battery_banner().is_none());
        devices.alerts.update(&ctx, Some((16, true)), &devices.current);
        devices.alerts.update(&ctx, Some((16, false)), &devices.current);
        assert!(devices.battery_banner().unwrap().contains("16%"));
    }

    #[test]
    fn muted_missing_asleep_charging_and_invalid_readings_cannot_alert() {
        let mut options = settings();
        options[CHOICES] = toggle(&options[CHOICES], "A", MUTED).unwrap();
        let mut devices = Devices::default();
        let mut missing = device("B", 0);
        missing.known = false;
        let mut asleep = device("C", 0);
        asleep.asleep = true;
        let mut charging = device("D", 15);
        charging.charging = true;
        devices.update_devices(vec![device("A", 5), missing, asleep, charging, device("E", 255)]);
        devices
            .alerts
            .update(&context(&options), Some((1, true)), &devices.current);
        assert!(devices.battery_banner().is_none());
        devices
            .alerts
            .update(&context(&options), Some((20, false)), &devices.current);
        options["system_battery_alerts"] = json!(false);
        devices
            .alerts
            .update(&context(&options), Some((20, false)), &devices.current);
        assert!(devices.battery_banner().is_none());
    }

    #[test]
    fn unavailable_ac_status_and_missing_batteries_are_not_recorded_as_discharging() {
        let mut status = SYSTEM_POWER_STATUS {
            BatteryLifePercent: 0,
            ACLineStatus: 0,
            ..Default::default()
        };
        assert_eq!(computer_status(&status), Some((0, false)));
        status.ACLineStatus = 1;
        assert_eq!(computer_status(&status), Some((0, true)));
        status.ACLineStatus = 255;
        assert_eq!(computer_status(&status), None);
        status.ACLineStatus = 0;
        status.BatteryFlag = 128;
        assert_eq!(computer_status(&status), None);
        status.BatteryFlag = 0;
        status.BatteryLifePercent = 255;
        assert_eq!(computer_status(&status), None);
    }

    #[test]
    fn xinput_bands_never_become_fake_percentages() {
        let options = settings();
        let mut devices = Devices::default();
        for (value, expected, low) in [
            (5, Charge::Empty, true),
            (30, Charge::Low, true),
            (65, Charge::Medium, false),
            (100, Charge::Full, false),
        ] {
            let pad = device("xinput:0", value);
            assert_eq!(Charge::from_device(&pad), Some(expected));
            devices.update_devices(vec![pad]);
            devices.alerts = Alerts::default();
            devices.alerts.update(&context(&options), None, &devices.current);
            let banner = devices.battery_banner();
            assert_eq!(banner.is_some(), low);
            assert!(banner.is_none_or(|s| !s.contains('%')));
            let rows = devices.rows(&context(&options));
            assert!(rows.iter().any(
                |row| matches!(row, Row::Text(label) if label.contains("xinput:0") && !label.contains('%'))
            ));
        }
        assert_eq!(Charge::from_device(&device("xinput:0", 19)), None);
        assert_eq!(Charge::from_device(&device("BT", 30)), Some(Charge::Percent(30)));
    }
}
