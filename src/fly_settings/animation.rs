//! 通用页的动画控制。预设直接生效，自定义数字保留在草稿中，确认后才发设置事件。
use super::{button, id_of, t, white, Cmd, Key, Settings, Ui, DROPDOWN_W, GENERAL, ID_PANE, PANES};
use crate::flyout::{Content, Spot};
use windows::Win32::Foundation::{HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VIRTUAL_KEY, VK_DELETE, VK_DOWN, VK_END, VK_HOME, VK_LEFT,
    VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};

const PRESETS: [u32; 8] = [0, 30, 60, 90, 120, 144, 165, 240];
const SAVE: u32 = 130;
const CANCEL: u32 = 131;
const MAX_DIGITS: usize = 10;

fn label(fps: u32) -> String {
    if fps == 0 { t("Match display").into() } else { format!("{fps} FPS") }
}

pub(super) fn options() -> Vec<String> {
    let mut options: Vec<_> = PRESETS.into_iter().map(label).collect();
    options.push(t("Custom frame rate…").to_owned());
    options
}

pub(super) fn selected_index(fps: u32) -> usize {
    PRESETS.iter().position(|&n| n == fps).unwrap_or(PRESETS.len())
}

/// 只响应自定义输入框的显式粘贴，最多读取一个 u32 的十进制位数和终止符。
/// 不截取非法输入的数字前缀，避免 120.5 或超长文本被当作另一个有效上限。
fn clipboard_digits(owner: isize) -> Option<String> {
    unsafe {
        OpenClipboard(HWND(owner as _)).ok()?;
        let text = (|| {
            let block = HGLOBAL(GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?.0);
            let count = (GlobalSize(block) / 2).min(MAX_DIGITS + 1);
            let ptr = GlobalLock(block) as *const u16;
            if ptr.is_null() { return None; }
            let units = std::slice::from_raw_parts(ptr, count);
            let value = units.iter().position(|&c| c == 0).and_then(|n| String::from_utf16(&units[..n]).ok());
            let _ = GlobalUnlock(block);
            value
        })();
        let _ = CloseClipboard();
        text
    }
}

/// 数字框只存 ASCII 数字。无效粘贴时保留原文并阻止提交，直到用户更正。
#[derive(Clone, Default)]
struct Draft {
    digits: String,
    cursor: usize,
    selected: bool,
    error: bool,
}

impl Draft {
    fn select_all(&mut self) {
        self.cursor = self.digits.len();
        self.selected = true;
    }

    /// 整段校验后再插入。连续键入 12.5 时不能误将小数点之后的 5 单独保存。
    fn insert(&mut self, text: &str) {
        if self.error && !self.selected { return; }
        let length = if self.selected { 0 } else { self.digits.len() };
        if text.is_empty() || text.len() > MAX_DIGITS - length || !text.bytes().all(|c| c.is_ascii_digit()) {
            self.error = true;
            self.selected = false;
            return;
        }
        if self.selected {
            self.digits.clear();
            self.cursor = 0;
        }
        self.digits.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.selected = false;
        self.error = false;
    }

    fn paste(&mut self, text: &str) {
        // 粘贴是一次完整操作。校验插入后的整串数字，失败时保留原文并全选，
        // 让用户直接键入或重新粘贴更正，不影响逐键输入时对小数后缀的保护。
        let mut candidate = self.clone();
        if candidate.error { candidate.select_all(); }
        candidate.insert(text);
        if candidate.value().is_some() {
            *self = candidate;
        } else {
            self.error = true;
            self.select_all();
        }
    }

    fn delete(&mut self, backwards: bool) {
        if self.selected {
            *self = Self::default();
        } else if self.error {
            // 非数字或过长的输入已被拒绝，先清掉错误提示，保留此前可见的数字。
            self.error = false;
        } else if backwards && self.cursor > 0 {
            self.cursor -= 1;
            self.digits.remove(self.cursor);
        } else if !backwards && self.cursor < self.digits.len() {
            self.digits.remove(self.cursor);
        }
    }

