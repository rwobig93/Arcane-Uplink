//! Relative and absolute timestamp text shared by `LastUpdated` and tables, plus the local
//! UTC-offset source every time display uses.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use time::{OffsetDateTime, UtcOffset};

use crate::kit::last_updated::UNKNOWN_LABEL;
pub use crate::kit::last_updated::{format_absolute, format_relative_age, now_ms};

/// How long a read offset is trusted before it is read again, so DST changes are picked up.
const REFRESH_AFTER: Duration = Duration::from_secs(60 * 60);

static CACHE: Mutex<Option<(UtcOffset, Instant)>> = Mutex::new(None);
static ZONE: Mutex<Option<(jiff::tz::TimeZone, Instant)>> = Mutex::new(None);

/// The machine's current UTC offset.
///
/// On Linux the zone comes from `jiff` (`TZ` or `/etc/localtime`), which is safe to read from
/// any thread. Elsewhere `time` reads it, and on Unix it refuses once a process has more than
/// one thread, so call [`LocalOffset::init`] before spawning threads. A failed refresh keeps
/// the last offset read, and UTC is used when none was ever read.
pub struct LocalOffset;

impl LocalOffset {
    /// Reads and caches the offset; call first thing in `main`, before any thread starts.
    pub fn init() {
        Self::current();
    }

    pub fn current() -> UtcOffset {
        let mut cache = CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        let stale = cache.is_none_or(|(_, read_at)| now.duration_since(read_at) >= REFRESH_AFTER);
        if stale {
            if let Some(offset) = Self::read() {
                *cache = Some((offset, now));
            }
        }
        cache.map_or(UtcOffset::UTC, |(offset, _)| offset)
    }

    /// The offset the system zone has at `unix_ms`, so a timestamp on the other side of a
    /// daylight-saving switch gets its own offset. Falls back to [`LocalOffset::current`].
    pub fn offset_at(unix_ms: i64) -> UtcOffset {
        let zone = Self::zone();
        u64::try_from(unix_ms)
            .ok()
            .and_then(|ms| zone_offset_at(&zone, ms))
            .unwrap_or_else(Self::current)
    }

    /// The system zone, re-read after [`REFRESH_AFTER`] so zone changes are picked up.
    fn zone() -> jiff::tz::TimeZone {
        let mut cache = ZONE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        let stale = cache
            .as_ref()
            .is_none_or(|(_, read_at)| now.duration_since(*read_at) >= REFRESH_AFTER);
        if stale {
            *cache = Some((Self::read_zone(), now));
        }
        cache
            .as_ref()
            .map_or(jiff::tz::TimeZone::UTC, |(zone, _)| zone.clone())
    }

    #[cfg(test)]
    fn read_zone() -> jiff::tz::TimeZone {
        jiff::tz::TimeZone::UTC
    }

    #[cfg(not(test))]
    fn read_zone() -> jiff::tz::TimeZone {
        jiff::tz::TimeZone::system()
    }

    /// Tests render in UTC so expectations do not depend on the machine's zone.
    #[cfg(test)]
    fn read() -> Option<UtcOffset> {
        Some(UtcOffset::UTC)
    }

    #[cfg(all(not(test), target_os = "linux"))]
    fn read() -> Option<UtcOffset> {
        zone_offset_at(&jiff::tz::TimeZone::system(), now_ms())
    }

    #[cfg(all(not(test), not(target_os = "linux")))]
    fn read() -> Option<UtcOffset> {
        UtcOffset::local_offset_at(OffsetDateTime::now_utc()).ok()
    }
}

/// The offset `zone` has at `unix_ms`, following its DST rules.
fn zone_offset_at(zone: &jiff::tz::TimeZone, unix_ms: u64) -> Option<UtcOffset> {
    let ts = jiff::Timestamp::from_millisecond(i64::try_from(unix_ms).ok()?).ok()?;
    UtcOffset::from_whole_seconds(zone.to_offset(ts).seconds()).ok()
}

/// `UTC`, `UTC+05:30` or `UTC-08:00`.
pub fn offset_label(offset: UtcOffset) -> String {
    if offset == UtcOffset::UTC {
        return "UTC".to_owned();
    }
    let (hours, minutes, _) = offset.as_hms();
    let sign = if offset.is_negative() { '-' } else { '+' };
    format!("UTC{sign}{:02}:{:02}", hours.abs(), minutes.abs())
}

