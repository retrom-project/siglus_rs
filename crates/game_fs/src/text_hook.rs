//! Engine-agnostic zero-latency `RTXTTHK1` text hook dictionary.
//!
//! Binary layout:
//! - Header (16 bytes):
//!   - `magic`: `b"RTXTTHK1"` (8 bytes)
//!   - `version`: `u32` LE (`== 1`)
//!   - `flags`: `u32` LE (`bit 0 = font_priority`)
//! - 3 sections in order: `speakers`, `by_id`, `by_text`.
//!   Each section starts with `count: u32` LE (`<= 2_000_000`), followed by
//!   `count` pairs of `(key_len: u32 LE, key_utf8, val_len: u32 LE, val_utf8)`
//!   where each string is `<= 1_048_576` bytes. Total payload `<= 64 MiB` with
//!   no trailing bytes.

use std::borrow::Cow;
use std::collections::HashMap;

pub const TEXT_HOOK_MAGIC: &[u8; 8] = b"RTXTTHK1";
pub const TEXT_HOOK_VERSION: u32 = 1;
pub const TEXT_HOOK_FLAG_FONT_PRIORITY: u32 = 1 << 0;

const MAX_TEXT_HOOK_BYTES: usize = 64 * 1024 * 1024;
const MAX_SECTION_ENTRIES: usize = 2_000_000;
const MAX_STRING_BYTES: usize = 1_048_576;

const SPEAKER_PREFIX: char = '\u{3010}'; // 【
const SPEAKER_SUFFIX: char = '\u{3011}'; // 】

#[derive(Clone, Debug, Default)]
pub struct TextHook {
    active: bool,
    font_priority: bool,
    speakers: HashMap<String, String>,
    by_id: HashMap<String, String>,
    by_text: HashMap<String, String>,
}

impl TextHook {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 28 || bytes.len() > MAX_TEXT_HOOK_BYTES {
            return Err(format!(
                "RTXTTHK1 payload size {} is out of bounds",
                bytes.len()
            ));
        }
        if &bytes[..8] != TEXT_HOOK_MAGIC {
            return Err("RTXTTHK1 has invalid magic".to_owned());
        }
        let version = u32::from_le_bytes(bytes[8..12].try_into().expect("4-byte version"));
        if version != TEXT_HOOK_VERSION {
            return Err(format!("RTXTTHK1 unsupported version {version}"));
        }
        let flags = u32::from_le_bytes(bytes[12..16].try_into().expect("4-byte flags"));
        let font_priority = (flags & TEXT_HOOK_FLAG_FONT_PRIORITY) != 0;

        let mut pos = 16usize;
        let speakers = read_section(bytes, &mut pos, "speakers")?;
        let by_id = read_section(bytes, &mut pos, "by_id")?;
        let by_text = read_section(bytes, &mut pos, "by_text")?;
        if pos != bytes.len() {
            return Err(format!(
                "RTXTTHK1 has {} trailing bytes",
                bytes.len() - pos
            ));
        }