    fn move_cursor(&mut self, key: VIRTUAL_KEY) {
        self.cursor = match key {
            VK_HOME => 0,
            VK_END => self.digits.len(),
            VK_LEFT if self.selected => 0,
            VK_RIGHT if self.selected => self.digits.len(),
            VK_LEFT => self.cursor.saturating_sub(1),
            _ => (self.cursor + 1).min(self.digits.len()),
        };
        self.selected = false;
    }

    fn value(&mut self) -> Option<u32> {
        let value = self.digits.parse::<u32>().ok().filter(|&v| !self.error && v > 0);
        if value.is_none() {
            self.error = true;
            self.select_all();
        }
        value
    }
}

/// 原生菜单需要屏幕像素锚点。随窗口移动、全屏、滚动和 DPI 变化更新。
#[derive(Default)]
pub(super) struct Controls {
    pub(super) focus: Option<u32>,
    pub(super) owner: isize,
    anchor: (i32, i32),
    draft: Option<Draft>,
}

impl Controls {
    pub(super) fn place(&mut self, spots: &[Spot], (x, y): (i32, i32), dpi: f32) {
        let field = id_of(Key::AnimationFps);
        if let Some(s) = spots.iter().find(|s| s.id == field) {
            self.anchor = (x + (s.x * dpi).round() as i32, y + ((s.y + s.h) * dpi).round() as i32);
        }
    }

    pub(super) fn editing(&self) -> bool { self.draft.is_some() }

    pub(super) fn cancel_edit(&mut self) -> bool {
        if self.draft.take().is_none() { return false; }
        self.focus = Some(id_of(Key::AnimationFps));
        true
    }

    pub(super) fn type_char(&mut self, c: char) {
        if self.focus != Some(id_of(Key::AnimationFps)) { return; }
        let Some(draft) = &mut self.draft else { return };
        match c {
            '\u{1}' => draft.select_all(), // Ctrl+A
            '\u{16}' => draft.paste(&clipboard_digits(self.owner).unwrap_or_default()), // Ctrl+V
            '\u{8}' => draft.delete(true),
            // Enter、空格和 Tab 已由按键事件处理，不能二次提交或污染新打开的草稿。
            c if !c.is_control() && c != ' ' => draft.insert(c.encode_utf8(&mut [0; 4])),
            _ => {}
        }
    }

    pub(super) fn focus_ring(&self, ui: &mut Ui, id: u32, x: f32, y: f32, w: f32, h: f32) {
        if self.focus == Some(id) {
            ui.outline(x, y, w, h, 8., 1.8, (119, 195, 255, 255));
        }
    }

    /// 自定义输入、保存和取消都在原来的 44 DIP 行内，避免窄屏把底部操作挤出面板。
    pub(super) fn draw(&self, ui: &mut Ui, x: f32, cy: f32, w: f32, fps: u32) {
        let id = id_of(Key::AnimationFps);
        let right = x + w;
        let error = self.draft.as_ref().is_some_and(|draft| draft.error);
        let label_y = if error { cy - 8. } else { cy };
        ui.text_mid(x, label_y, t("Animation FPS limit"), 13., 400, white(235), w - 290.);
        if error {
            ui.text_mid(x, cy + 9., t("Enter a positive whole number."), 11., 500, (255, 168, 146, 255), w - 290.);
        }
        if let Some(draft) = &self.draft {
            let left = right - 280.;
            ui.hit(id, left, cy - 15., 126., 30.);
            ui.fill(left, cy - 15., 126., 30., 8., (8, 14, 29, 160));
            let tw = ui.text_w(&draft.digits[..draft.cursor], 13., 500).min(86.);
            if draft.selected && !draft.digits.is_empty() {
                ui.fill(left + 7., cy - 10., tw + 4., 20., 3., (40, 115, 215, 235));
            } else if self.focus == Some(id) {
                ui.fill(left + 10. + tw, cy - 8., 1.5, 16., 0., (119, 195, 255, 255));
            }
            ui.text_mid(left + 9., cy, &draft.digits, 13., 500, white(250), 86.);
            ui.text_mid(left + 98., cy, t("FPS"), 10., 500, white(188), 27.);
            self.focus_ring(ui, id, left, cy - 15., 126., 30.);
            for (id, offset, text) in [(SAVE, 134., "Save"), (CANCEL, 211., "Cancel")] {
                button(ui, id, left + offset, cy - 15., 69., t(text), id == SAVE);
                self.focus_ring(ui, id, left + offset, cy - 15., 69., 30.);
            }
        } else {
            let name = label(fps);
            let width = DROPDOWN_W.max(ui.text_w(&name, 12., 500) + 36.);
            let left = right - width;
            let hover = ui.hit(id, left, cy - 13., width, 26.);
            ui.fill(left, cy - 13., width, 26., 7., white(if hover { 66 } else { 40 }));
            ui.text_mid(left + 10., cy, &name, 12., 500, white(235), width - 36.);
            ui.glyph(right - 14., cy, '\u{E70D}', 10., white(192));
            self.focus_ring(ui, id, left, cy - 13., width, 26.);
        }
    }
}