/// `YYYY-MM-DD HH:MM:SS UTC+hh:mm` in `offset`.
pub fn format_absolute_at(ms: u64, offset: UtcOffset) -> String {
    let secs = i64::try_from(ms / 1000).unwrap_or(i64::MAX);
    match OffsetDateTime::from_unix_timestamp(secs) {
        Ok(t) => {
            let t = t.to_offset(offset);
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {}",
                t.year(),
                u8::from(t.month()),
                t.day(),
                t.hour(),
                t.minute(),
                t.second(),
                offset_label(offset)
            )
        }
        Err(_) => UNKNOWN_LABEL.to_owned(),
    }
}

/// `HH:MM:SS UTC+hh:mm` in `offset`.
pub fn format_time_of_day_at(ts_unix_ms: i64, offset: UtcOffset) -> String {
    match OffsetDateTime::from_unix_timestamp(ts_unix_ms.div_euclid(1000)) {
        Ok(t) => {
            let t = t.to_offset(offset);
            format!(
                "{:02}:{:02}:{:02} {}",
                t.hour(),
                t.minute(),
                t.second(),
                offset_label(offset)
            )
        }
        Err(_) => crate::format::UNKNOWN.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plus_530() -> UtcOffset {
        UtcOffset::from_hms(5, 30, 0).unwrap()
    }

    #[test]
    fn local_offset_zone_follows_dst_switch() {
        let Ok(berlin) = jiff::tz::TimeZone::get("Europe/Berlin") else {
            return;
        };
        let at = |s: &str| s.parse::<jiff::Timestamp>().unwrap().as_millisecond() as u64;
        let winter = zone_offset_at(&berlin, at("2026-03-29T00:59:59Z"));
        let summer = zone_offset_at(&berlin, at("2026-03-29T01:00:00Z"));
        assert_eq!(winter, Some(UtcOffset::from_hms(1, 0, 0).unwrap()));
        assert_eq!(summer, Some(UtcOffset::from_hms(2, 0, 0).unwrap()));
    }

    #[test]
    fn formatted_times_use_the_offset_at_each_timestamp() {
        let Ok(berlin) = jiff::tz::TimeZone::get("Europe/Berlin") else {
            return;
        };
        let at = |s: &str| s.parse::<jiff::Timestamp>().unwrap().as_millisecond() as u64;
        let format = |ms: u64| format_absolute_at(ms, zone_offset_at(&berlin, ms).unwrap());
        assert_eq!(
            format(at("2026-03-28T12:00:00Z")),
            "2026-03-28 13:00:00 UTC+01:00"
        );
        assert_eq!(
            format(at("2026-03-30T12:00:00Z")),
            "2026-03-30 14:00:00 UTC+02:00"
        );
    }

    #[test]
    fn offset_at_is_utc_in_tests() {
        assert_eq!(LocalOffset::offset_at(1_796_047_643_000), UtcOffset::UTC);
        assert_eq!(LocalOffset::offset_at(-1), UtcOffset::UTC);
    }

    #[test]
    fn local_offset_utc_zone_is_utc() {
        let offset = zone_offset_at(&jiff::tz::TimeZone::UTC, 0);
        assert_eq!(offset, Some(UtcOffset::UTC));
    }

    #[test]
    fn labels_name_the_offset() {
        assert_eq!(offset_label(UtcOffset::UTC), "UTC");
        assert_eq!(offset_label(plus_530()), "UTC+05:30");
        assert_eq!(
            offset_label(UtcOffset::from_hms(-8, 0, 0).unwrap()),
            "UTC-08:00"
        );
    }

    #[test]
    fn absolute_time_shifts_into_the_offset() {
        assert_eq!(
            format_absolute_at(0, UtcOffset::UTC),
            "1970-01-01 00:00:00 UTC"
        );
        assert_eq!(
            format_absolute_at(0, plus_530()),
            "1970-01-01 05:30:00 UTC+05:30"
        );
        assert_eq!(
            format_absolute_at(0, UtcOffset::from_hms(-8, 0, 0).unwrap()),
            "1969-12-31 16:00:00 UTC-08:00"
        );
    }

    #[test]
    fn time_of_day_shifts_into_the_offset() {
        assert_eq!(
            format_time_of_day_at(3_723_000, plus_530()),
            "06:32:03 UTC+05:30"
        );
        assert_eq!(format_time_of_day_at(-1000, UtcOffset::UTC), "23:59:59 UTC");
    }

    #[test]
    fn current_offset_is_cached() {
        assert_eq!(LocalOffset::current(), LocalOffset::current());
    }
}
