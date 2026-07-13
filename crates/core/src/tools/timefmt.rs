//! Shared time humanising used by `jwt.decode` and `time.convert`: a UTC
//! wall-clock string plus a coarse "N units ago / in N units" relative phrase.

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};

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

/// Parse a human-written date/time into UTC, trying an ordered format table after
/// trimming; `None` if nothing matches. Covers the pasted-clipboard and email
/// forms that `from_date`'s strict ISO set rejects.
///
/// A naive parse (no offset) is read as UTC, matching `from_date`'s existing
/// convention for `%Y-%m-%d %H:%M:%S`.
pub fn parse_human(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();

    // RFC2822 carries its own offset; honour it rather than assuming UTC.
    if let Ok(dt) = DateTime::parse_from_rfc2822(s) {
        return Some(dt.with_timezone(&Utc));
    }
    for fmt in DATETIME_FORMATS {
        if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(Utc.from_utc_datetime(&naive));
        }
    }
    for fmt in DATE_FORMATS {
        if let Ok(date) = NaiveDate::parse_from_str(s, fmt) {
            return Some(Utc.from_utc_datetime(&date.and_hms_opt(0, 0, 0)?));
        }
    }
    None
}

// `%B`, not `%b`: chrono's long-month specifier parses both the abbreviation and
// the full name ("Jul" and "July"), whereas `%b` accepts only the abbreviation —
// so a single entry covers both spellings. Month names match case-insensitively.
const DATETIME_FORMATS: &[&str] = &[
    "%B %d, %Y %I:%M:%S %p",
    "%B %d, %Y %I:%M %p",
    "%B %d, %Y, %I:%M:%S %p", // macOS copies the year with a trailing comma
    "%B %d, %Y, %I:%M %p",
    "%B %d, %Y %H:%M",
    "%d %B %Y %I:%M:%S %p",
    "%d %B %Y %I:%M %p",
    "%d %B %Y, %I:%M %p",
    "%d %B %Y %H:%M",
    "%Y-%m-%d %H:%M",
    // Slash dates are month-first only; day-first is ambiguous against these.
    "%m/%d/%Y %I:%M %p",
    "%m/%d/%Y %H:%M",
];

const DATE_FORMATS: &[&str] = &["%B %d, %Y", "%d %B %Y", "%m/%d/%Y"];
