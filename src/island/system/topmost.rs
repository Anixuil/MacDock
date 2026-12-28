//! Pins and their border changes belong only to the original, marked window.
mod border;
mod native;
mod text;

use super::super::{
    api::{Action, Context, Effect, Row},
    settings,
    theme::Palette,
};
use crate::i18n::t;
use border::Border;
use native::Target;
use serde_json::{json, Value};
use std::hash::{DefaultHasher, Hash, Hasher};
use windows::Win32::{System::Diagnostics::Debug::MessageBeep, UI::WindowsAndMessaging::MB_ICONINFORMATION};

pub(crate) use text::translation;

const UNPIN_ALL: u32 = 2;
const BORDER: u32 = 3;
const SOUND: u32 = 4;
const PIN: u32 = 1 << 30;
const EXCLUDE: u32 = 2 << 30;
const ALLOW: u32 = 3 << 30;
const BORDER_KEY: &str = "system_pin_border";
const SOUND_KEY: &str = "system_pin_sound";
const EXCLUSIONS: &str = "system_pin_excluded";
const MAX_APPS: usize = 128;

fn app_name(leaf: &str) -> Option<String> {
    let name = leaf.trim().to_lowercase();
    if matches!(name.as_str(), "" | "." | "..")
        || name.encode_utf16().count() > 255
        || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
    {
        return None;
    }
    Some(name)
}

