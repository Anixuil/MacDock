//! Provider limits and balances have different units. Only a source that
//! reports a denominator gets a progress bar. No key is read from another
//! application, a terminal environment, or a browser profile.
use super::hooks::write_if_current;
use super::model::{stamp, Source};
use super::records::LocalLimit;
use crate::ai_usage;
use serde_json::{json, Value};
use std::ffi::c_void;
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Limit {
    pub label: String,
    pub remaining: Option<f32>,
    pub amount: String,
    pub reset: i64,
}

impl Limit {
    fn percent(label: &str, remaining: f64, reset: i64) -> Option<Self> {
        if !(0.0..=100.0).contains(&remaining) {
            return None;
        }
        Some(Self {
            label: label.into(),
            remaining: Some((remaining / 100.0) as f32),
            amount: String::new(),
            reset,
        })
    }

    fn amount(label: &str, amount: String) -> Self {
        Self {
            label: label.into(),
            remaining: None,
            amount,
            reset: 0,
        }
    }
}

pub(super) fn local(
    source: Source,
    usage: Option<&ai_usage::Summary>,
    limits: Option<&(i64, Vec<LocalLimit>)>,
    now: i64,
) -> Vec<Limit> {
    let provider = usage.and_then(|s| match source {
        Source::Claude => s.claude.as_ref(),
        Source::Codex => s.codex.as_ref(),
        Source::Antigravity => s.antigravity.as_ref(),
        _ => None,
    });
    let mut result = Vec::new();
    if source == Source::Codex {
        if let Some((_, data)) = limits.filter(|(at, _)| provider.is_none_or(|p| p.last <= *at)) {
            for limit in data {
                if limit.reset > 0 && limit.reset <= now {
                    continue;
                }
                let label = match limit.minutes {
                    300 => "5-hour".to_owned(),
                    10_080 => "Weekly".to_owned(),
                    43_200 => "30-day".to_owned(),
                    n => crate::i18n::fill("{} min", &n.to_string()),
                };
                result.extend(Limit::percent(&label, 100.0 - limit.used, limit.reset));
            }
        }
    }
    if let Some(provider) = provider {
        if result.is_empty() {
            for limit in &provider.limits {
                if (limit.resets_at > 0 && limit.resets_at <= now)
                    || (limit.resets_at == 0 && limit.used == 0.0)
                    || !limit.used.is_finite()
                {
                    continue;
                }
                result.extend(Limit::percent(
                    &limit.label,
                    100.0 - limit.used.min(100.0),
                    limit.resets_at,
                ));
            }
        }
        if provider.today > 0 {
            result.push(Limit::amount(
                "Tokens today",
                ai_usage::compact(provider.today as f64),
            ));
        }
    }
    result
}

pub(super) fn account_link(source: Source) -> Option<&'static str> {
    Some(match source {
        Source::Claude => "https://claude.ai/settings/usage",
        Source::Codex => "https://chatgpt.com/codex/settings/usage",
        Source::DeepSeek => "https://platform.deepseek.com/usage",
        Source::WorkBuddy => "https://www.workbuddy.cn/profile/plans-usage",
        Source::Kimi => "https://www.kimi.com/code/console",
        Source::Antigravity => "https://antigravity.google/docs/settings/",
        Source::ZCode => "https://z.ai/manage-apikey/subscription",
        Source::MiniMax => "https://www.minimax.io/m-plan",
        _ => return None,
    })
}

pub(super) fn hosts(source: Source) -> &'static [&'static str] {
    match source {
        Source::DeepSeek => &["api.deepseek.com"],
        Source::ZCode => &["open.bigmodel.cn", "api.z.ai"],
        Source::MiniMax => &["api.minimaxi.com", "api.minimax.io"],
        _ => &[],
    }
}

pub(super) fn remote(source: Source) -> bool {
    source == Source::Relay || !hosts(source).is_empty()
}

