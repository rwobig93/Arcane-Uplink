//! Relative and absolute timestamp text shared by `LastUpdated` and tables, plus the local
//! UTC-offset source every time display uses.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, UtcOffset};

use crate::kit::last_updated::UNKNOWN_LABEL;
pub use crate::kit::last_updated::{format_absolute, format_relative_age, now_ms};

/// How long a read offset is trusted before it is read again, so DST changes are picked up.
const REFRESH_AFTER: Duration = Duration::from_secs(60 * 60);

/// Moves on whenever the zone or clock style is applied, so caches of formatted times can tell
/// they are stale.
static SETTINGS_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Changes every time the zone or clock style is applied.
pub fn time_settings_generation() -> u64 {
    SETTINGS_GENERATION.load(Ordering::Relaxed)
}

static SETTINGS_SEEN: AtomicU64 = AtomicU64::new(0);

/// Whether the zone or clock style changed since the last call. Meant for the one place that
/// re-renders cached text.
pub fn take_settings_change() -> bool {
    let current = time_settings_generation();
    SETTINGS_SEEN.swap(current, Ordering::Relaxed) != current
}

fn bump_settings_generation() {
    SETTINGS_GENERATION.fetch_add(1, Ordering::Relaxed);
}

static CACHE: Mutex<Option<(UtcOffset, Instant)>> = Mutex::new(None);
static ZONE: Mutex<Option<(jiff::tz::TimeZone, Instant)>> = Mutex::new(None);

type ZoneOverride = Option<(String, jiff::tz::TimeZone)>;

/// The zone chosen in settings. Tests keep it per thread so parallel tests never see each
/// other's zone.
#[cfg(not(test))]
static OVERRIDE: std::sync::RwLock<ZoneOverride> = std::sync::RwLock::new(None);

#[cfg(test)]
thread_local! {
    static OVERRIDE: std::cell::RefCell<ZoneOverride> = const { std::cell::RefCell::new(None) };
}

fn override_zone() -> Option<jiff::tz::TimeZone> {
    with_override(|zone| zone.as_ref().map(|(_, zone)| zone.clone()))
}

