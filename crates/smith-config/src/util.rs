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
}