pub(super) fn valid_host(source: Source, host: &str) -> bool {
    if source != Source::Relay {
        return hosts(source).contains(&host);
    }
    // An explicitly chosen New API service on HTTPS/443. Paths, userinfo,
    // fragments, IP literals and local-machine names are not accepted.
    host.len() <= 253
        && host.contains('.')
        && !host.ends_with(".localhost")
        && host
            .rsplit('.')
            .next()
            .is_some_and(|s| s.len() >= 2 && s.bytes().all(|c| c.is_ascii_alphabetic()))
        && host.split('.').all(|s| {
            !s.is_empty()
                && s.len() <= 63
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn path(source: Source) -> Option<&'static str> {
    match source {
        Source::DeepSeek => Some("/user/balance"),
        Source::ZCode => Some("/api/monitor/usage/quota/limit"),
        Source::MiniMax => Some("/v1/token_plan/remains"),
        Source::Relay => Some("/api/usage/token"),
        _ => None,
    }
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|n| n.is_finite())
}

fn parse(source: Source, body: &Value) -> Vec<Limit> {
    let mut limits = Vec::new();
    match source {
        Source::DeepSeek => {
            for balance in body["balance_infos"].as_array().into_iter().flatten().take(8) {
                let Some(currency) = balance["currency"]
                    .as_str()
                    .filter(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_uppercase()))
                else {
                    continue;
                };
                if let Some(total) = number(&balance["total_balance"]) {
                    limits.push(Limit::amount(
                        "Available balance",
                        format!("{total:.2} {currency}"),
                    ));
                }
            }
        }
        Source::ZCode => {
            for entry in body["data"]["limits"].as_array().into_iter().flatten().take(12) {
                let label = match (
                    entry["type"].as_str(),
                    entry["unit"].as_i64(),
                    entry["number"].as_i64(),
                ) {
                    (Some("TOKENS_LIMIT"), Some(3), Some(5)) => "5-hour",
                    (Some("TOKENS_LIMIT"), Some(6), _) => "Weekly",
                    (Some("TIME_LIMIT"), Some(5), Some(1)) => "MCP",
                    _ => continue,
                };
                if let Some(used) = number(&entry["percentage"]) {
                    limits.extend(Limit::percent(
                        label,
                        100.0 - used,
                        stamp(&entry["nextResetTime"]).unwrap_or(0),
                    ));
                }
            }
        }
        Source::MiniMax => {
            if body["base_resp"]["status_code"].as_i64().is_some_and(|c| c != 0) {
                return limits;
            }
            if let Some(items) = body["model_remains"].as_array() {
                if let Some(item) = items
                    .iter()
                    .find(|v| v["model_name"] == "general")
                    .or_else(|| items.first())
                {
                    for (key, label, reset) in [
                        ("current_interval_remaining_percent", "5-hour", "end_time"),
                        ("current_weekly_remaining_percent", "Weekly", "weekly_end_time"),
                    ] {
                        if let Some(remaining) = number(&item[key]) {
                            limits.extend(Limit::percent(label, remaining, stamp(&item[reset]).unwrap_or(0)));
                        }
                    }
                }
            }
        }
        Source::Relay => {
            let data = &body["data"];
            if data["unlimited_quota"] == true {
                limits.push(Limit::amount("Account limit", "Unlimited".to_owned()));
            } else if let Some(remaining) = number(&data["total_available"]) {
                let mut entry = Limit::amount("Available units", format!("{remaining:.0}"));
                if let Some(total) =
                    number(&data["total_granted"]).filter(|n| *n > 0.0 && *n >= remaining && remaining >= 0.0)
                {
                    entry.remaining = Some((remaining / total) as f32);
                }
                limits.push(entry);
            }
        }
        _ => {}
    }
    limits
}

const OFFLINE: &str = "Usage service unavailable";
const INVALID: &str = "Check the service and API key";
const SAVE_FAILED: &str = "Could not save the account on this device";
const MISSING: &str = "Connect an account to view usage";