        let active = !speakers.is_empty() || !by_id.is_empty() || !by_text.is_empty();
        Ok(Self {
            active,
            font_priority,
            speakers,
            by_id,
            by_text,
        })
    }

    /// Encodes a valid `RTXTTHK1` binary payload.
    pub fn encode(
        font_priority: bool,
        speakers: &[(&str, &str)],
        by_id: &[(&str, &str)],
        by_text: &[(&str, &str)],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(TEXT_HOOK_MAGIC);
        out.extend_from_slice(&TEXT_HOOK_VERSION.to_le_bytes());
        let flags = if font_priority {
            TEXT_HOOK_FLAG_FONT_PRIORITY
        } else {
            0
        };
        out.extend_from_slice(&flags.to_le_bytes());
        for section in [speakers, by_id, by_text] {
            out.extend_from_slice(&(section.len() as u32).to_le_bytes());
            for &(key, val) in section {
                out.extend_from_slice(&(key.len() as u32).to_le_bytes());
                out.extend_from_slice(key.as_bytes());
                out.extend_from_slice(&(val.len() as u32).to_le_bytes());
                out.extend_from_slice(val.as_bytes());
            }
        }
        out
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn font_priority(&self) -> bool {
        self.font_priority
    }

    pub fn resolve_id(&self, id: &str) -> Option<&str> {
        if !self.active {
            return None;
        }
        self.by_id.get(id).map(String::as_str)
    }

    /// Resolves display text: checks `by_text`, then `speakers`, then
    /// `【speaker】` wrapper, then trimmed match (preserving outer whitespace).
    pub fn resolve_text(&self, text: &str) -> Option<String> {
        if !self.active || text.is_empty() {
            return None;
        }
        if let Some(mapped) = self.by_text.get(text) {
            return Some(mapped.clone());
        }
        if let Some(mapped) = self.speakers.get(text) {
            return Some(mapped.clone());
        }
        let (prefix, trimmed, suffix) = split_outer_whitespace(text)?;
        if let Some(inner) = strip_speaker_brackets(trimmed) {
            if let Some(mapped) = self.speakers.get(inner).or_else(|| self.by_text.get(inner)) {
                return Some(format!(
                    "{prefix}{SPEAKER_PREFIX}{mapped}{SPEAKER_SUFFIX}{suffix}"
                ));
            }
        }
        if trimmed != text {
            if let Some(mapped) = self.by_text.get(trimmed) {
                return Some(format!("{prefix}{mapped}{suffix}"));
            }
            if let Some(mapped) = self.speakers.get(trimmed) {
                return Some(format!("{prefix}{mapped}{suffix}"));
            }
        }
        None
    }

    /// Resolves speaker names: checks `speakers`, then `by_text`, then
    /// `【speaker】` wrapper, then trimmed match (preserving outer whitespace).
    pub fn resolve_speaker(&self, name: &str) -> Option<String> {
        if !self.active || name.is_empty() {
            return None;
        }
        if let Some(mapped) = self.speakers.get(name) {
            return Some(mapped.clone());
        }
        if let Some(mapped) = self.by_text.get(name) {
            return Some(mapped.clone());
        }
        let (prefix, trimmed, suffix) = split_outer_whitespace(name)?;
        if let Some(inner) = strip_speaker_brackets(trimmed) {
            if let Some(mapped) = self.speakers.get(inner).or_else(|| self.by_text.get(inner)) {
                return Some(format!(
                    "{prefix}{SPEAKER_PREFIX}{mapped}{SPEAKER_SUFFIX}{suffix}"
                ));
            }
        }
        if trimmed != name {
            if let Some(mapped) = self.speakers.get(trimmed) {
                return Some(format!("{prefix}{mapped}{suffix}"));
            }
            if let Some(mapped) = self.by_text.get(trimmed) {
                return Some(format!("{prefix}{mapped}{suffix}"));
            }
        }
        None
    }

    /// Resolves dialogue that may carry an inline `【speaker】body` prefix (as
    /// used by RealLive text streams). Tries full-line matching first, then
    /// translates speaker and body independently when split.
    pub fn resolve_text_with_speaker_prefix(&self, text: &str) -> Option<String> {
        if !self.active || text.is_empty() {
            return None;
        }
        if let Some(mapped) = self.resolve_text(text) {
            return Some(mapped);
        }
        let (prefix, trimmed, suffix) = split_outer_whitespace(text)?;
        let after_open = trimmed.strip_prefix(SPEAKER_PREFIX)?;
        let close_pos = after_open.find(SPEAKER_SUFFIX)?;
        let speaker_raw = &after_open[..close_pos];
        let rest = &after_open[close_pos + SPEAKER_SUFFIX.len_utf8()..];
        if rest.is_empty() {
            return None;
        }
        let speaker_mapped = self.resolve_speaker(speaker_raw);
        let rest_mapped = self.resolve_text(rest);
        if speaker_mapped.is_none() && rest_mapped.is_none() {
            return None;
        }
        let speaker = speaker_mapped.as_deref().unwrap_or(speaker_raw);
        let body = rest_mapped.as_deref().unwrap_or(rest);
        Some(format!(
            "{prefix}{SPEAKER_PREFIX}{speaker}{SPEAKER_SUFFIX}{body}{suffix}"
        ))
    }

    pub fn translate_text<'a>(&self, text: &'a str) -> Cow<'a, str> {
        match self.resolve_text(text) {
            Some(mapped) => Cow::Owned(mapped),
            None => Cow::Borrowed(text),
        }
    }

    pub fn translate_speaker<'a>(&self, name: &'a str) -> Cow<'a, str> {
        match self.resolve_speaker(name) {
            Some(mapped) => Cow::Owned(mapped),
            None => Cow::Borrowed(name),
        }
    }
}

