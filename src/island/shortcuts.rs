//! 全局快捷键仅在用户指定后注册。变更先试新键，冲突时原键继续生效。
use super::api::Page;
use super::settings::{hotkey_enabled, HOTKEYS};
use serde_json::Value;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
    MOD_WIN,
};

const FIRST: i32 = 0x5980;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    modifiers: u32,
    code: u32,
}

fn parse(value: &str) -> Option<Key> {
    let name = value.trim().to_ascii_uppercase();
    let mut parts = name.split('+').map(str::trim);
    let final_key = parts.next_back()?;
    let code = match final_key {
        "SPACE" => 32,
        number if number.starts_with('F') && number.len() > 1 => {
            let n = number[1..].parse::<u32>().ok()?;
            if !(1..=12).contains(&n) {
                return None;
            }
            0x6f + n
        }
        s if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() => s.as_bytes()[0] as u32,
        _ => return None,
    };
    let mut modifiers = 0;
    for part in parts {
        let modifier = match part {
            "CTRL" | "CONTROL" => MOD_CONTROL.0,
            "SHIFT" => MOD_SHIFT.0,
            "WIN" | "WINDOWS" => MOD_WIN.0,
            "ALT" => MOD_ALT.0,
            _ => return None,
        };
        if modifiers & modifier != 0 {
            return None;
        }
        modifiers |= modifier;
    }
    if modifiers == 0 || modifiers == MOD_SHIFT.0 {
        return None;
    }
    Some(Key { modifiers, code })
}

fn register(id: i32, key: Key) -> bool {
    unsafe {
        RegisterHotKey(
            HWND::default(),
            id,
            HOT_KEY_MODIFIERS(key.modifiers | MOD_NOREPEAT.0),
            key.code,
        )
        .is_ok()
    }
}

fn unregister(id: i32) {
    unsafe {
        let _ = UnregisterHotKey(HWND::default(), id);
    }
}

#[derive(Default)]
pub struct Shortcuts {
    active: Vec<(usize, i32, Key)>,
}

impl Shortcuts {
    pub(super) fn count(&self) -> usize {
        self.active.len()
    }

    pub fn trigger(&self, id: i32, packed: u32) -> Option<(&'static str, Page)> {
        let (index, _, key) = self.active.iter().find(|(_, token, _)| *token == id)?;
        // 窗口消息排队期间用户可能重新绑定了同一个命令。
        if key.code != packed >> 16 || key.modifiers != (packed & 0xffff) & !MOD_NOREPEAT.0 {
            return None;
        }
        Some(HOTKEYS[*index])
    }

    /// 一次注册所有变更。任何一项失败时，仅撤销本轮申请的快捷键。
    pub fn apply(&mut self, options: &Value, enabled: bool) -> bool {
        self.apply_with(options, enabled, register, unregister)
    }

    fn apply_with(
        &mut self,
        options: &Value,
        enabled: bool,
        mut register: impl FnMut(i32, Key) -> bool,
        mut unregister: impl FnMut(i32),
    ) -> bool {
        let mut next = Vec::new();
        let mut added = Vec::new();
        if enabled {
            for (i, (key, _)) in HOTKEYS.iter().enumerate() {
                if !hotkey_enabled(options, key) {
                    continue;
                }
                let Some(value) = options[*key].as_str().filter(|s| !s.trim().is_empty()) else {
                    continue;
                };
                let Some(binding) = parse(value) else {
                    for id in added {
                        unregister(id)
                    }
                    return false;
                };
                let old = self.active.iter().find(|(index, _, _)| *index == i);
                if let Some(previous) = old.filter(|(_, _, k)| *k == binding) {
                    next.push(*previous);
                    continue;
                }
                let a = FIRST + i as i32 * 2;
                let id = if old.is_some_and(|(_, id, _)| *id == a) {
                    a + 1
                } else {
                    a
                };
                if !register(id, binding) {
                    for id in added {
                        unregister(id)
                    }
                    return false;
                }
                added.push(id);
                next.push((i, id, binding));
            }
        }
        for &entry in &self.active {
            if !next.contains(&entry) {
                unregister(entry.1)
            }
        }
        self.active = next;
        true
    }

