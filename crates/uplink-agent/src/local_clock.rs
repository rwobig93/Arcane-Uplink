//! [`LocalClock`]: agent-local wall clock for alert quiet hours and the
//! "Auto Update Allowed Hours" window (shared since item 12-2).
//!
//! Backed by `jiff`'s system time zone (`GetDynamicTimeZoneInformation` on
//! Windows, `TZ` / `/etc/localtime` on Unix) read through safe `std` APIs, so
//! it is sound inside the multithreaded runtime - unlike `time`'s
//! `local-offset`, which errors or is unsound once other threads exist. Each
//! timestamp is converted with the zone's full rules, so DST transitions apply
//! per instant; [`LocalClock::refresh`] only picks up a changed system zone.

use std::sync::Arc;
use std::time::Duration;

use jiff::tz::TimeZone;
use parking_lot::RwLock;
use tokio_util::sync::CancellationToken;
use uplink_proto::query::UnixMs;

pub struct LocalClock {
    zone: RwLock<TimeZone>,
}

impl LocalClock {
    pub fn system() -> Self {
        Self::fixed(Self::system_zone())
    }

    pub fn fixed(zone: TimeZone) -> Self {
        Self {
            zone: RwLock::new(zone),
        }
    }

    pub fn utc() -> Self {
        Self::fixed(TimeZone::UTC)
    }

    fn system_zone() -> TimeZone {
        TimeZone::try_system().unwrap_or_else(|err| {
            tracing::warn!(%err, "system time zone unavailable; quiet hours use UTC");
            TimeZone::UTC
        })
    }

    /// Re-reads the system time zone.
    pub fn refresh(&self) {
        *self.zone.write() = Self::system_zone();
    }

    /// Refreshes every `interval` until `shutdown` is cancelled.
    pub async fn refresh_every(self: Arc<Self>, interval: Duration, shutdown: CancellationToken) {
        let mut ticker = tokio::time::interval(interval.max(Duration::from_secs(1)));
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = ticker.tick() => self.refresh(),
            }
        }
    }

    /// Local minute of day (0..1440) for `QuietHours::contains`.
    pub fn minute_of_day(&self, ts_unix_ms: UnixMs) -> u16 {
        let Ok(ts) = jiff::Timestamp::from_millisecond(ts_unix_ms) else {
            return 0;
        };
        let local = self.zone.read().to_datetime(ts);
        let hour = u16::try_from(local.hour()).unwrap_or(0);
        let minute = u16::try_from(local.minute()).unwrap_or(0);
        hour * 60 + minute
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(rfc3339: &str) -> UnixMs {
        rfc3339.parse::<jiff::Timestamp>().unwrap().as_millisecond()
    }

    fn new_york() -> LocalClock {
        LocalClock::fixed(TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap())
    }

    #[test]
    fn spring_forward_skips_the_missing_hour() {
        let clock = new_york();
        assert_eq!(clock.minute_of_day(ms("2026-03-08T06:59:00Z")), 60 + 59);
        assert_eq!(clock.minute_of_day(ms("2026-03-08T07:00:00Z")), 3 * 60);
    }

    #[test]
    fn fall_back_repeats_the_local_hour() {
        let clock = new_york();
        let before = clock.minute_of_day(ms("2026-11-01T05:30:00Z"));
        let after = clock.minute_of_day(ms("2026-11-01T06:30:00Z"));
        assert_eq!((before, after), (90, 90));
        assert_eq!(clock.minute_of_day(ms("2026-11-01T12:00:00Z")), 7 * 60);
    }

    #[test]
    fn utc_clock_matches_wall_clock_utc() {
        assert_eq!(
            LocalClock::utc().minute_of_day(ms("1970-01-01T23:30:00Z")),
            23 * 60 + 30
        );
    }
}