fn split_outer_whitespace(text: &str) -> Option<(&str, &str, &str)> {
    let trimmed_start = text.trim_start();
    if trimmed_start.is_empty() {
        return None;
    }
    let leading_len = text.len() - trimmed_start.len();
    let trimmed_end = text.trim_end();
    let trailing_start = trimmed_end.len();
    Some((
        &text[..leading_len],
        &text[leading_len..trailing_start],
        &text[trailing_start..],
    ))
}

fn strip_speaker_brackets(text: &str) -> Option<&str> {
    text.strip_prefix(SPEAKER_PREFIX)
        .and_then(|rest| rest.strip_suffix(SPEAKER_SUFFIX))
}

fn read_section(
    bytes: &[u8],
    pos: &mut usize,
    label: &str,
) -> Result<HashMap<String, String>, String> {
    if *pos + 4 > bytes.len() {
        return Err(format!("RTXTTHK1 truncated reading {label} count"));
    }
    let count =
        u32::from_le_bytes(bytes[*pos..*pos + 4].try_into().expect("4-byte count")) as usize;
    *pos += 4;
    if count > MAX_SECTION_ENTRIES {
        return Err(format!(
            "RTXTTHK1 {label} entry count {count} exceeds limit"
        ));
    }
    let max_possible = bytes.len().saturating_sub(*pos) / 8;
    let mut map = HashMap::with_capacity(count.min(max_possible));
    for index in 0..count {
        let key = read_utf8_string(bytes, pos, label, index)?;
        let value = read_utf8_string(bytes, pos, label, index)?;
        map.insert(key, value);
    }
    Ok(map)
}