struct Internet(*mut c_void);
impl Internet {
    fn require(handle: *mut c_void) -> Result<Self, &'static str> {
        if handle.is_null() {
            Err(OFFLINE)
        } else {
            Ok(Self(handle))
        }
    }
}
impl Drop for Internet {
    fn drop(&mut self) {
        // SAFETY: the wrapper owns exactly one successfully opened handle.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

/// No browser cookies, implicit Windows logon, proxy credentials forwarded
/// to the origin, redirects or unbounded response bodies.
fn get(source: Source, host: &str, key: &str, cancelled: &AtomicBool) -> Result<Vec<Limit>, &'static str> {
    if !valid_host(source, host)
        || key.is_empty()
        || key.len() > 4096
        || !key.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(INVALID);
    }
    let url = crate::shell::wide(path(source).ok_or(INVALID)?);
    let host = crate::shell::wide(host);
    let prefix = if source == Source::ZCode { "" } else { "Bearer " };
    let mut headers = format!("Authorization: {prefix}{key}\r\nAccept: application/json\r\n")
        .encode_utf16()
        .collect::<Vec<_>>();
    let mut body = Vec::new();
    // SAFETY: WinHTTP runs synchronously on the account worker. Buffers and
    // handles outlive their calls. None of the error strings include headers.
    unsafe {
        let session = Internet::require(WinHttpOpen(
            w!("WinDock/1.0"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 5000, 5000, 5000, 7000).map_err(|_| OFFLINE)?;
        let connection = Internet::require(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), 443, 0))?;
        let request = Internet::require(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            PCWSTR(url.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        let disabled = WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_AUTHENTICATION | WINHTTP_DISABLE_COOKIES;
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&disabled.to_ne_bytes()),
        )
        .map_err(|_| OFFLINE)?;
        if cancelled.load(Ordering::Acquire) {
            headers.fill(0);
            return Err(OFFLINE);
        }
        let sent = WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0);
        headers.fill(0);
        sent.map_err(|_| OFFLINE)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|_| OFFLINE)?;
        let (mut status, mut len) = (0u32, 4u32);
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(|_| OFFLINE)?;
        match status {
            200 => {}
            401 | 403 => return Err(INVALID),
            429 => return Err("Usage limit reached. Try again later."),
            _ => return Err(OFFLINE),
        }
        let mut buffer = [0u8; 8192];
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Err(OFFLINE);
            }
            let mut used = 0;
            WinHttpReadData(
                request.0,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut used,
            )
            .map_err(|_| OFFLINE)?;
            if used == 0 {
                break;
            }
            if body.len() + used as usize > 512 * 1024 {
                return Err(OFFLINE);
            }
            body.extend_from_slice(&buffer[..used as usize]);
        }
    }
    let parsed = parse(source, &serde_json::from_slice(&body).map_err(|_| OFFLINE)?);
    if parsed.is_empty() {
        Err("This account did not report a balance")
    } else {
        Ok(parsed)
    }
}

fn key_path(source: Source) -> PathBuf {
    PathBuf::from(crate::config::dir())
        .join("island")
        .join("accounts")
        .join(format!("usage-{}.bin", source.slug()))
}