impl Settings {
    pub(super) fn choose_frame_rate(&mut self, index: usize) {
        if let Some(&fps) = PRESETS.get(index) {
            self.set(Key::AnimationFps, fps as f64, true);
        } else if index == PRESETS.len() {
            let fps = self.cfg.animation_fps;
            let digits = if fps == 0 { String::new() } else { fps.to_string() };
            self.animation.draft = Some(Draft {
                cursor: digits.len(),
                digits,
                selected: true,
                error: false,
            });
            self.animation.focus = Some(id_of(Key::AnimationFps));
        }
    }

    fn save_frame_rate(&mut self) {
        self.animation.focus = Some(id_of(Key::AnimationFps));
        if let Some(fps) = self.animation.draft.as_mut().and_then(Draft::value) {
            self.animation.draft = None;
            self.set(Key::AnimationFps, fps as f64, true);
        }
    }

    pub(super) fn animation_click(&mut self, id: u32) -> bool {
        let field = id_of(Key::AnimationFps);
        if self.animation.editing() {
            match id {
                SAVE => { self.save_frame_rate(); return true; }
                CANCEL => return self.animation.cancel_edit(),
                id if id == field => {
                    self.animation.focus = Some(id);
                    if let Some(draft) = self.animation.draft.as_mut() { draft.select_all(); }
                    return true;
                }
                _ => { self.animation.cancel_edit(); }
            }
        }
        if id == field { self.confirm_reset = false; }
        self.animation.focus = (id == field || id == id_of(Key::AdaptiveEffects) || id == id_of(Key::StartAtLogin)).then_some(id);
        false
    }

    /// Tab 能从任一设置页进入侧栏，切到通用后依次访问帧率和智能调节。
    /// 编辑过程中焦点仅在数字框和两个按钮间移动，避免把未确认的内容写入配置。
    fn move_focus(&mut self, backwards: bool) {
        let field = id_of(Key::AnimationFps);
        let mut order = Vec::new();
        if self.animation.editing() {
            order.extend([field, SAVE, CANCEL]);
        } else {
            for pane in 0..PANES.len() {
                order.push(ID_PANE + pane as u32);
                if pane == GENERAL && self.pane == GENERAL {
                    order.extend([field, id_of(Key::AdaptiveEffects), id_of(Key::StartAtLogin)]);
                }
            }
        }
        let current = self.animation.focus.and_then(|id| order.iter().position(|&i| i == id));
        self.animation.focus = Some(match current {
            Some(pos) if backwards => order[(pos + order.len() - 1) % order.len()],
            Some(pos) => order[(pos + 1) % order.len()],
            None if self.pane == GENERAL => field,
            None => ID_PANE + self.pane as u32,
        });
    }

