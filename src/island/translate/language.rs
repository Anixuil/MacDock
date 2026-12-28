//! The translation language list is independent of the interface locale.
//! Auto uses Windows Extended Linguistic Services locally. No snippets are
//! submitted for language detection.
use windows::Win32::Globalization::*;

pub(super) const LANGUAGES: &[(&str, &str)] = &[
    ("auto", "Automatic"),
    ("zh-CN", "简体中文"),
    ("zh-TW", "繁體中文"),
    ("en", "English"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("es", "Español"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("it", "Italiano"),
    ("pt", "Português"),
    ("ru", "Русский"),
    ("uk", "Українська"),
    ("ar", "العربية"),
    ("hi", "हिन्दी"),
    ("id", "Bahasa Indonesia"),
    ("vi", "Tiếng Việt"),
    ("th", "ไทย"),
    ("tr", "Türkçe"),
    ("nl", "Nederlands"),
    ("pl", "Polski"),
    ("ms", "Bahasa Melayu"),
    ("sv", "Svenska"),
    ("cs", "Čeština"),
    ("fa", "فارسی"),
    ("he", "עברית"),
];

pub(super) fn find(code: &str) -> Option<usize> {
    LANGUAGES
        .iter()
        .position(|&(name, _)| name.eq_ignore_ascii_case(code))
}

pub(super) fn name(index: usize) -> &'static str {
    crate::i18n::t(LANGUAGES.get(index).unwrap_or(&LANGUAGES[0]).1)
}

fn normalized(raw: &str) -> Option<usize> {
    let lower = raw.to_ascii_lowercase();
    let code = match lower.as_str() {
        "zh-hant" | "zh-hk" | "zh-tw" | "zh-mo" => "zh-TW",
        "zh" | "zh-hans" | "zh-cn" | "zh-sg" => "zh-CN",
        "iw" => "he",
        _ => lower.split('-').next()?,
    };
    find(code).filter(|&n| n != 0)
}

fn windows_language(text: &str) -> Option<usize> {
    let sample: Vec<u16> = text
        .chars()
        .take(2048)
        .collect::<String>()
        .encode_utf16()
        .collect();
    if sample.is_empty() {
        return None;
    }
    let mut guid = ELS_GUID_LANGUAGE_DETECTION;
    let options = MAPPING_ENUM_OPTIONS {
        Size: std::mem::size_of::<MAPPING_ENUM_OPTIONS>(),
        pGuid: &mut guid,
        ..Default::default()
    };
    let mut info = std::ptr::null_mut();
    let mut count = 0;
    let mut bag = MAPPING_PROPERTY_BAG {
        Size: std::mem::size_of::<MAPPING_PROPERTY_BAG>(),
        ..Default::default()
    };
    // ELS returns a service-owned MULTI_SZ (UTF-16) for each reported range.
    // Copy only the most likely language from the longest range before freeing.
    unsafe {
        MappingGetServices(Some(&options), &mut info, &mut count).ok()?;
        if info.is_null() {
            return None;
        }
        let mut best = None;
        if count > 0 && MappingRecognizeText(info, &sample, 0, None, &mut bag).is_ok() {
            if !bag.prgResultRanges.is_null() && (1..=2048).contains(&bag.dwRangesCount) {
                let ranges = std::slice::from_raw_parts(bag.prgResultRanges, bag.dwRangesCount as usize);
                if let Some(r) = ranges
                    .iter()
                    .max_by_key(|r| r.dwEndIndex.saturating_sub(r.dwStartIndex))
                {
                    if !r.pData.is_null() && (2..=8192).contains(&r.dwDataSize) {
                        let raw = std::slice::from_raw_parts(r.pData.cast::<u8>(), r.dwDataSize as usize);
                        let code = raw
                            .chunks_exact(2)
                            .map(|a| u16::from_le_bytes([a[0], a[1]]))
                            .take_while(|c| *c != 0)
                            .collect::<Vec<_>>();
                        best = String::from_utf16(&code).ok().as_deref().and_then(normalized);
                    }
                }
            }
            let _ = MappingFreePropertyBag(&bag);
        }
        let _ = MappingFreeServices(info);
        best
    }
}

fn fallback(text: &str) -> Option<usize> {
    let mut han = 0;
    let mut latin = 0;
    for c in text.chars().take(2048) {
        match c {
            '\u{3040}'..='\u{30ff}' => return find("ja"),
            '\u{ac00}'..='\u{d7af}' => return find("ko"),
            '\u{0590}'..='\u{05ff}' => return find("he"),
            '\u{0e00}'..='\u{0e7f}' => return find("th"),
            '\u{3400}'..='\u{9fff}' => han += 1,
            'a'..='z' | 'A'..='Z' => latin += 1,
            _ => {}
        }
    }
    if han > 0 && han * 3 >= latin {
        find("zh-CN")
    } else if latin > 0 && text.is_ascii() {
        find("en")
    } else {
        None
    }
}

pub(super) fn direction(source: usize, target: usize, text: &str) -> (usize, usize) {
    let from = if source == 0 {
        windows_language(text).or_else(|| fallback(text)).unwrap_or(0)
    } else {
        source
    };
    let to = if target != 0 {
        target
    } else {
        match from {
            1 | 2 => 3,
            _ => 1,
        }
    };
    (from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_language_codes_are_unique_and_recognize_common_aliases() {
        assert_eq!(LANGUAGES.len(), 26);
        for (i, &(code, _)) in LANGUAGES.iter().enumerate() {
            assert_eq!(find(code), Some(i));
        }
        assert_eq!(normalized("zh-Hant"), find("zh-TW"));
        assert_eq!(normalized("en-US"), find("en"));
        assert_eq!(fallback("示例"), find("zh-CN"));
        assert_eq!(fallback("日本語の例"), find("ja"));
        assert_eq!(direction(1, 0, "input"), (1, 3));
        assert_eq!(direction(6, 0, "input"), (6, 1));
    }
}
