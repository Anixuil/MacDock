//! Provider profiles are independent and account-protected. A custom URL
//! change never silently carries a key across to a different endpoint.
use serde_json::{json, Value};
use std::sync::Arc;
use url::Url;

use super::language::LANGUAGES;
use crate::island::tools::{protect, Record};

pub(super) type Result<T> = std::result::Result<T, &'static str>;
pub(super) const INVALID_URL: &str = "Enter an HTTPS API base URL without credentials, query or fragment.";
pub(super) const INVALID_MODEL: &str = "Enter the model or endpoint ID from your provider.";
pub(super) const INVALID_KEY: &str = "Check the API key for this service.";
pub(super) const SAVE_FAILED: &str = "Could not protect the translation settings for this Windows account.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Provider {
    MyMemory,
    Google,
    DeepSeek,
    Volcengine,
    DashScope,
    Moonshot,
    SiliconFlow,
    OpenAI,
    Custom,
}

pub(super) const ALL: [Provider; 9] = [
    Provider::MyMemory,
    Provider::Google,
    Provider::DeepSeek,
    Provider::Volcengine,
    Provider::DashScope,
    Provider::Moonshot,
    Provider::SiliconFlow,
    Provider::OpenAI,
    Provider::Custom,
];

impl Provider {
    pub fn id(self) -> &'static str {
        match self {
            Self::MyMemory => "mymemory",
            Self::Google => "google",
            Self::DeepSeek => "deepseek",
            Self::Volcengine => "volcengine",
            Self::DashScope => "dashscope",
            Self::Moonshot => "moonshot",
            Self::SiliconFlow => "siliconflow",
            Self::OpenAI => "openai",
            Self::Custom => "custom",
        }
    }

    pub fn label(self) -> &'static str {
        crate::i18n::t(match self {
            Self::MyMemory => "MyMemory",
            Self::Google => "Google Translate",
            Self::DeepSeek => "DeepSeek",
            Self::Volcengine => "Volcengine Ark",
            Self::DashScope => "Alibaba Cloud Model Studio",
            Self::Moonshot => "Moonshot AI",
            Self::SiliconFlow => "SiliconFlow",
            Self::OpenAI => "OpenAI",
            Self::Custom => "Custom service",
        })
    }

    pub fn endpoint(self, custom: &str) -> Result<Url> {
        let value = match self {
            Self::MyMemory => "https://api.mymemory.translated.net/get",
            Self::Google => "https://translation.googleapis.com/language/translate/v2",
            Self::DeepSeek => "https://api.deepseek.com/chat/completions",
            Self::Volcengine => "https://ark.cn-beijing.volces.com/api/v3/chat/completions",
            Self::DashScope => "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions",
            Self::Moonshot => "https://api.moonshot.cn/v1/chat/completions",
            Self::SiliconFlow => "https://api.siliconflow.cn/v1/chat/completions",
            Self::OpenAI => "https://api.openai.com/v1/chat/completions",
            Self::Custom => return custom_url(custom),
        };
        Url::parse(value).map_err(|_| INVALID_URL)
    }

    pub fn chat(self) -> bool {
        !matches!(self, Self::MyMemory | Self::Google)
    }
}

pub(super) fn custom_url(raw: &str) -> Result<Url> {
    let raw = raw.trim();
    if raw.len() > 2048
        || raw
            .chars()
            .any(|c| c == '\\' || c.is_control() || c.is_whitespace())
    {
        return Err(INVALID_URL);
    }
    let mut url = Url::parse(raw).map_err(|_| INVALID_URL)?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]"));
    if !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port() == Some(0)
        || (url.scheme() != "https" && !(local && url.scheme() == "http"))
    {
        return Err(INVALID_URL);
    }
    let base = url.path().trim_end_matches('/');
    let path = if base.ends_with("/chat/completions") {
        base.to_owned()
    } else if base.is_empty() {
        "/v1/chat/completions".to_owned()
    } else {
        format!("{base}/chat/completions")
    };
    url.set_path(&path);
    Ok(url)
}

#[derive(Default, Clone)]
pub(super) struct Profile {
    pub model: String,
    pub custom: String,
    pub sealed: Option<Arc<Vec<u8>>>,
}

impl Profile {
    pub fn set_url(&mut self, input: &str) -> Result<()> {
        let url = custom_url(input)?.to_string();
        if self.custom != url {
            self.sealed = None;
            self.custom = url;
        }
        Ok(())
    }

    pub fn model(&self, provider: Provider) -> Result<&str> {
        let model = self.model.trim();
        if model.is_empty() && provider == Provider::DeepSeek {
            return Ok("deepseek-flash");
        }
        if model.is_empty() || model.len() > 256 || model.chars().any(char::is_control) {
            return Err(INVALID_MODEL);
        }
        Ok(model)
    }
}