fn read_utf8_string(
    bytes: &[u8],
    pos: &mut usize,
    label: &str,
    index: usize,
) -> Result<String, String> {
    if *pos + 4 > bytes.len() {
        return Err(format!(
            "RTXTTHK1 truncated reading {label}[{index}] length"
        ));
    }
    let len = u32::from_le_bytes(bytes[*pos..*pos + 4].try_into().expect("4-byte len")) as usize;
    *pos += 4;
    if len > MAX_STRING_BYTES {
        return Err(format!(
            "RTXTTHK1 {label}[{index}] exceeds string byte limit"
        ));
    }
    let end = pos
        .checked_add(len)
        .ok_or_else(|| format!("RTXTTHK1 offset overflow in {label}[{index}]"))?;
    if end > bytes.len() {
        return Err(format!("RTXTTHK1 {label}[{index}] extends past payload end"));
    }
    let text = std::str::from_utf8(&bytes[*pos..end])
        .map_err(|err| format!("RTXTTHK1 {label}[{index}] is invalid UTF-8: {err}"))?;
    *pos = end;
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_resolves_text_and_speaker_rules() {
        let payload = TextHook::encode(
            true,
            &[("アリス", "爱丽丝"), ("共通", "角色-共通")],
            &[("10", "按ID")],
            &[
                ("おはよう", "早上好"),
                ("共通", "文本-共通"),
                ("選択肢A", "选项A"),
            ],
        );
        let hook = TextHook::parse(&payload).expect("valid RTXTTHK1");
        assert!(hook.is_active());
        assert!(hook.font_priority());
        assert_eq!(hook.resolve_id("10"), Some("按ID"));

        // resolve_text prioritizes by_text over speakers.
        assert_eq!(hook.resolve_text("おはよう").as_deref(), Some("早上好"));
        assert_eq!(hook.resolve_text("共通").as_deref(), Some("文本-共通"));
        assert_eq!(hook.resolve_text("アリス").as_deref(), Some("爱丽丝"));
        assert_eq!(hook.resolve_text("【アリス】").as_deref(), Some("【爱丽丝】"));
        // Leading/trailing whitespace is preserved on trimmed matches.
        assert_eq!(
            hook.resolve_text("  おはよう\n").as_deref(),
            Some("  早上好\n")
        );
        assert_eq!(
            hook.resolve_text(" 【アリス】 ").as_deref(),
            Some(" 【爱丽丝】 ")
        );
        assert_eq!(hook.resolve_text("untouched"), None);
        assert_eq!(hook.resolve_text("   "), None);

        // resolve_speaker prioritizes speakers over by_text.
        assert_eq!(hook.resolve_speaker("アリス").as_deref(), Some("爱丽丝"));
        assert_eq!(hook.resolve_speaker("共通").as_deref(), Some("角色-共通"));
        assert_eq!(hook.resolve_speaker("選択肢A").as_deref(), Some("选项A"));
        assert_eq!(
            hook.resolve_speaker("【アリス】").as_deref(),
            Some("【爱丽丝】")
        );
        assert_eq!(
            hook.resolve_speaker("\u{3000}アリス ").as_deref(),
            Some("\u{3000}爱丽丝 ")
        );
        assert_eq!(hook.resolve_speaker("unknown"), None);
    }

    #[test]
    fn resolves_inline_speaker_prefixed_dialogue() {
        let payload = TextHook::encode(
            false,
            &[("鈴", "铃")],
            &[],
            &[
                ("「おはよう」", "「早上好」"),
                ("【鈴】「特別」", "【铃】「特别」"),
            ],
        );
        let hook = TextHook::parse(&payload).expect("valid RTXTTHK1");
        assert!(!hook.font_priority());

        // Full match takes precedence.
        assert_eq!(
            hook.resolve_text_with_speaker_prefix("【鈴】「特別」")
                .as_deref(),
            Some("【铃】「特别」")
        );
        // Split speaker + body translation.
        assert_eq!(
            hook.resolve_text_with_speaker_prefix("【鈴】「おはよう」")
                .as_deref(),
            Some("【铃】「早上好」")
        );
        // Speaker-only match still translates prefix.
        assert_eq!(
            hook.resolve_text_with_speaker_prefix("【鈴】「未訳」")
                .as_deref(),
            Some("【铃】「未訳」")
        );
        // Unmatched leaves None.
        assert_eq!(
            hook.resolve_text_with_speaker_prefix("【不明】「未訳」"),
            None
        );
    }

    #[test]
    fn rejects_malformed_rtxtthk1_payloads() {
        assert!(TextHook::parse(b"SHORT").is_err());

        let mut bad_magic = TextHook::encode(false, &[], &[], &[]);
        bad_magic[0] = b'X';
        assert!(TextHook::parse(&bad_magic).is_err());

        let mut bad_version = TextHook::encode(false, &[], &[], &[]);
        bad_version[8..12].copy_from_slice(&2u32.to_le_bytes());
        assert!(TextHook::parse(&bad_version).is_err());

        let mut trailing = TextHook::encode(false, &[], &[], &[]);
        trailing.push(0);
        assert!(TextHook::parse(&trailing).is_err());

        let mut truncated = TextHook::encode(false, &[("a", "b")], &[], &[]);
        truncated.pop();
        assert!(TextHook::parse(&truncated).is_err());

        let mut invalid_utf8 = TextHook::encode(false, &[("a", "b")], &[], &[]);
        let last = invalid_utf8.len() - 1;
        invalid_utf8[last] = 0xFF;
        assert!(TextHook::parse(&invalid_utf8).is_err());

        let mut huge_count = TextHook::encode(false, &[], &[], &[]);
        huge_count[16..20].copy_from_slice(&((MAX_SECTION_ENTRIES as u32) + 1).to_le_bytes());
        assert!(TextHook::parse(&huge_count).is_err());

        // Empty table with font_priority=true is valid, inactive, and preserves flag.
        let font_only = TextHook::encode(true, &[], &[], &[]);
        let parsed = TextHook::parse(&font_only).expect("valid empty font-priority table");
        assert!(!parsed.is_active());
        assert!(parsed.font_priority());
    }
}
