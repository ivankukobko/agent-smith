//! Small shared helpers (time, hex formatting, UTF-8 truncation) used across crates.

use std::time::{SystemTime, UNIX_EPOCH};

/// Lowercase hexadecimal encoding of `bytes`.
pub fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// The byte index of the UTF-8 character boundary at or before `max_bytes` (clamped to `s.len()`).
pub fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    let mut i = max_bytes.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The byte index of the UTF-8 character boundary at or after `min_bytes` (clamped to `s.len()`).
pub fn ceil_char_boundary(s: &str, min_bytes: usize) -> usize {
    let mut i = min_bytes.min(s.len());
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Truncates `s` in place to at most `max_bytes` bytes on a UTF-8 boundary, appending `…` if cut.
pub fn truncate_bytes(s: &mut String, max_bytes: usize) {
    if s.len() > max_bytes {
        let cut = floor_char_boundary(s, max_bytes);
        s.truncate(cut);
        s.push('…');
    }
}

/// Returns `s` shortened to at most `max_chars` Unicode scalar values, appending `…` if cut.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

/// Current Unix timestamp in whole seconds (0 if the system clock precedes the epoch).
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Current Unix timestamp in milliseconds (0 if the system clock precedes the epoch).
pub fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

/// Current Unix timestamp in milliseconds, saturated to `u64`.
pub fn now_millis_u64() -> u64 {
    u64::try_from(now_millis()).unwrap_or(u64::MAX)
}

/// Current Unix timestamp in nanoseconds (0 if the system clock precedes the epoch).
pub fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_timestamps_are_positive_and_consistent() {
        let secs = now_secs();
        let millis = now_millis();
        let millis_u64 = now_millis_u64();
        let nanos = now_nanos();
        assert!(secs > 1_700_000_000);
        assert!(millis >= u128::from(secs) * 1_000);
        assert!(u128::from(millis_u64) >= u128::from(secs) * 1_000);
        assert!(nanos >= millis * 1_000_000);
    }

    #[test]
    fn hex_encode_formats_lowercase_bytes() {
        assert_eq!(hex_encode(&[]), "");
        assert_eq!(hex_encode(&[0x00, 0x0a, 0xff]), "000aff");
    }

    #[test]
    fn char_boundary_and_truncation_helpers() {
        let s = "a🦀b";
        assert_eq!(floor_char_boundary(s, 0), 0);
        assert_eq!(floor_char_boundary(s, 1), 1);
        assert_eq!(floor_char_boundary(s, 2), 1);
        assert_eq!(floor_char_boundary(s, 4), 1);
        assert_eq!(floor_char_boundary(s, 5), 5);
        assert_eq!(floor_char_boundary(s, 99), s.len());

        assert_eq!(ceil_char_boundary(s, 0), 0);
        assert_eq!(ceil_char_boundary(s, 1), 1);
        assert_eq!(ceil_char_boundary(s, 2), 5);
        assert_eq!(ceil_char_boundary(s, 5), 5);
        assert_eq!(ceil_char_boundary(s, 99), s.len());

        let mut buf = s.to_owned();
        truncate_bytes(&mut buf, 6);
        assert_eq!(buf, "a🦀b");
        truncate_bytes(&mut buf, 4);
        assert_eq!(buf, "a…");

        assert_eq!(truncate_chars("", 3), "");
        assert_eq!(truncate_chars("abc", 3), "abc");
        assert_eq!(truncate_chars("a🦀bc", 2), "a🦀…");
        assert_eq!(truncate_chars("abcd", 0), "…");
    }
}
