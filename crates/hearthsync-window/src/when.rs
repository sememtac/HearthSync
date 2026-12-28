//! Times as the window shows them, in this computer's local time.

use time::{OffsetDateTime, UtcOffset};

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// Unix seconds.
pub fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

fn local(t: i64) -> Option<OffsetDateTime> {
    let utc = OffsetDateTime::from_unix_timestamp(t).ok()?;
    Some(utc.to_offset(UtcOffset::local_offset_at(utc).unwrap_or(UtcOffset::UTC)))
}

/// "just now", "5 min ago", "3 h ago", or, a day on, the date.
pub fn ago(t: i64, now: i64) -> String {
    // The time is the storage's word, so any value is taken (no overflow).
    let s = now.saturating_sub(t).max(0);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86400 => format!("{} h ago", s / 3600),
        _ => date(t),
    }
}

/// "12/23/2026".
pub fn date(t: i64) -> String {
    local(t).map(|d| format!("{}/{}/{}", u8::from(d.month()), d.day(), d.year())).unwrap_or_default()
}

/// "Dec 26, 2026, 3:04 PM".
pub fn long_date(t: i64) -> String {
    let Some(d) = local(t) else { return String::new() };
    let (hour, pm) = match d.hour() {
        0 => (12, false),
        h @ 1..=11 => (h, false),
        12 => (12, true),
        h => (h - 12, true),
    };
    format!("{} {}, {}, {}:{:02} {}", MONTHS[u8::from(d.month()) as usize - 1], d.day(), d.year(), hour, d.minute(), if pm { "PM" } else { "AM" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ago_counts_up_then_gives_the_date() {
        let now = 1_800_000_000;
        assert_eq!(ago(now - 5, now), "just now");
        assert_eq!(ago(now - 600, now), "10 min ago");
        assert_eq!(ago(now - 3 * 3600, now), "3 h ago");
        assert_eq!(ago(now - 2 * 86400, now), date(now - 2 * 86400));
        assert!(long_date(now).contains(", 2027, "), "{}", long_date(now));
    }

    #[test]
    fn any_time_from_the_storage_is_taken() {
        let now = 1_800_000_000;
        assert_eq!(ago(i64::MAX, now), "just now");
        assert_eq!(ago(i64::MIN, now), date(i64::MIN));
        assert_eq!(long_date(i64::MIN), "");
    }
}
