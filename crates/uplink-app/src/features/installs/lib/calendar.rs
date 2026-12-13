//! Calendar helpers in a fixed UTC offset.
//!
//! All bucket and day boundaries are computed against one [`UtcOffset`], so the same offset must be
//! used for the chart axis, the buckets and the day grouping. Offsets are fixed: a daylight-saving
//! change inside the shown range is not modelled.

use crate::format::time::format_clock;
use time::{Date, Month, OffsetDateTime, UtcOffset};

pub const SECOND_MS: i64 = 1_000;
pub const MINUTE_MS: i64 = 60 * SECOND_MS;
pub const HOUR_MS: i64 = 60 * MINUTE_MS;
pub const DAY_MS: i64 = 24 * HOUR_MS;

/// Offset used for every label and boundary on the installs screen: the machine's local offset,
/// the same one the chart axis uses.
pub fn display_offset() -> UtcOffset {
    crate::format::time::LocalOffset::current()
}

/// Offset in milliseconds.
pub fn offset_ms(offset: UtcOffset) -> i64 {
    i64::from(offset.whole_seconds()) * SECOND_MS
}

/// Start of the `step_ms`-long local window containing `ts`.
pub fn floor_to(ts: i64, step_ms: i64, offset: UtcOffset) -> i64 {
    let shift = offset_ms(offset);
    (ts + shift).div_euclid(step_ms) * step_ms - shift
}

fn date_time(ts: i64, offset: UtcOffset) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ts) * 1_000_000)
        .unwrap_or(OffsetDateTime::UNIX_EPOCH)
        .to_offset(offset)
}

/// Local calendar date of `ts`.
pub fn local_date(ts: i64, offset: UtcOffset) -> Date {
    date_time(ts, offset).date()
}

/// `YYYY-MM-DD` of `ts`.
pub fn date_key(ts: i64, offset: UtcOffset) -> String {
    let date = local_date(ts, offset);
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

/// `September 15, 2026`.
pub fn day_label(ts: i64, offset: UtcOffset) -> String {
    let date = local_date(ts, offset);
    format!("{} {}, {}", date.month(), date.day(), date.year())
}

/// `YYYY-MM-DD HH:MM:SS`, used in exports, so always 24-hour.
pub fn format_date_time(ts: i64, offset: UtcOffset) -> String {
    let t = date_time(ts, offset);
    format!(
        "{} {:02}:{:02}:{:02}",
        date_key(ts, offset),
        t.hour(),
        t.minute(),
        t.second()
    )
}

/// `2026-09-15 14:05:00` or `2026-09-15 2:05:00 PM`, following the clock style; on-screen
/// counterpart of the always 24-hour [`format_date_time`].
pub fn format_date_clock(ts: i64, offset: UtcOffset) -> String {
    format!(
        "{} {}",
        date_key(ts, offset),
        format_clock(date_time(ts, offset), true)
    )
}

/// `14:05:00` or `2:05:00 PM`, following the clock style.
pub fn format_time(ts: i64, offset: UtcOffset) -> String {
    format_clock(date_time(ts, offset), true)
}

/// `Sep 15, 14:05` or `Sep 15, 2:05 PM`, used for brush selection bounds.
pub fn format_short(ts: i64, offset: UtcOffset) -> String {
    let dt = date_time(ts, offset);
    let month = dt.month().to_string();
    let abbreviated = month.get(..3).unwrap_or(&month);
    format!("{abbreviated} {}, {}", dt.day(), format_clock(dt, false))
}

/// Parses `YYYY-MM-DD` into the local midnight that starts that day.
pub fn parse_day_start(input: &str, offset: UtcOffset) -> Option<i64> {
    let mut parts = input.trim().split('-');
    let year: i32 = parts.next()?.parse().ok()?;
    let month: u8 = parts.next()?.parse().ok()?;
    let day: u8 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let date = Date::from_calendar_date(year, Month::try_from(month).ok()?, day).ok()?;
    let midnight = date.with_hms(0, 0, 0).ok()?.assume_offset(offset);
    Some(midnight.unix_timestamp() * SECOND_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_day_starts_in_the_offset() {
        let utc = parse_day_start("1970-01-02", UtcOffset::UTC).unwrap();
        assert_eq!(utc, DAY_MS);
        let plus = UtcOffset::from_hms(5, 30, 0).unwrap();
        assert_eq!(
            parse_day_start("1970-01-02", plus).unwrap(),
            DAY_MS - 19_800_000
        );
    }

    #[test]
    fn rejects_malformed_dates() {
        for bad in [
            "",
            "2026",
            "2026-13-01",
            "2026-02-30",
            "2026-01-01-01",
            "a-b-c",
        ] {
            assert_eq!(parse_day_start(bad, UtcOffset::UTC), None, "{bad}");
        }
    }

    #[test]
    fn formats_labels() {
        let ts =
            parse_day_start("2026-09-15", UtcOffset::UTC).unwrap() + 14 * HOUR_MS + 5 * MINUTE_MS;
        assert_eq!(date_key(ts, UtcOffset::UTC), "2026-09-15");
        assert_eq!(day_label(ts, UtcOffset::UTC), "September 15, 2026");
        assert_eq!(format_time(ts, UtcOffset::UTC), "14:05:00");
        assert_eq!(format_short(ts, UtcOffset::UTC), "Sep 15, 14:05");
        assert_eq!(format_date_time(ts, UtcOffset::UTC), "2026-09-15 14:05:00");
        assert_eq!(format_date_clock(ts, UtcOffset::UTC), "2026-09-15 14:05:00");
    }

    #[test]
    fn formats_labels_in_twelve_hour_style() {
        use crate::format::time::ClockStyle;
        ClockStyle::apply(ClockStyle::H12);
        let ts =
            parse_day_start("2026-09-15", UtcOffset::UTC).unwrap() + 14 * HOUR_MS + 5 * MINUTE_MS;
        assert_eq!(format_time(ts, UtcOffset::UTC), "2:05:00 PM");
        assert_eq!(
            format_date_clock(ts, UtcOffset::UTC),
            "2026-09-15 2:05:00 PM"
        );
        assert_eq!(format_short(ts, UtcOffset::UTC), "Sep 15, 2:05 PM");
        assert_eq!(format_date_time(ts, UtcOffset::UTC), "2026-09-15 14:05:00");
    }

    #[test]
    fn floors_before_the_epoch() {
        assert_eq!(floor_to(-1, HOUR_MS, UtcOffset::UTC), -HOUR_MS);
    }
}