#[derive(Default, Clone)]
pub(super) struct Profiles {
    pub index: usize,
    pub source: usize,
    pub target: usize,
    pub items: [Profile; 9],
}

impl Profiles {
    pub fn current(&self) -> (Provider, &Profile) {
        (ALL[self.index], &self.items[self.index])
    }
}

impl Record for Profiles {
    const NAME: &'static str = "translation.dpapi";
    const LIMIT: usize = 1024 * 1024;
    fn encode(&self) -> Option<Vec<u8>> {
        let mut data = json!({"version":1,"provider":ALL[self.index].id(),"source":LANGUAGES[self.source].0,
            "target":LANGUAGES[self.target].0,"profiles":{}});
        for (index, p) in ALL.iter().enumerate() {
            let profile = &self.items[index];
            data["profiles"][p.id()] = json!({
                "model":profile.model, "endpoint":profile.custom, "token":profile.sealed.as_deref()
            });
        }
        protect(&serde_json::to_vec(&data).ok()?, true)
    }
    fn decode(bytes: &[u8]) -> Option<Self> {
        let value: Value = serde_json::from_slice(&protect(bytes, false)?).ok()?;
        if value["version"].as_u64()? != 1 {
            return None;
        }
        let mut profiles = Self {
            index: ALL.iter().position(|p| value["provider"] == p.id())?,
            source: super::language::find(value["source"].as_str()?)?,
            target: super::language::find(value["target"].as_str()?)?,
            ..Default::default()
        };
        for (i, provider) in ALL.iter().enumerate() {
            let entry = &value["profiles"][provider.id()];
            if entry.is_null() {
                continue;
            }
            let model = entry["model"].as_str()?;
            let custom = entry["endpoint"].as_str()?;
            if model.len() > 256 || model.chars().any(char::is_control) {
                return None;
            }
            if !custom.is_empty()
                && (*provider != Provider::Custom || custom_url(custom).ok()?.as_str() != custom)
            {
                return None;
            }
            let sealed = if entry["token"].is_null() {
                None
            } else {
                let bytes: Vec<u8> = serde_json::from_value(entry["token"].clone()).ok()?;
                if bytes.is_empty() || bytes.len() > 16_384 {
                    return None;
                }
                Some(Arc::new(bytes))
            };
            profiles.items[i] = Profile {
                model: model.into(),
                custom: custom.into(),
                sealed,
            };
        }
        Some(profiles)
    }
}

pub(super) struct Token(pub Vec<u8>);
impl Drop for Token {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            unsafe {
                std::ptr::write_volatile(byte, 0);
            }
        }
    }
}
impl Token {
    pub fn validate(&self) -> Result<&str> {
        if self.0.is_empty() || self.0.len() > 8192 || !self.0.iter().all(u8::is_ascii_graphic) {
            return Err(INVALID_KEY);
        }
        std::str::from_utf8(&self.0).map_err(|_| INVALID_KEY)
    }

    pub fn seal(self) -> Result<Arc<Vec<u8>>> {
        self.validate()?;
        protect(&self.0, true).map(Arc::new).ok_or(SAVE_FAILED)
    }

    pub fn open(profile: &Profile) -> Result<Option<Self>> {
        profile
            .sealed
            .as_deref()
            .map(|bytes| protect(bytes, false).map(Self).ok_or(INVALID_KEY))
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nine_services_and_custom_keys_are_isolated() {
        let mut seen = std::collections::HashSet::new();
        for provider in ALL {
            assert!(seen.insert(provider.id()));
            assert_eq!(
                provider.endpoint("https://example.org/v1").unwrap().scheme(),
                "https"
            );
        }
        assert_eq!(seen.len(), 9);
        let mut p = Profile::default();
        p.set_url("https://one.example/v1").unwrap();
        p.sealed = Some(Arc::new(vec![1, 2]));
        p.set_url("https://one.example/v1/chat/completions").unwrap();
        assert!(p.sealed.is_some());
        p.set_url("https://two.example/v1").unwrap();
        assert!(p.sealed.is_none());
        for bad in [
            "file:///tmp/a",
            "http://public.example",
            "https://name@server",
            "https://api.example?key=secret",
            "https://api.example/a#fragment",
            "http://127.0.0.1.example.org/v1",
        ] {
            assert!(custom_url(bad).is_err(), "{bad}");
        }
        assert!(custom_url("http://127.0.0.1:11434/v1").is_ok());
        assert!(Token(b"test\r\nbad".to_vec()).validate().is_err());
    }
}
