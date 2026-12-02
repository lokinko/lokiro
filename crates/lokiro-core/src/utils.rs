//! Shared string, JSON, and SHA-256 helpers reused across all Lokiro crates.

use std::fmt::Write as _;

use serde_json::Value;
use sha2::{Digest, Sha256};

/// Computes the lowercase 64-char hex SHA-256 digest of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for byte in digest { let _ = write!(&mut out, "{byte:02x}"); }
    out
}

/// Returns a deterministic `<= 8`-char sanitized ID prefix (or `"default"` if empty).
pub fn short_id(id: &str) -> String {
    let cleaned: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(8).collect();
    let trimmed = cleaned.trim_matches(|c| c == '-' || c == '_');
    if trimmed.is_empty() { "default".to_string() } else { trimmed.to_string() }
}

/// Truncates `input` at a UTF-8 char boundary to at most `max_bytes`, appending `suffix` when shortened.
pub fn truncate_utf8_bytes(input: &str, max_bytes: usize, suffix: &str) -> String {
    if input.len() <= max_bytes { return input.to_string(); }
    let budget = if max_bytes <= suffix.len() { max_bytes } else { max_bytes - suffix.len() };
    let mut end = budget.min(input.len());
    while end > 0 && !input.is_char_boundary(end) { end -= 1; }
    if max_bytes <= suffix.len() { return input[..end].to_string(); }
    let mut out = String::with_capacity(end + suffix.len());
    out.push_str(&input[..end]);
    out.push_str(suffix);
    out
}

/// Truncates `s` to at most `max_chars` Unicode scalar values, appending `"..."` if shortened.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars { return s.to_string(); }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push_str("...");
    out
}

/// Reads a trimmed, non-empty string property `key` from a `serde_json::Value`.
pub fn read_nonempty_json_str(val: &Value, key: &str) -> Option<String> {
    val.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string)
}

/// Reads the first trimmed, non-empty string property matching any key in `keys`.
pub fn read_first_nonempty_json_str(val: &Value, keys: &[&str]) -> Option<String> { keys.iter().find_map(|k| read_nonempty_json_str(val, k)) }
