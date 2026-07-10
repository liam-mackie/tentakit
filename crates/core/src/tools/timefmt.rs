//! Shared time humanising used by `jwt.decode` and `time.convert`: a UTC
//! wall-clock string plus a coarse "N units ago / in N units" relative phrase.

use chrono::{DateTime, Utc};

/// "2018-01-18 01:30 UTC".
pub fn utc(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%d %H:%M UTC").to_string()
}

/// Relative to now, generic wording: "8 years ago", "in 2 hours", "just now".
pub fn relative(dt: DateTime<Utc>) -> String {
    let secs = dt.signed_duration_since(Utc::now()).num_seconds();
    match magnitude(secs) {
        None => "just now".into(),
        Some(mag) if secs >= 0 => format!("in {mag}"),
        Some(mag) => format!("{mag} ago"),
    }
}

/// Relative to now, expiry wording: "expires in 2 hours", "expired 3 years ago".
pub fn expiry(dt: DateTime<Utc>) -> String {
    let secs = dt.signed_duration_since(Utc::now()).num_seconds();
    match magnitude(secs) {
        None => "expires now".into(),
        Some(mag) if secs >= 0 => format!("expires in {mag}"),
        Some(mag) => format!("expired {mag} ago"),
    }
}

/// Largest whole unit of a signed-second delta, e.g. "2 hours". `None` under a
/// second so callers can say "just now".
fn magnitude(secs: i64) -> Option<String> {
    let s = secs.unsigned_abs();
    const UNITS: &[(u64, &str)] = &[
        (31_536_000, "year"),
        (2_592_000, "month"),
        (86_400, "day"),
        (3_600, "hour"),
        (60, "minute"),
        (1, "second"),
    ];
    for &(size, name) in UNITS {
        if s >= size {
            let n = s / size;
            return Some(if n == 1 { format!("1 {name}") } else { format!("{n} {name}s") });
        }
    }
    None
}
