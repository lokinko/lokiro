//! Shared string, JSON, and SHA-256 helpers reused across all Lokiro crates.

use serde_json::Value;
use sha2::{Digest, Sha256};

/// Computes the lowercase 64-char hex SHA-256 digest of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

/// Returns a deterministic `<= 8`-char sanitized ID prefix (or `"default"` if empty).
pub fn short_id(id: &str) -> String {
    let cleaned: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(8).collect();
    let trimmed = cleaned.trim_matches(|c| c == '-' || c == '_');
    if trimmed.is_empty() { "default".to_string() } else { trimmed.to_string() }
}

/// Truncates `input` at a UTF-8 char boundary to at most `max_bytes`, appending `suffix` when shortened.
pub fn truncate_utf8_bytes(input: &str, max_bytes: usize, suffix: &str) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    if max_bytes <= suffix.len() {
        return input[..input.floor_char_boundary(max_bytes)].to_string();
    }
    let end = input.floor_char_boundary(max_bytes - suffix.len());
    format!("{}{suffix}", &input[..end])
}

/// Truncates `s` to at most `max_chars` Unicode scalar values, appending `"..."` if shortened.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push_str("...");
    out
}

/// Returns `Some(trimmed)` when `s` contains non-whitespace characters.
pub fn trim_nonempty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|v| !v.is_empty())
}

/// Owned variant of [`trim_nonempty`].
pub fn trim_nonempty_owned(s: Option<String>) -> Option<String> {
    trim_nonempty(s.as_deref()).map(ToOwned::to_owned)
}

/// Reads a trimmed, non-empty string property `key` from a `serde_json::Value`.
pub fn read_nonempty_json_str(val: &Value, key: &str) -> Option<String> {
    trim_nonempty(val.get(key).and_then(Value::as_str)).map(ToOwned::to_owned)
}

/// Reads the first trimmed, non-empty string property matching any key in `keys`.
pub fn read_first_nonempty_json_str(val: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| read_nonempty_json_str(val, k))
}
