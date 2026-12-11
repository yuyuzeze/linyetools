//! Timestamp and duration helpers that stay byte-compatible with the .NET version's storage.
//!
//! * Instants are `DateTimeOffset.ToString("O")`: `2026-12-11T19:20:00.1234567+09:00` (seven
//!   fractional digits, numeric offset — never `Z`).
//! * Media offsets are .NET `TimeSpan` ticks (100 ns units) in the database.

use chrono::{DateTime, FixedOffset, Local, SecondsFormat, Utc};
use std::time::Duration;

/// A wall-clock instant with its UTC offset (the .NET `DateTimeOffset`).
pub type Instant = DateTime<FixedOffset>;

pub const TICKS_PER_SECOND: i64 = 10_000_000;

/// Now, in the local offset (what `DateTimeOffset.Now` gives).
pub fn now_local() -> Instant {
    Local::now().fixed_offset()
}

/// Now, in UTC with a `+00:00` offset (what `DateTimeOffset.UtcNow` gives).
pub fn now_utc() -> Instant {
    Utc::now().fixed_offset()
}

/// Formats like .NET round-trip "O": seven fractional digits and a `+hh:mm` offset.
pub fn to_iso(value: &Instant) -> String {
    use chrono::Timelike;
    // chrono has %.3f/%.6f/%.9f only; .NET writes seven digits (100 ns ticks).
    let ticks = value.nanosecond() % 1_000_000_000 / 100;
    format!("{}.{ticks:07}{}", value.format("%Y-%m-%dT%H:%M:%S"), value.format("%:z"))
}

/// Parses the .NET "O" format (and any RFC 3339 timestamp, including a `Z` suffix).
pub fn parse_iso(value: &str) -> Option<Instant> {
    DateTime::parse_from_rfc3339(value.trim()).ok()
}

/// RFC 3339 with milliseconds, for JSON the UI reads.
pub fn to_display_iso(value: &Instant) -> String {
    value.to_rfc3339_opts(SecondsFormat::Millis, false)
}

pub fn duration_to_ticks(d: Duration) -> i64 {
    (d.as_nanos() / 100).min(i64::MAX as u128) as i64
}

pub fn ticks_to_duration(ticks: i64) -> Duration {
    Duration::from_nanos(ticks.max(0) as u64 * 100)
}

/// `HH:mm:ss`, hours not wrapped at 24 (transcript.txt).
pub fn clock(d: Duration) -> String {
    let total = d.as_secs();
    format!("{:02}:{:02}:{:02}", total / 3600, (total / 60) % 60, total % 60)
}

/// `HH:mm:ss,fff` (SRT).
pub fn srt_time(d: Duration) -> String {
    format!("{},{:03}", clock(d), d.subsec_millis())
}

/// Seconds rounded to three decimals the way `Math.Round(x, 3)` does (banker's rounding on ties is
/// irrelevant at tick precision).
pub fn seconds_3(d: Duration) -> f64 {
    (d.as_secs_f64() * 1000.0).round() / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_round_trips_dotnet_format() {
        let s = "2026-12-11T19:20:00.1234567+09:00";
        let v = parse_iso(s).unwrap();
        assert_eq!(to_iso(&v), s);
        let utc = parse_iso("2026-01-02T03:04:05.0000000+00:00").unwrap();
        assert_eq!(to_iso(&utc), "2026-01-02T03:04:05.0000000+00:00");
        assert!(parse_iso("2026-01-02T03:04:05Z").is_some());
    }

    #[test]
    fn ticks_and_clock() {
        let d = Duration::from_millis(3_723_456);
        assert_eq!(duration_to_ticks(d), 37_234_560_000);
        assert_eq!(ticks_to_duration(37_234_560_000), d);
        assert_eq!(clock(d), "01:02:03");
        assert_eq!(srt_time(d), "01:02:03,456");
        assert_eq!(clock(Duration::from_secs(90_000)), "25:00:00");
    }
}