    pub fn stop(&mut self) {
        for (_, id, _) in self.active.drain(..) {
            unregister(id);
        }
    }
}

pub fn handles(id: usize) -> bool {
    (FIRST as usize..FIRST as usize + HOTKEYS.len() * 2).contains(&id)
}
pub fn valid(text: &str) -> bool {
    text.trim().is_empty() || parse(text).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bindings_never_reserve_plain_typing_keys() {
        for bad in [
            "V",
            "Shift+V",
            "CTRL+ctrl+V",
            "Win+F13",
            "Ctrl+",
            "Alt+Enter",
            "ctrl + 上",
        ] {
            assert!(!valid(bad), "{bad}");
        }
        assert_eq!(
            parse(" ctrl + alt + y "),
            Some(Key {
                modifiers: MOD_ALT.0 | MOD_CONTROL.0,
                code: 89
            })
        );
        assert_eq!(parse("win+F12").unwrap().code, 123);
        assert!(valid(""));
    }
    #[test]
    fn turning_off_music_releases_transport_keys_but_keeps_the_music_page_binding() {
        let mut options = serde_json::json!({"music":true,"key_main":"Ctrl+O","key_music":"Alt+M",
            "key_previous":"Ctrl+Q","key_play":"Ctrl+P","key_next":"Ctrl+N"});
        let mut keys = Shortcuts::default();
        assert!(keys.apply_with(&options, true, |_, _| true, |_| panic!("no previous keys")));
        let original = keys.active.clone();
        assert_eq!(original.len(), 5);
        options["music"] = false.into();
        let mut released = Vec::new();
        assert!(keys.apply_with(
            &options,
            true,
            |_, _| panic!("only releases expected"),
            |id| released.push(id)
        ));
        assert_eq!(keys.active, original[..2]);
        assert_eq!(
            released,
            original[2..].iter().map(|entry| entry.1).collect::<Vec<_>>()
        );
        let packed = |key: Key| (key.code << 16) | key.modifiers;
        for &(_, id, key) in &original[2..] {
            assert_eq!(keys.trigger(id, packed(key)), None);
        }
        assert_eq!(
            keys.trigger(original[1].1, packed(original[1].2)),
            Some(("key_music", Page::Music))
        );
        options["music"] = true.into();
        assert!(keys.apply_with(&options, true, |_, _| true, |_| panic!("existing keys must stay")));
        assert_eq!(keys.active, original);
    }

    #[test]
    fn failed_music_reactivation_rolls_back_new_registrations_without_touching_old_keys() {
        let mut options = serde_json::json!({"music":false,"key_main":"Alt+O","key_music":"Alt+M",
            "key_previous":"Alt+Q","key_play":"Alt+P","key_next":"Alt+N"});
        let mut keys = Shortcuts::default();
        assert!(keys.apply_with(&options, true, |_, _| true, |_| panic!("no previous keys")));
        let old = keys.active.clone();
        options["music"] = true.into();
        let mut added = Vec::new();
        let mut removed = Vec::new();
        assert!(!keys.apply_with(
            &options,
            true,
            |id, key| {
                if key == parse("Alt+P").unwrap() {
                    return false;
                }
                added.push(id);
                true
            },
            |id| removed.push(id)
        ));
        assert_eq!(added.len(), 1);
        assert_eq!(added, removed);
        assert_eq!(keys.active, old);
        // 释放冲突的按键后，可用同一配置重新启用。
        assert!(keys.apply_with(&options, true, |_, _| true, |_| panic!("existing keys must stay")));
        assert_eq!(keys.count(), 5);
    }

    #[test]
    fn stale_or_unrelated_wm_hotkey_is_ignored() {
        let keys = Shortcuts {
            active: vec![(0, FIRST, parse("ctrl+shift+J").unwrap())],
        };
        let w = ((b'J' as u32) << 16) | MOD_SHIFT.0 | MOD_CONTROL.0;
        assert_eq!(keys.trigger(FIRST, w), Some(("key_main", Page::Home)));
        assert_eq!(keys.trigger(FIRST, w ^ 1), None);
        assert_eq!(keys.trigger(FIRST, w + (1 << 16)), None);
        assert!(!handles(3));
    }
}
