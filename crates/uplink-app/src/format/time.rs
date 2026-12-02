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

/// The machine's current UTC offset.
///
/// `time` refuses to read the local offset once a process has more than one thread on Unix
/// (the underlying libc call is unsound there), so call [`LocalOffset::init`] before spawning
/// threads. Afterwards a failed refresh keeps the last offset read, and UTC is used when none
/// was ever read.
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

    /// Tests render in UTC so expectations do not depend on the machine's zone.
    #[cfg(test)]
    fn read() -> Option<UtcOffset> {
        Some(UtcOffset::UTC)
    }

    #[cfg(not(test))]
    fn read() -> Option<UtcOffset> {
        UtcOffset::local_offset_at(OffsetDateTime::now_utc()).ok()
    }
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
