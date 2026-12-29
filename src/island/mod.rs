//! WinDock 内置灵动岛。逻辑与窗口都由主循环驱动，工作线程只处理各自的数据源。
pub(crate) mod accessibility;
pub(crate) mod agents;
pub(crate) mod api;
mod backup;
pub(crate) mod banner;
pub(crate) mod calendar;
mod diagnostics;
mod editor;
mod exit;
mod host;
pub(crate) mod mail;
pub(crate) mod media;
pub(crate) mod metrics;
pub(crate) mod motion;
mod notifications;
mod presentation;
pub(crate) use presentation::input_lane;
#[cfg(test)]
pub(crate) mod preview;
mod runtime;
pub(crate) mod settings;
pub(crate) mod shared;
mod shortcuts;
pub(crate) mod state;
pub(crate) mod strip;
pub(crate) mod system;
pub(crate) mod theme;
pub(crate) mod tools;
mod translate;
pub(crate) mod weather_icon;
pub(crate) use runtime::Host;
pub(crate) use shortcuts::handles as is_hotkey;

/// 仅窗口线程可以入队。后台通过 api::wake 发送不带数据的窗口消息。
pub enum Event {
    StripHover(banner::Key, bool),
    StripFocus(Option<strip::Part>),
    Wake,
    ServiceTick,
    Devices,
    Theme,
    Activate(banner::Hit),
    Cycle(i16),
    Settings,
    StayOpen(isize),
    Shell(u32, isize),
    Hotkey(i32, u32),
    ApprovalKey(isize, u32),
    Resume(api::Page, u32),
    Edited(isize, bool),
    Accessible(isize, u32, bool),
}

pub(crate) fn send(event: Event) {
    crate::push(crate::Ev::Island(event));
}

pub(crate) use calendar::holiday;

pub(crate) fn translation(s: &str, lang: crate::i18n::Lang) -> Option<&'static str> {
    tools::translation(s, lang)
        .or_else(|| backup::translation(s, lang))
        .or_else(|| translate::translation(s, lang))
        .or_else(|| notifications::translation(s, lang))
        .or_else(|| agents::translation(s, lang))
        .or_else(|| mail::translation(s, lang))
        .or_else(|| system::translation(s, lang))
        .or_else(|| system::topmost_translation(s, lang))
        .or_else(|| calendar::translation(s, lang))
}
