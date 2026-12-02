//! Display helpers for the shared `QuietHours` window. The window type and its containment
//! check live in `uplink_proto::schedule`.

use uplink_proto::schedule::{QuietHours, MINUTES_PER_DAY};

/// `minute_of_day` as `HH:MM`, wrapping values outside one day.
pub fn minutes_to_time_input(minute_of_day: i32) -> String {
    let clamped = minute_of_day.rem_euclid(i32::from(MINUTES_PER_DAY));
    format!("{:02}:{:02}", clamped / 60, clamped % 60)
}

/// `HH:MM` as a minute of the day; anything unparseable reads as midnight.
pub fn time_input_to_minutes(value: &str) -> u16 {
    let mut parts = value.split(':');
    let (Some(hours), Some(minutes)) = (parts.next(), parts.next()) else {
        return 0;
    };
    match (hours.trim().parse::<u16>(), minutes.trim().parse::<u16>()) {
        (Ok(hours), Ok(minutes)) => hours.saturating_mul(60).saturating_add(minutes),
        _ => 0,
    }
}

pub fn minute_of_day(hour: u8, minute: u8) -> u16 {
    u16::from(hour) * 60 + u16::from(minute)
}

/// Whether suppression applies at `minute_of_day`.
pub fn is_quiet_hours_active(quiet_hours: &QuietHours, minute_of_day: u16) -> bool {
    quiet_hours.contains(minute_of_day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(enabled: bool, start: u16, end: u16) -> QuietHours {
        QuietHours {
            enabled,
            start_minute_of_day: start,
            end_minute_of_day: end,
        }
    }

    #[test]
    fn round_trips_a_minute_of_day_value_through_an_hh_mm_string() {
        assert_eq!(minutes_to_time_input(0), "00:00");
        assert_eq!(minutes_to_time_input(90), "01:30");
        assert_eq!(minutes_to_time_input(23 * 60 + 59), "23:59");
        assert_eq!(time_input_to_minutes("01:30"), 90);
        assert_eq!(time_input_to_minutes("23:59"), 23 * 60 + 59);
    }

    #[test]
    fn wraps_out_of_range_minutes_and_reads_garbage_as_midnight() {
        assert_eq!(minutes_to_time_input(-1), "23:59");
        assert_eq!(minutes_to_time_input(1440 + 5), "00:05");
        assert_eq!(time_input_to_minutes("nope"), 0);
        assert_eq!(minute_of_day(7, 5), 425);
    }

    #[test]
    fn is_never_active_when_disabled_even_inside_the_configured_window() {
        assert!(!is_quiet_hours_active(&window(false, 60, 120), 90));
    }

    #[test]
    fn is_never_active_when_start_equals_end() {
        assert!(!is_quiet_hours_active(&window(true, 60, 60), 60));
    }

    #[test]
    fn handles_a_same_day_window() {
        let q = window(true, 60, 120);
        assert!(!is_quiet_hours_active(&q, 59));
        assert!(is_quiet_hours_active(&q, 60));
        assert!(is_quiet_hours_active(&q, 90));
        assert!(!is_quiet_hours_active(&q, 120));
    }

    #[test]
    fn handles_an_overnight_spanning_window() {
        let q = window(true, 22 * 60, 6 * 60);
        assert!(is_quiet_hours_active(&q, 23 * 60));
        assert!(is_quiet_hours_active(&q, 0));
        assert!(is_quiet_hours_active(&q, 5 * 60 + 59));
        assert!(!is_quiet_hours_active(&q, 6 * 60));
        assert!(!is_quiet_hours_active(&q, 12 * 60));
        assert!(!is_quiet_hours_active(&q, 21 * 60 + 59));
    }
}