#[cfg(not(test))]
fn with_override<R>(read: impl FnOnce(&ZoneOverride) -> R) -> R {
    read(
        &OVERRIDE
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

#[cfg(test)]
fn with_override<R>(read: impl FnOnce(&ZoneOverride) -> R) -> R {
    OVERRIDE.with(|zone| read(&zone.borrow()))
}

#[cfg(not(test))]
fn set_override(value: ZoneOverride) {
    *OVERRIDE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = value;
}

#[cfg(test)]
fn set_override(value: ZoneOverride) {
    OVERRIDE.with(|zone| *zone.borrow_mut() = value);
}

/// Whether clock times read `14:05` or `2:05 PM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockStyle {
    #[default]
    H24,
    H12,
}

/// The style chosen in settings. Tests keep it per thread so parallel tests never see each
/// other's style.
#[cfg(not(test))]
static CLOCK_STYLE: std::sync::RwLock<ClockStyle> = std::sync::RwLock::new(ClockStyle::H24);

#[cfg(test)]
thread_local! {
    static CLOCK_STYLE: std::cell::Cell<ClockStyle> = const { std::cell::Cell::new(ClockStyle::H24) };
}

impl ClockStyle {
    /// Makes every clock time follow `style`.
    #[cfg(not(test))]
    pub fn apply(style: Self) {
        *CLOCK_STYLE
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = style;
        bump_settings_generation();
    }

    #[cfg(test)]
    pub fn apply(style: Self) {
        CLOCK_STYLE.with(|cell| cell.set(style));
        bump_settings_generation();
    }

    /// The style chosen in settings.
    #[cfg(not(test))]
    pub fn current() -> Self {
        *CLOCK_STYLE
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(test)]
    pub fn current() -> Self {
        CLOCK_STYLE.with(std::cell::Cell::get)
    }
}

/// `14:05` / `2:05 PM`, or `14:05:09` / `2:05:09 PM` with seconds, in the chosen [`ClockStyle`].
pub fn format_clock(t: OffsetDateTime, with_seconds: bool) -> String {
    let (hour, minute, second) = (t.hour(), t.minute(), t.second());
    match ClockStyle::current() {
        ClockStyle::H24 if with_seconds => format!("{hour:02}:{minute:02}:{second:02}"),
        ClockStyle::H24 => format!("{hour:02}:{minute:02}"),
        ClockStyle::H12 => {
            let meridiem = if hour < 12 { "AM" } else { "PM" };
            let hour12 = if hour % 12 == 0 { 12 } else { hour % 12 };
            if with_seconds {
                format!("{hour12}:{minute:02}:{second:02} {meridiem}")
            } else {
                format!("{hour12}:{minute:02} {meridiem}")
            }
        }
    }
}

/// The time zone chosen in settings, which every time display follows.
pub struct TimeZoneSetting;

impl TimeZoneSetting {
    /// Switches to the IANA zone `id`, or back to the system zone for `None`. An unknown id
    /// returns an error and leaves the current zone unchanged.
    pub fn apply(id: Option<&str>) -> Result<(), String> {
        let value = match id {
            None => None,
            Some(id) => {
                let zone = jiff::tz::TimeZone::get(id)
                    .map_err(|e| format!("unknown time zone \"{id}\": {e}"))?;
                Some((id.to_owned(), zone))
            }
        };
        set_override(value);
        *CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *ZONE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        bump_settings_generation();
        Ok(())
    }

    /// Every IANA zone id the app can resolve, sorted.
    pub fn available() -> Vec<String> {
        let mut ids: Vec<String> = jiff::tz::db()
            .available()
            .map(|name| name.to_string())
            .collect();
        ids.sort();
        ids
    }

    /// The id of the system zone, or `UTC` when it has no IANA name.
    pub fn system_id() -> String {
        jiff::tz::TimeZone::system()
            .iana_name()
            .unwrap_or("UTC")
            .to_owned()
    }
}

/// The machine's current UTC offset, or the offset of the zone chosen in settings.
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
        if let Some(zone) = override_zone() {
            return zone_offset_at(&zone, now_ms()).unwrap_or(UtcOffset::UTC);
        }
        Self::system()
    }

    /// The machine's offset, ignoring the zone chosen in settings.
    pub fn system() -> UtcOffset {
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

    /// The zone shown in settings: its id, or `System` when there is no override.
    pub fn label() -> String {
        with_override(|zone| zone.as_ref().map(|(id, _)| id.clone()))
            .unwrap_or_else(|| "System".to_owned())
    }

    /// The chosen zone, else the system zone re-read after [`REFRESH_AFTER`] so zone changes
    /// are picked up.
    fn zone() -> jiff::tz::TimeZone {
        if let Some(zone) = override_zone() {
            return zone;
        }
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

/// The abbreviation `zone` uses at `unix_ms` (`CST`, `CDT`), or the offset label when the zone
/// has none or only a numeric one such as `-03`.
fn zone_label_in(zone: &jiff::tz::TimeZone, unix_ms: i64) -> String {
    let Ok(ts) = jiff::Timestamp::from_millisecond(unix_ms) else {
        return offset_label(UtcOffset::UTC);
    };
    let info = zone.to_offset_info(ts);
    let abbreviation = info.abbreviation();
    if abbreviation.is_empty() || abbreviation.starts_with(['+', '-']) {
        let offset =
            UtcOffset::from_whole_seconds(info.offset().seconds()).unwrap_or(UtcOffset::UTC);
        return offset_label(offset);
    }
    abbreviation.to_owned()
}

/// The time zone abbreviation shown after local timestamps, as of `unix_ms`.
pub fn zone_label_at(unix_ms: i64) -> String {
    zone_label_in(&LocalOffset::zone(), unix_ms)
}

/// `YYYY-MM-DD HH:MM:SS CST` in the displayed zone, with the offset and abbreviation as of `ms`.
pub fn format_absolute_local(ms: u64) -> String {
    let unix_ms = i64::try_from(ms).unwrap_or(i64::MAX);
    format_absolute_with(ms, LocalOffset::offset_at(unix_ms), || {
        zone_label_at(unix_ms)
    })
}

/// `HH:MM:SS CST` in the displayed zone, with the offset and abbreviation as of `ts_unix_ms`.
pub fn format_time_of_day_local(ts_unix_ms: i64) -> String {
    format_time_of_day_with(ts_unix_ms, LocalOffset::offset_at(ts_unix_ms), || {
        zone_label_at(ts_unix_ms)
    })
}

/// `YYYY-MM-DD HH:MM:SS UTC+hh:mm` in `offset`.
pub fn format_absolute_at(ms: u64, offset: UtcOffset) -> String {
    format_absolute_with(ms, offset, || offset_label(offset))
}

/// `HH:MM:SS UTC+hh:mm` in `offset`.
pub fn format_time_of_day_at(ts_unix_ms: i64, offset: UtcOffset) -> String {
    format_time_of_day_with(ts_unix_ms, offset, || offset_label(offset))
}

fn format_absolute_with(ms: u64, offset: UtcOffset, suffix: impl FnOnce() -> String) -> String {
    let secs = i64::try_from(ms / 1000).unwrap_or(i64::MAX);
    match OffsetDateTime::from_unix_timestamp(secs) {
        Ok(t) => {
            let t = t.to_offset(offset);
            format!(
                "{:04}-{:02}-{:02} {} {}",
                t.year(),
                u8::from(t.month()),
                t.day(),
                format_clock(t, true),
                suffix()
            )
        }
        Err(_) => UNKNOWN_LABEL.to_owned(),
    }
}

fn format_time_of_day_with(
    ts_unix_ms: i64,
    offset: UtcOffset,
    suffix: impl FnOnce() -> String,
) -> String {
    match OffsetDateTime::from_unix_timestamp(ts_unix_ms.div_euclid(1000)) {
        Ok(t) => {
            let t = t.to_offset(offset);
            format!("{} {}", format_clock(t, true), suffix())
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

    fn clock_at(h: u8, m: u8, s: u8) -> OffsetDateTime {
        OffsetDateTime::UNIX_EPOCH.replace_time(time::Time::from_hms(h, m, s).unwrap())
    }

    #[test]
    fn clock_style_defaults_to_24_hour() {
        assert_eq!(ClockStyle::default(), ClockStyle::H24);
        assert_eq!(ClockStyle::current(), ClockStyle::H24);
    }

    #[test]
    fn clock_formats_noon_midnight_and_afternoon_in_both_styles() {
        let cases = [
            ((0, 5, 9), "00:05", "00:05:09", "12:05 AM", "12:05:09 AM"),
            ((12, 0, 0), "12:00", "12:00:00", "12:00 PM", "12:00:00 PM"),
            ((13, 5, 9), "13:05", "13:05:09", "1:05 PM", "1:05:09 PM"),
            ((23, 59, 59), "23:59", "23:59:59", "11:59 PM", "11:59:59 PM"),
        ];
        for ((h, m, s), short24, long24, short12, long12) in cases {
            let t = clock_at(h, m, s);
            ClockStyle::apply(ClockStyle::H24);
            assert_eq!(format_clock(t, false), short24);
            assert_eq!(format_clock(t, true), long24);
            ClockStyle::apply(ClockStyle::H12);
            assert_eq!(format_clock(t, false), short12);
            assert_eq!(format_clock(t, true), long12);
        }
    }

    #[test]
    fn applying_the_zone_or_clock_style_moves_the_generation() {
        let before = time_settings_generation();
        ClockStyle::apply(ClockStyle::H12);
        let after_clock = time_settings_generation();
        assert!(after_clock > before);
        TimeZoneSetting::apply(None).unwrap();
        assert!(time_settings_generation() > after_clock);
    }

    #[test]
    fn absolute_and_time_of_day_follow_the_clock_style() {
        ClockStyle::apply(ClockStyle::H12);
        let ms = 13 * 3_600_000 + 5 * 60_000 + 9_000;
        assert_eq!(
            format_absolute_at(ms, UtcOffset::UTC),
            "1970-01-01 1:05:09 PM UTC"
        );
        assert_eq!(
            format_time_of_day_at(ms as i64, UtcOffset::UTC),
            "1:05:09 PM UTC"
        );
    }

    fn at_ms(s: &str) -> i64 {
        s.parse::<jiff::Timestamp>().unwrap().as_millisecond()
    }

    #[test]
    fn zone_label_is_the_abbreviation_at_that_instant() {
        let Ok(chicago) = jiff::tz::TimeZone::get("America/Chicago") else {
            return;
        };
        let Ok(new_york) = jiff::tz::TimeZone::get("America/New_York") else {
            return;
        };
        let winter = at_ms("2026-12-11T15:00:00Z");
        assert_eq!(zone_label_in(&chicago, winter), "CST");
        assert_eq!(
            zone_label_in(&chicago, at_ms("2026-07-11T15:00:00Z")),
            "CDT"
        );
        assert_eq!(zone_label_in(&new_york, winter), "EST");
    }

    #[test]
    fn numeric_abbreviations_fall_back_to_the_offset() {
        let Ok(sao_paulo) = jiff::tz::TimeZone::get("America/Sao_Paulo") else {
            return;
        };
        assert_eq!(
            zone_label_in(&sao_paulo, at_ms("2026-12-11T15:00:00Z")),
            "UTC-03:00"
        );
    }

    #[test]
    fn local_formatters_end_with_the_zone_abbreviation() {
        if TimeZoneSetting::apply(Some("America/Chicago")).is_err() {
            return;
        }
        let winter = at_ms("2026-12-11T15:03:18Z");
        let summer = at_ms("2026-07-11T15:03:18Z");
        assert_eq!(
            format_absolute_local(winter as u64),
            "2026-12-11 09:03:18 CST"
        );
        assert_eq!(
            format_absolute_local(summer as u64),
            "2026-07-11 10:03:18 CDT"
        );
        assert_eq!(format_time_of_day_local(winter), "09:03:18 CST");
        assert_eq!(
            format_absolute_at(winter as u64, UtcOffset::UTC),
            "2026-12-11 15:03:18 UTC"
        );
    }

    fn berlin_applied() -> bool {
        TimeZoneSetting::apply(Some("Europe/Berlin")).is_ok()
    }

    #[test]
    fn applied_zone_gives_each_timestamp_its_own_offset() {
        if !berlin_applied() {
            return;
        }
        let at = |s: &str| s.parse::<jiff::Timestamp>().unwrap().as_millisecond();
        let winter = at("2026-03-28T12:00:00Z");
        let summer = at("2026-03-30T12:00:00Z");
        assert_eq!(
            LocalOffset::offset_at(winter),
            UtcOffset::from_hms(1, 0, 0).unwrap()
        );
        assert_eq!(
            LocalOffset::offset_at(summer),
            UtcOffset::from_hms(2, 0, 0).unwrap()
        );
        assert_eq!(format_absolute(winter as u64), "2026-03-28 13:00:00 CET");
        assert_eq!(format_absolute(summer as u64), "2026-03-30 14:00:00 CEST");
        assert_eq!(LocalOffset::label(), "Europe/Berlin");
    }

    #[test]
    fn applying_none_restores_the_system_zone() {
        if !berlin_applied() {
            return;
        }
        TimeZoneSetting::apply(None).unwrap();
        assert_eq!(LocalOffset::offset_at(1_796_047_643_000), UtcOffset::UTC);
        assert_eq!(LocalOffset::current(), UtcOffset::UTC);
        assert_eq!(LocalOffset::label(), "System");
    }

    #[test]
    fn applying_an_unknown_zone_errors_and_keeps_the_current_zone() {
        if !berlin_applied() {
            return;
        }
        assert!(TimeZoneSetting::apply(Some("Mars/Olympus_Mons")).is_err());
        assert_eq!(LocalOffset::label(), "Europe/Berlin");
        assert_ne!(LocalOffset::offset_at(1_796_047_643_000), UtcOffset::UTC);
    }

    #[test]
    fn current_offset_follows_the_applied_zone() {
        if !berlin_applied() {
            return;
        }
        let offset = LocalOffset::current();
        assert!(
            offset == UtcOffset::from_hms(1, 0, 0).unwrap()
                || offset == UtcOffset::from_hms(2, 0, 0).unwrap()
        );
    }

    #[test]
    fn available_zones_include_berlin() {
        assert!(TimeZoneSetting::available().contains(&"Europe/Berlin".to_owned()));
    }

    #[test]
    fn current_offset_is_cached() {
        assert_eq!(LocalOffset::current(), LocalOffset::current());
    }
}