fn protect(bytes: &mut [u8], encode: bool) -> Result<Vec<u8>, &'static str> {
    if bytes.is_empty() || bytes.len() > 16 * 1024 {
        return Err(SAVE_FAILED);
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: DPAPI allocates output. Copy it before clearing and releasing
    // the LocalAlloc buffer. No machine key or other applications' vaults.
    unsafe {
        let status = if encode {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        status.map_err(|_| SAVE_FAILED)?;
        if output.pbData.is_null() {
            return Err(SAVE_FAILED);
        }
        let buffer = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let value = buffer.to_vec();
        buffer.fill(0);
        let _ = LocalFree(HLOCAL(output.pbData.cast()));
        Ok(value)
    }
}

pub(super) enum Task {
    Connect { host: String, key: String },
    Commit(Verified),
    Refresh,
    Disconnect,
}

impl Task {
    pub(super) fn writes(&self) -> bool {
        matches!(self, Self::Commit(_) | Self::Disconnect)
    }
}

/// The frame loop must confirm that this exact attempt is still authorized
/// before the storage worker receives any data. Only sealed bytes cross it.
pub(super) struct Verified {
    source: Source,
    account: Account,
    sealed: Vec<u8>,
}

pub(super) enum Reply {
    Verified(Verified),
    Saved(Account),
    Refreshed(Account),
    Removed,
}

pub(super) struct Account {
    pub host: String,
    pub limits: Vec<Limit>,
    pub as_of: i64,
}

/// A host and key are one protected value. A config restore or changed
/// draft can never redirect an existing key to another server.
pub(super) fn perform(source: Source, task: Task, cancelled: &AtomicBool) -> Result<Reply, &'static str> {
    if !remote(source) {
        return Err(INVALID);
    }
    if cancelled.load(Ordering::Acquire) {
        return Err(OFFLINE);
    }
    let path = key_path(source);
    if !path.is_absolute() {
        return Err(SAVE_FAILED);
    }
    let (host, key, save) = match task {
        Task::Disconnect => {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err("Could not disconnect the account"),
            }
            return Ok(Reply::Removed);
        }
        Task::Commit(verified) => {
            if verified.source != source {
                return Err(INVALID);
            }
            fs::create_dir_all(path.parent().ok_or(SAVE_FAILED)?).map_err(|_| SAVE_FAILED)?;
            write_if_current(&path, &verified.sealed, None, || {
                !cancelled.load(Ordering::Acquire)
            })
            .map_err(|_| SAVE_FAILED)?;
            return Ok(Reply::Saved(verified.account));
        }
        Task::Connect { host, key } => (host, key.trim().to_owned(), true),
        Task::Refresh => {
            let mut blob = Vec::new();
            fs::File::open(path.clone())
                .map_err(|_| MISSING)?
                .take(16 * 1024 + 1)
                .read_to_end(&mut blob)
                .map_err(|_| MISSING)?;
            let mut raw = protect(&mut blob, false)?;
            let stored: Value = serde_json::from_slice(&raw).map_err(|_| MISSING)?;
            raw.fill(0);
            if stored["provider"] != source.slug() {
                return Err(INVALID);
            }
            (
                stored["host"].as_str().ok_or(MISSING)?.to_owned(),
                stored["key"].as_str().ok_or(MISSING)?.to_owned(),
                false,
            )
        }
    };
    let limits = get(source, &host, &key, cancelled)?;
    if cancelled.load(Ordering::Acquire) {
        return Err(OFFLINE);
    }
    let account = Account {
        host,
        limits,
        as_of: ai_usage::now(),
    };
    if save {
        let mut raw = serde_json::to_vec(&json!({"provider":source.slug(),"host":account.host,"key":key}))
            .map_err(|_| SAVE_FAILED)?;
        let blob = protect(&mut raw, true);
        raw.fill(0);
        return Ok(Reply::Verified(Verified {
            source,
            account,
            sealed: blob?,
        }));
    }
    Ok(Reply::Refreshed(account))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_verification_and_queries_are_not_pending_disk_writes() {
        assert!(!Task::Refresh.writes());
        assert!(!Task::Connect {
            host: "example.org".into(),
            key: String::new()
        }
        .writes());
        let account = Account {
            host: "example.org".into(),
            limits: Vec::new(),
            as_of: 1,
        };
        let verified = Verified {
            source: Source::Relay,
            account,
            sealed: Vec::new(),
        };
        assert!(Task::Commit(verified).writes());
        assert!(Task::Disconnect.writes());
    }

    #[test]
    fn relay_addresses_cannot_supply_headers_userinfo_or_paths() {
        assert!(valid_host(Source::Relay, "usage.example.org"));
        for bad in [
            "http://evil.example",
            "good.test@other.test",
            "host.test/redirect",
            "host.test\r\nX: y",
            "127.0.0.1",
            "local.host:80",
            "localhost",
        ] {
            assert!(!valid_host(Source::Relay, bad));
        }
        assert!(!valid_host(Source::DeepSeek, "api.deepseek.com.example.org"));
        assert!(!remote(Source::WorkBuddy));
    }

    #[test]
    fn wallet_balances_keep_currencies_and_never_invent_a_percentage() {
        let limits = parse(
            Source::DeepSeek,
            &json!({"balance_infos":[
                {"currency":"CNY","total_balance":"48.20"}, {"currency":"USD","total_balance":"3.13"}
            ]}),
        );
        assert_eq!(limits[0].amount, "48.20 CNY");
        assert_eq!(limits[1].amount, "3.13 USD");
        assert!(limits.iter().all(|l| l.remaining.is_none()));
    }

    #[test]
    fn provider_window_semantics_and_reset_timestamps_are_not_interchangeable() {
        let z = parse(
            Source::ZCode,
            &json!({"data":{"limits":[
                {"type":"TOKENS_LIMIT","unit":3,"number":5,"percentage":75,"nextResetTime":1800000000000i64},
                {"type":"unknown","unit":3,"percentage":99}
            ]}}),
        );
        assert_eq!(z.len(), 1);
        assert_eq!(z[0].remaining, Some(0.25));
        assert_eq!(z[0].reset, 1_800_000_000);
        let m = parse(
            Source::MiniMax,
            &json!({"model_remains":[{"model_name":"general","current_interval_remaining_percent":75}]}),
        );
        assert_eq!(m[0].remaining, Some(0.75));
        let relay = parse(
            Source::Relay,
            &json!({"data":{"total_granted":80,"total_available":24}}),
        );
        assert_eq!(relay[0].remaining, Some(0.3));
        assert!(parse(Source::MiniMax, &json!({"model_remains":[]})).is_empty());
    }
}
