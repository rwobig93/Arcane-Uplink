//! "Updated 12s ago" readout with a stale style and an absolute-time tooltip.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::tooltip::Tooltip;
use crate::format::time::{format_absolute_at, LocalOffset};
use crate::theme::Palette;
use iced::widget::text;
use iced::{Element, Subscription};

/// Shown in place of an age when nothing has arrived yet.
pub const UNKNOWN_LABEL: &str = "Unknown";

/// Age after which the readout turns to its stale style unless the caller says otherwise.
pub const DEFAULT_STALE_AFTER: Duration = Duration::from_secs(30);

/// Wall-clock milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Once-a-second tick that keeps relative ages fresh; feed the result to `LastUpdated::new`.
pub fn ticks() -> Subscription<Instant> {
    iced::time::every(Duration::from_secs(1))
}

/// "just now", "12s ago", "3m ago", "4h ago", "2d ago": one coarse unit, floored. A `now_ms`
/// before `received_ms` (clock skew) counts as zero age.
pub fn format_relative_age(received_ms: u64, now_ms: u64) -> String {
    let seconds = now_ms.saturating_sub(received_ms) / 1000;
    if seconds < 1 {
        return "just now".into();
    }
    if seconds < 60 {
        return format!("{seconds}s ago");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes}m ago");
    }
    let hours = minutes / 60;
    if hours < 24 {
        return format!("{hours}h ago");
    }
    format!("{}d ago", hours / 24)
}

/// Unknown (`None`) is never stale.
pub fn is_stale(received_ms: Option<u64>, now_ms: u64, stale_after: Duration) -> bool {
    received_ms.is_some_and(|at| u128::from(now_ms.saturating_sub(at)) > stale_after.as_millis())
}

/// `YYYY-MM-DD HH:MM:SS UTC+hh:mm` in the machine's local offset.
pub fn format_absolute(ms: u64) -> String {
    format_absolute_at(ms, LocalOffset::current())
}

#[derive(Debug, Clone)]
pub struct LastUpdated {
    received_ms: Option<u64>,
    sampled_ms: Option<u64>,
    now_ms: u64,
    stale_after: Duration,
    prefix: String,
}

impl LastUpdated {
    /// `received_ms` is when the UI received the data; `now_ms` comes from [`now_ms`] on each tick.
    pub fn new(received_ms: Option<u64>, now_ms: u64) -> Self {
        Self {
            received_ms,
            sampled_ms: None,
            now_ms,
            stale_after: DEFAULT_STALE_AFTER,
            prefix: "Updated".into(),
        }
    }

    /// Agent-side sample time, shown only in the tooltip.
    pub fn sampled_at(mut self, sampled_ms: Option<u64>) -> Self {
        self.sampled_ms = sampled_ms;
        self
    }

    pub fn stale_after(mut self, stale_after: Duration) -> Self {
        self.stale_after = stale_after;
        self
    }

    /// Leading word; an empty prefix leaves just the age.
    pub fn prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = prefix.into();
        self
    }

    pub fn is_stale(&self) -> bool {
        is_stale(self.received_ms, self.now_ms, self.stale_after)
    }

    pub fn label(&self) -> String {
        let age = self.received_ms.map_or_else(
            || UNKNOWN_LABEL.to_owned(),
            |at| format_relative_age(at, self.now_ms),
        );
        if self.prefix.is_empty() {
            age
        } else {
            format!("{} {age}", self.prefix)
        }
    }

    /// Absolute receive and sample times, when known.
    pub fn details(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(at) = self.received_ms {
            parts.push(format!("Received at {}", format_absolute(at)));
        }
        if let Some(at) = self.sampled_ms {
            parts.push(format!("Sampled at {}", format_absolute(at)));
        }
        (!parts.is_empty()).then(|| parts.join(" / "))
    }

    pub fn view<'a, M: 'a>(self, p: Palette) -> Element<'a, M> {
        let color = if self.is_stale() {
            p.warning
        } else {
            p.text_muted
        };
        let label = text(self.label()).size(12).color(color);
        match self.details() {
            Some(details) => Tooltip::new(label, details).view(p),
            None => label.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_age_floors_to_one_unit() {
        assert_eq!(format_relative_age(1_000, 1_400), "just now");
        assert_eq!(format_relative_age(0, 12_900), "12s ago");
        assert_eq!(format_relative_age(0, 185_000), "3m ago");
        assert_eq!(format_relative_age(0, 4 * 3_600_000 + 59_000), "4h ago");
        assert_eq!(format_relative_age(0, 49 * 3_600_000), "2d ago");
    }

    #[test]
    fn clock_skew_clamps_to_just_now() {
        assert_eq!(format_relative_age(10_000, 5_000), "just now");
    }

    #[test]
    fn staleness_crosses_the_threshold_and_unknown_is_never_stale() {
        let limit = Duration::from_secs(30);
        assert!(!is_stale(Some(0), 30_000, limit));
        assert!(is_stale(Some(0), 30_001, limit));
        assert!(!is_stale(None, u64::MAX, limit));
    }

    #[test]
    fn label_honours_prefix_and_unknown() {
        assert_eq!(LastUpdated::new(Some(0), 2_000).label(), "Updated 2s ago");
        assert_eq!(
            LastUpdated::new(Some(0), 2_000).prefix("").label(),
            "2s ago"
        );
        assert_eq!(LastUpdated::new(None, 0).label(), "Updated Unknown");
    }

    #[test]
    fn absolute_time_uses_the_local_offset() {
        assert_eq!(format_absolute(0), "1970-01-01 00:00:00 UTC");
        let plus = time::UtcOffset::from_hms(2, 0, 0).unwrap();
        assert_eq!(format_absolute_at(0, plus), "1970-01-01 02:00:00 UTC+02:00");
    }

    #[test]
    fn details_list_receive_and_sample_times() {
        let d = LastUpdated::new(Some(0), 0)
            .sampled_at(Some(1000))
            .details();
        assert_eq!(
            d.as_deref(),
            Some("Received at 1970-01-01 00:00:00 UTC / Sampled at 1970-01-01 00:00:01 UTC")
        );
        assert!(LastUpdated::new(None, 0).details().is_none());
    }
}
