//! 只展示枚举、计数和固定版本号。禁止把设置对象、日志、原始错误、进程或设备名拼进诊断信息。
use super::{
    api::{Action, Effect, Row},
    runtime::Host,
    settings::HOTKEYS,
};
use crate::i18n::t;
use windows::{
    core::PWSTR,
    Win32::{
        Foundation::{APPMODEL_ERROR_NO_PACKAGE, ERROR_INSUFFICIENT_BUFFER, HWND},
        Storage::Packaging::Appx::GetCurrentPackageFullName,
        UI::HiDpi::GetDpiForWindow,
    },
};

const COPY: u32 = 1;

/// 只查有没有包标识，不读取实际包名或安装目录。
fn packaged() -> Option<bool> {
    let mut len = 0;
    match unsafe { GetCurrentPackageFullName(&mut len, PWSTR::null()) } {
        ERROR_INSUFFICIENT_BUFFER if len > 0 => Some(true),
        APPMODEL_ERROR_NO_PACKAGE => Some(false),
        _ => None,
    }
}

fn report(host: &Host, dpi: u32, identity: Option<bool>) -> Vec<String> {
    let configured = HOTKEYS
        .iter()
        .filter(|(key, _)| {
            host.settings.values[*key]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
        })
        .count();
    let display = match (host.live, host.visible, host.enabled(), host.can_reopen) {
        (false, ..) => t("Menu bar is off"),
        (_, false, ..) => t("Menu bar is hidden"),
        (_, _, false, _) => t("Island is off"),
        (_, _, _, false) => t("No space between menu bar items"),
        _ => t("Island is visible"),
    };
    let package = match identity {
        Some(true) => t("Package identity detected"),
        Some(false) => t("No package identity"),
        None => t("Package identity unavailable"),
    };
    let scale = if (48..=960).contains(&dpi) {
        format!("{}%", (dpi * 100 + 48) / 96)
    } else {
        "—".to_owned()
    };
    vec![
        format!("WinDock {} · {}", crate::update::VERSION, std::env::consts::ARCH),
        format!("{} · {}", t("Display scale"), scale),
        display.into(),
        format!(
            "{} · {} / {}",
            t("Registered shortcuts"),
            host.shortcuts.count(),
            configured
        ),
        package.into(),
    ]
}

fn snapshot(host: &Host) -> (Vec<String>, Option<bool>) {
    let dpi = if host.hwnd != 0 {
        unsafe { GetDpiForWindow(HWND(host.hwnd as _)) }
    } else {
        0
    };
    let package = packaged();
    (report(host, dpi, package), package)
}

pub(super) fn rows(host: &Host) -> Vec<Row> {
    let (report, package) = snapshot(host);
    let mut rows = vec![Row::heading(t("Local status"))];
    rows.extend(report.into_iter().map(Row::text));
    if package != Some(true) {
        rows.push(Row::text(t(
            "Windows may limit notifications and text recognition in a portable app.",
        )));
    }
    rows.push(Row::text(t(
        "Only the status lines above are copied. No messages, account names or file paths are included.",
    )));
    rows.push(Row::buttons([(COPY, t("Copy status"))]));
    rows
}

pub(super) fn act(host: &Host, action: Action, hwnd: isize) -> Vec<Effect> {
    if !matches!(action, Action::Click(COPY)) || hwnd == 0 {
        return vec![];
    }
    let text = snapshot(host).0.join("\r\n");
    let ok = crate::shell::copy_text_owned(HWND(hwnd as _), &text);
    vec![Effect::Toast(
        t(if ok {
            "Copied"
        } else {
            "Clipboard busy. Try again."
        })
        .into(),
    )]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn copied_status_cannot_leak_free_form_values_or_activity_titles() {
        let mut host = Host::default();
        host.live = true;
        host.visible = true;
        host.can_reopen = true;
        host.settings.values = serde_json::json!({"enabled":true,"guide":"completed","private":"FAKE_SECRET",
            "key_main":"DO_NOT_INCLUDE","folder":"C:\\PrivateFolder","label":"private@example.test"});
        host.report("Not for export".into());
        host.activities.push(super::super::api::Activity::new(
            super::super::api::Page::Mail,
            60,
            "Subject",
            12,
        ));
        let info = report(&host, 192, Some(false)).join("\r\n");
        assert!(info.contains("200%") && info.contains("0 / 1"));
        for text in [
            "FAKE_SECRET",
            "DO_NOT_INCLUDE",
            "PrivateFolder",
            "private@example.test",
            "Not for export",
            "Subject",
        ] {
            assert!(!info.contains(text));
        }
        assert!(act(&host, Action::Click(COPY), 0).is_empty());
    }
}