    pub(super) fn animation_key(&mut self, vk: u32) -> Cmd {
        if self.editor.is_some() { return Cmd::None; }
        let key = VIRTUAL_KEY(vk as u16);
        if key == VK_TAB {
            self.move_focus(unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 });
            return Cmd::None;
        }
        let Some(id) = self.animation.focus else { return Cmd::None };
        if let Some(draft) = self.animation.draft.as_mut() {
            match key {
                VK_RETURN | VK_SPACE if id == CANCEL => { self.animation.cancel_edit(); }
                VK_RETURN | VK_SPACE if id == SAVE || key == VK_RETURN => self.save_frame_rate(),
                VK_SPACE => draft.insert(" "),
                VK_DELETE if id == id_of(Key::AnimationFps) => draft.delete(false),
                VK_HOME | VK_END | VK_LEFT | VK_RIGHT if id == id_of(Key::AnimationFps) => draft.move_cursor(key),
                _ => {}
            }
        } else if (ID_PANE..ID_PANE + PANES.len() as u32).contains(&id) {
            let pane = id - ID_PANE;
            let count = PANES.len() as u32;
            let next = match key {
                VK_UP => (pane + count - 1) % count,
                VK_DOWN => (pane + 1) % count,
                VK_RETURN | VK_SPACE => pane,
                _ => return Cmd::None,
            };
            self.animation.focus = Some(ID_PANE + next);
            return self.click(ID_PANE + next, 0.);
        } else if (id == id_of(Key::AdaptiveEffects) || id == id_of(Key::StartAtLogin)) && matches!(key, VK_RETURN | VK_SPACE) {
            return self.click(id, 0.);
        } else if id == id_of(Key::AnimationFps) && matches!(key, VK_RETURN | VK_SPACE | VK_UP | VK_DOWN) {
            return self.click_at(id, 0., HWND(self.animation.owner as _), self.animation.anchor);
        }
        Cmd::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::fly_settings::{
        apply, defaults_differing, reset_animations, Change, ID_CHECK, ID_RESET_ALL,
        ID_RESTART, PANE_H, TITLE_H,
    };
    use crate::Ev;

    fn next_event() -> Option<Ev> {
        crate::EVENTS.with(|q| q.borrow_mut().pop())
    }

    #[test]
    fn presets_save_real_fps_and_both_resets_restore_defaults() {
        let mut s = Settings::with_login(&Config::default(), false);
        assert_eq!(options().len(), PRESETS.len() + 1);
        assert_eq!(selected_index(117), PRESETS.len());
        for (i, fps) in [0, 30, 60, 90, 120, 144, 165, 240].into_iter().enumerate() {
            s.choose_frame_rate(i);
            assert_eq!(selected_index(s.cfg.animation_fps), i);
            assert_eq!(s.cfg.animation_fps, fps);
            assert!(matches!(next_event(), Some(Ev::Settings(Change::Set(Key::AnimationFps, v, true))) if v == fps as f64));
        }
        for invalid in [-1., 12.5, 4294967296., f64::INFINITY, f64::NAN] {
            assert!(!apply(&mut s.cfg, Key::AnimationFps, invalid));
            assert_eq!(s.cfg.animation_fps, 240);
        }
        assert!(apply(&mut s.cfg, Key::AdaptiveEffects, 1.));
        assert!(!s.restart_due());
        let mut reset = s.cfg.clone();
        reset_animations(&mut reset);
        assert_eq!((reset.animation_fps, reset.adaptive_effects), (0, false));
        let diff = defaults_differing(&s.cfg);
        assert!(diff.contains(&(Key::AnimationFps, 0.)));
        assert!(diff.contains(&(Key::AdaptiveEffects, 0.)));
        for (key, value) in diff { apply(&mut s.cfg, key, value); }
        assert_eq!((s.cfg.animation_fps, s.cfg.adaptive_effects), (0, false));
    }