fn exclusions(settings: &Value) -> Vec<String> {
    let mut names = Vec::new();
    for leaf in settings[EXCLUSIONS]
        .as_array()
        .into_iter()
        .flatten()
        .take(MAX_APPS)
    {
        if let Some(name) = leaf.as_str().and_then(app_name) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

// Bind actions to the displayed target instead of a list index or the next foreground application.
fn button(kind: u32, target: impl Hash) -> u32 {
    let mut key = DefaultHasher::new();
    target.hash(&mut key);
    kind | ((key.finish() as u32) & (PIN - 1))
}

fn exclude(mut apps: Vec<String>, app: &str, confirmed: bool) -> Vec<Effect> {
    let Some(app) = app_name(app) else { return vec![] };
    if apps.contains(&app) {
        return vec![];
    }
    if apps.len() >= MAX_APPS {
        return notice("Remove an excluded app before adding another.");
    }
    if !confirmed {
        return vec![Effect::Confirm(
            button(EXCLUDE, &app),
            format!(
                "{}\n\n{}",
                app,
                t("Exclude this app and remove its WinDock pins?")
            ),
        )];
    }
    apps.push(app);
    vec![Effect::Set(EXCLUSIONS.into(), json!(apps))]
}

fn allow(mut apps: Vec<String>, id: u32) -> Vec<Effect> {
    let mut matches = apps
        .iter()
        .enumerate()
        .filter(|(_, name)| button(ALLOW, name) == id);
    let Some((index, _)) = matches.next() else {
        return vec![];
    };
    if matches.next().is_some() {
        return vec![];
    }
    apps.remove(index);
    vec![Effect::Set(EXCLUSIONS.into(), json!(apps))]
}

fn tint(ctx: &Context) -> Option<u32> {
    ctx.on(BORDER_KEY).then(|| {
        let palette = Palette::from_options(ctx.settings);
        let [r, g, b] = if palette.contrast {
            let (r, g, b, _) = palette.accent;
            [r, g, b]
        } else {
            settings::tint(ctx.settings)
        };
        u32::from_le_bytes([r, g, b, 0])
    })
}

fn notice(text: &str) -> Vec<Effect> {
    vec![Effect::Toast(t(text).into())]
}

fn audible(ctx: &Context, changed: bool) -> bool {
    changed && ctx.on(SOUND_KEY) && !ctx.quiet
}

fn feedback(ctx: &Context, changed: bool) {
    if audible(ctx, changed) {
        unsafe {
            let _ = MessageBeep(MB_ICONINFORMATION);
        }
    }
}

struct Pin {
    target: Target,
    id: u32,
    token: usize,
    border: Border,
    exclusion_seen: bool,
    released: bool,
}

impl Pin {
    fn unpin(&mut self, asynchronous: bool) -> bool {
        if self.released || !self.target.owned(self.token) {
            return false;
        }
        if self.target.apply(self.token, false, asynchronous) {
            self.released = true;
            return true;
        }
        false
    }

    fn sync(&mut self, color: Option<u32>) -> bool {
        let target = &self.target;
        let token = self.token;
        if !target.owned(token) {
            return false;
        }
        match target.active() {
            Some(false) => self.released = true,
            None if !self.released && color.is_some() => return true,
            _ => {}
        }
        let tint = color.filter(|_| !self.released);
        let painted = self.border.painted().is_some();
        self.border.sync(
            tint,
            tint.is_some() && target.visible(true),
            || target.border(token, painted),
            |color| target.set_border(token, color),
        );
        // Keep the marker only as long as it is needed for a safe restore. A failed border
        // cleanup never authorizes changing the window's topmost state again.
        if self.released && self.border.painted().is_none() {
            target.detach(token);
            return false;
        }
        true
    }
}

impl Drop for Pin {
    fn drop(&mut self) {
        // Normally sync() already detached us. At final destruction, a failed DWM call
        // must not leave a stale property that prevents the next WinDock instance pinning.
        if self.target.owned(self.token) {
            self.unpin(true);
            self.sync(None);
            self.target.detach(self.token);
        }
    }
}

#[derive(Default)]
pub(super) struct Pins {
    targets: Vec<Pin>,
    id: u32,
}

impl Pins {
    pub fn poll(&mut self, ctx: &Context) {
        if self.targets.is_empty() {
            return;
        }
        let blocked = exclusions(ctx.settings);
        let color = tint(ctx);
        self.targets.retain_mut(|pin| {
            // Only a successfully saved rule can remove an existing pin.
            let excluded = blocked.contains(&pin.target.app);
            if excluded && !pin.exclusion_seen && !pin.released && pin.target.owned(pin.token) {
                // Keep ownership until Windows reports that the asynchronous request took effect.
                pin.target.apply(pin.token, false, true);
            }
            pin.exclusion_seen = excluded;
            pin.sync(color.filter(|_| !excluded))
        });
    }

    pub fn restore(&mut self, exiting: bool) {
        self.targets.retain_mut(|pin| {
            // Don't wait for a foreign UI during shutdown. Normal disable also falls back
            // to a posted position change if the target stopped answering.
            if !pin.unpin(exiting) && !exiting {
                pin.unpin(true);
            }
            pin.sync(None)
        });
    }

    pub fn rows(&self, ctx: &Context) -> Vec<Row> {
        let current = Target::candidate(ctx.foreground);
        let excluded = exclusions(ctx.settings);
        let mut rows = Vec::new();
        if let Some(target) = &current {
            if excluded.contains(&target.app) {
                rows.push(Row::text(t("This app is excluded from pinning.")));
            } else if !self
                .targets
                .iter()
                .any(|pin| !pin.released && pin.target == *target)
            {
                match target.active() {
                    Some(true) => rows.push(Row::text(t(
                        "This window is already on top. WinDock will leave it unchanged.",
                    ))),
                    Some(false) if target.visible(false) => {
                        rows.push(Row::item(button(PIN, target), target.title(), t("Keep on top")))
                    }
                    Some(false) => rows.push(Row::text(t("Return to a visible window before pinning."))),
                    None => rows.push(Row::text(t("Window unavailable"))),
                }
            }
        } else {
            rows.push(Row::text(t("Focus an app window before using this tool.")));
        }
        if self.targets.iter().any(|pin| !pin.released) {
            rows.push(Row::heading(t("Pinned windows")));
            for pin in self.targets.iter().filter(|pin| !pin.released) {
                rows.push(Row::item(pin.id, pin.target.title(), t("Remove from top")));
                if pin.exclusion_seen {
                    rows.push(Row::text(t("Windows has not removed this pin yet. Try again.")));
                } else if let Some(reason) = pin.border.note() {
                    rows.push(Row::text(t(reason)));
                }
            }
            rows.push(Row::buttons([(UNPIN_ALL, t("Unpin all"))]));
        }
        if self.targets.iter().any(|pin| pin.released) {
            rows.push(Row::text(t("Could not restore the border. WinDock will retry.")));
        }
        rows.push(Row::toggle(
            BORDER,
            t("Highlight pinned window borders"),
            ctx.on(BORDER_KEY),
        ));
        rows.push(Row::toggle(
            SOUND,
            t("Play a sound when pinning or unpinning"),
            ctx.on(SOUND_KEY),
        ));
        rows.push(Row::heading(t("Excluded apps")));
        rows.push(Row::text(t(
            "Only the executable name is saved. Apps with the same name share this rule.",
        )));
        if let Some(target) = current.filter(|target| !excluded.contains(&target.app)) {
            rows.push(Row::item(
                button(EXCLUDE, &target.app),
                t("Exclude this app"),
                target.app,
            ));
        }
        for app in excluded {
            rows.push(Row::item(button(ALLOW, &app), app, t("Allow pinning")));
        }
        rows
    }

    fn remove(&mut self, ctx: &Context, id: u32) -> Vec<Effect> {
        let mut changed = false;
        let mut failed = false;
        for pin in self
            .targets
            .iter_mut()
            .filter(|pin| !pin.released && (id == UNPIN_ALL || pin.id == id))
        {
            if pin.unpin(false) {
                changed = true;
            } else {
                failed = true;
            }
        }
        self.poll(ctx);
        feedback(ctx, changed);
        if failed {
            notice("The window could not be changed")
        } else if changed {
            notice("Window unpinned")
        } else {
            notice("Window unavailable")
        }
    }

    pub fn act(&mut self, ctx: &Context, action: Action) -> Vec<Effect> {
        if !ctx.enabled {
            return vec![];
        }
        let (id, confirmed) = match action {
            Action::Click(id) => (id, false),
            Action::Confirmed(id) if id & ALLOW == EXCLUDE => (id, true),
            _ => return vec![],
        };
        if matches!(id, BORDER | SOUND) {
            let key = if id == BORDER { BORDER_KEY } else { SOUND_KEY };
            return vec![Effect::Set(key.into(), json!(!ctx.on(key)))];
        }
        let apps = exclusions(ctx.settings);
        if id & ALLOW == ALLOW {
            return allow(apps, id);
        }
        self.poll(ctx);
        if id < PIN && id != super::TOGGLE_TOPMOST {
            return self.remove(ctx, id);
        }
        let Some(target) = Target::candidate(ctx.foreground) else {
            return notice("Window unavailable");
        };
        if id == button(EXCLUDE, &target.app) {
            return exclude(apps, &target.app, confirmed);
        }
        if id != super::TOGGLE_TOPMOST && id != button(PIN, &target) {
            return notice("Window unavailable");
        }
        if apps.contains(&target.app) {
            return notice("This app is excluded from pinning.");
        }
        if let Some(pin) = self.targets.iter().find(|pin| pin.target == target) {
            if id == super::TOGGLE_TOPMOST && !pin.released {
                return self.remove(ctx, pin.id);
            }
            return notice("Window unavailable");
        }
        if target.active() == Some(true) {
            return notice("This window is already on top. WinDock will leave it unchanged.");
        }
        if !target.visible(false) {
            return notice("Return to a visible window before pinning.");
        }
        self.id = ((self.id + 1) % (PIN - 1)).max(100);
        let token = ((u64::from(std::process::id()) << 32) | u64::from(self.id)) as usize;
        if !target.pin(token) {
            return notice("The window could not be changed");
        }
        self.targets.push(Pin {
            target,
            id: self.id,
            token,
            border: Border::Off,
            exclusion_seen: false,
            released: false,
        });
        self.poll(ctx);
        if !self.targets.iter().any(|pin| pin.token == token && !pin.released) {
            return notice("The window could not be changed");
        }
        feedback(ctx, true);
        notice("Window pinned")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::island::api::Page;

    fn context(settings: &Value) -> Context<'_> {
        Context {
            host: 0,
            window: 0,
            page: Some(Page::Topmost),
            settings,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        }
    }

    #[test]
    fn exclusions_store_only_confirmed_file_names_and_ignore_stale_removals() {
        let files = json!({EXCLUSIONS:["Editor.exe","EDITOR.EXE","C:\\private\\viewer.exe",
            "../app","bad\nname","",null,"查看器.exe"]});
        let apps = exclusions(&files);
        assert_eq!(apps, ["editor.exe", "查看器.exe"]);
        assert!(matches!(exclude(apps.clone(),"Music.exe",false).as_slice(),
            [Effect::Confirm(id,_)] if *id==button(EXCLUDE,"music.exe")));
        assert!(exclude(apps.clone(), "C:\\private\\viewer.exe", true).is_empty());
        assert!(exclude(apps.clone(), "EDITOR.exe", true).is_empty());
        assert!(matches!(exclude(apps.clone(),"Music.exe",true).as_slice(),
            [Effect::Set(key,value)] if key==EXCLUSIONS && *value==json!(["editor.exe","查看器.exe","music.exe"])));
        assert!(allow(apps.clone(), button(ALLOW, "unknown.exe")).is_empty());
        assert!(matches!(allow(apps,button(ALLOW,"editor.exe")).as_slice(),
            [Effect::Set(_,value)] if *value==json!(["查看器.exe"])));
    }

    #[test]
    fn pin_feedback_requires_explicit_sound_a_successful_change_and_no_quiet_mode() {
        let prefs = json!({});
        let ctx = context(&prefs);
        assert!(!audible(&ctx, true));
        assert_eq!(tint(&ctx), None);
        let mut pins = Pins::default();
        // The controls produce preferences only. Never invoke a real sound or window in these tests.
        for (id, name) in [(SOUND, SOUND_KEY), (BORDER, BORDER_KEY)] {
            assert!(matches!(pins.act(&ctx,Action::Click(id)).as_slice(),
                [Effect::Set(key,value)] if key==name && value.as_bool()==Some(true)));
        }
        let sound = json!({SOUND_KEY:true});
        let mut ctx = context(&sound);
        assert!(!audible(&ctx, false));
        assert!(audible(&ctx, true));
        ctx.quiet = true;
        assert!(!audible(&ctx, true));
        ctx.quiet = false;
        ctx.enabled = false;
        assert!(!audible(&ctx, true));
        assert!(pins.act(&ctx, Action::Click(SOUND)).is_empty());
    }
}