    #[test]
    fn custom_fps_validates_whole_input_and_cancel_drops_the_draft() {
        let mut s = Settings::with_login(&Config::default(), false);
        s.pane = GENERAL;
        s.cfg.animation_fps = 144;
        for pasted in ["", "0", "-1", "+5", "12.5", "12 0", "30\n", "120 FPS", "4294967296", "12000000000"] {
            s.choose_frame_rate(PRESETS.len());
            s.animation.draft.as_mut().unwrap().paste(pasted);
            s.key(VK_RETURN.0 as u32);
            assert!(s.editing_number(), "{pasted:?} must not commit");
            assert!(s.animation.draft.as_ref().unwrap().error);
            assert!(matches!(s.escape(), Cmd::None));
            assert!(!s.editing_number());
            assert_eq!(s.cfg.animation_fps, 144);
            assert!(next_event().is_none());
        }
        s.choose_frame_rate(PRESETS.len());
        for c in "12.5".chars() { s.char(c); }
        s.animation_click(SAVE);
        assert!(s.editing_number());
        assert_eq!(s.cfg.animation_fps, 144);
        for c in "17".chars() { s.char(c); }
        s.key(VK_LEFT.0 as u32);
        s.char('1');
        assert!(next_event().is_none());
        s.key(VK_RETURN.0 as u32);
        assert!(!s.editing_number());
        assert_eq!(s.cfg.animation_fps, 117);
        assert!(matches!(next_event(), Some(Ev::Settings(Change::Set(Key::AnimationFps, 117., true)))));
        s.choose_frame_rate(PRESETS.len());
        let draft = s.animation.draft.as_mut().unwrap();
        draft.paste("360 Hz");
        assert!(draft.error);
        draft.paste("360");
        assert_eq!(draft.value(), Some(360));
        s.animation_click(CANCEL);
        assert_eq!(s.cfg.animation_fps, 117);
        assert!(next_event().is_none());
    }

    #[test]
    fn invalid_paste_allows_direct_typing_without_committing_or_losing_the_old_limit() {
        for previous in [0, 144] {
            for pasted in ["120 FPS", "", "0", "12.5", "4294967296", "10000000000"] {
                let mut s = Settings::with_login(&Config::default(), false);
                s.cfg.animation_fps = previous;
                s.pane = GENERAL;
                s.choose_frame_rate(PRESETS.len());
                let draft = s.animation.draft.as_mut().unwrap();
                let original = draft.digits.clone();
                draft.paste(pasted);
                assert!(draft.error && draft.selected, "rejected {pasted:?}");
                assert_eq!(draft.digits, original);
                for c in "117".chars() { s.char(c); }
                assert_eq!(s.cfg.animation_fps, previous);
                assert!(next_event().is_none());
                s.key(VK_RETURN.0 as u32);
                assert_eq!(s.cfg.animation_fps, 117);
                assert!(matches!(next_event(), Some(Ev::Settings(Change::Set(Key::AnimationFps, 117., true)))));
            }
        }

        let mut draft = Draft::default();
        draft.insert("12");
        draft.paste("0");
        assert_eq!(draft.value(), Some(120));
    }

    #[test]
    fn keyboard_reaches_animation_controls_and_keeps_reduced_motion() {
        let mut s = Settings::with_login(&Config::default(), false);
        s.cfg.reduce_motion = true;
        s.move_focus(false);
        for _ in 0..GENERAL { s.key(VK_DOWN.0 as u32); }
        assert_eq!(s.pane, GENERAL);
        s.move_focus(false);
        assert_eq!(s.focus_spot(), Some(id_of(Key::AnimationFps)));
        s.choose_frame_rate(PRESETS.len());
        s.animation.draft.as_mut().unwrap().insert("360");
        s.move_focus(false);
        assert_eq!(s.focus_spot(), Some(SAVE));
        s.key(VK_SPACE.0 as u32);
        assert!(matches!(next_event(), Some(Ev::Settings(Change::Set(Key::AnimationFps, 360., true)))));
        s.move_focus(false);
        assert_eq!(s.focus_spot(), Some(id_of(Key::AdaptiveEffects)));
        s.key(VK_SPACE.0 as u32);
        assert!(matches!(next_event(), Some(Ev::Settings(Change::Set(Key::AdaptiveEffects, 1., true)))));
        assert_eq!((s.cfg.animation_fps, s.cfg.adaptive_effects, s.cfg.reduce_motion), (360, true, true));
        s.move_focus(true);
        assert_eq!(s.focus_spot(), Some(id_of(Key::AnimationFps)));
    }

    #[test]
    fn start_at_login_keyboard_toggle_preserves_windows_choice_on_reset() {
        let mut s = Settings::with_login(&Config::default(), false);
        s.pane = GENERAL;
        s.animation.focus = Some(id_of(Key::AdaptiveEffects));
        s.move_focus(false);
        assert_eq!(s.focus_spot(), Some(id_of(Key::StartAtLogin)));
        for (key, expected) in [(VK_SPACE, 1.), (VK_RETURN, 0.)] {
            s.key(key.0 as u32);
            assert!(matches!(next_event(), Some(Ev::Settings(Change::Set(Key::StartAtLogin, n, true))) if n == expected));
            assert_eq!(s.value(Key::StartAtLogin), expected);
            assert!(!defaults_differing(&s.cfg).iter().any(|(k, _)| *k == Key::StartAtLogin));
        }
    }

    #[test]
    fn general_page_keeps_buttons_visible_while_editing() {
        let mut cfg = Config::default();
        cfg.app_switcher = true;
        let mut s = Settings::with_login(&cfg, false);
        s.pane = GENERAL;
        for (dpi, editing) in [(1., false), (1.25, true), (1.5, true), (2., false)] {
            if editing {
                s.choose_frame_rate(PRESETS.len());
                s.save_frame_rate(); // 留在输入错误提示状态，检查是否占用额外行高。
            } else {
                s.animation.cancel_edit();
            }
            let (_, spots) = crate::flyout::pointer_preview(&mut s, dpi, None, None);
            s.placed(&spots, (-1920, 12), dpi);
            let field = id_of(Key::AnimationFps);
            for id in [field, id_of(Key::AdaptiveEffects), id_of(Key::StartAtLogin), ID_CHECK, ID_RESTART, ID_RESET_ALL] {
                assert_eq!(spots.iter().filter(|spot| spot.id == id).count(), 1);
            }
            assert_eq!(spots.iter().any(|spot| spot.id == SAVE), editing);
            assert_eq!(spots.iter().any(|spot| spot.id == CANCEL), editing);
            assert!(s.animation.anchor.0 < 0);
            for (i, a) in spots.iter().enumerate() {
                assert!(a.y + a.h <= TITLE_H + 14. + PANE_H, "control {} out of bounds", a.id);
                for b in &spots[i + 1..] {
                    assert!(a.x + a.w <= b.x + 0.01 || b.x + b.w <= a.x + 0.01
                        || a.y + a.h <= b.y + 0.01 || b.y + b.h <= a.y + 0.01,
                        "overlapping controls {} and {}", a.id, b.id);
                }
            }
        }
    }

    /// 用合成配置和内存画布生成预览，不打开真实设置窗口、不读取个人设置或桌面内容。
    #[test]
    #[ignore = "renders synthetic settings PNGs and changes the process language; run this test alone"]
    fn synthetic_animation_settings_preview() {
        use std::path::PathBuf;
        let dir = std::env::var_os("MACDOCK_SETTINGS_PREVIEW_DIR").map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/animation-previews"));
        std::fs::create_dir_all(&dir).unwrap();
        crate::gfx::load_fonts();
        for language in ["zh-CN", "en", "id"] {
            crate::i18n::set(language);
            for state in ["default", "custom", "invalid"] {
                let mut cfg = Config::default();
                cfg.language = language.into();
                cfg.app_switcher = true;
                cfg.adaptive_effects = state == "custom";
                let mut s = Settings::with_login(&cfg, false);
                s.pane = GENERAL;
                if state != "default" {
                    s.choose_frame_rate(PRESETS.len());
                    let draft = s.animation.draft.as_mut().unwrap();
                    draft.insert(if state == "custom" { "117" } else { "0" });
                    if state == "invalid" { s.save_frame_rate(); }
                }
                let (width, height, pixels) = crate::flyout::snapshot(&mut s, 1.25);
                let file = dir.join(format!("animation-{language}-{state}.png"));
                assert!(crate::gfx::save_png(&file.to_string_lossy(), width, height, &pixels));
            }
        }
        crate::i18n::set("en");
    }
}
