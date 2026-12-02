use time::{OffsetDateTime, UtcOffset};
use uplink_proto::query::{TimeRange, UnixMs};

const SECOND: i64 = 1_000;
const MINUTE: i64 = 60 * SECOND;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// Candidate time-axis steps, smallest first.
const TIME_STEPS: &[i64] = &[
    SECOND,
    2 * SECOND,
    5 * SECOND,
    10 * SECOND,
    15 * SECOND,
    30 * SECOND,
    MINUTE,
    2 * MINUTE,
    5 * MINUTE,
    10 * MINUTE,
    15 * MINUTE,
    30 * MINUTE,
    HOUR,
    2 * HOUR,
    3 * HOUR,
    4 * HOUR,
    6 * HOUR,
    12 * HOUR,
    DAY,
    2 * DAY,
    7 * DAY,
    14 * DAY,
    30 * DAY,
    90 * DAY,
    365 * DAY,
];

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Rounded axis bounds plus the tick values between them.
#[derive(Debug, Clone, PartialEq)]
pub struct NiceScale {
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub ticks: Vec<f32>,
}

impl NiceScale {
    /// Expands `lo..hi` to multiples of a 1/2/2.5/5 x 10^n step giving at most `max_ticks`
    /// intervals. A flat or non-finite input still yields a usable non-empty scale.
    pub fn new(lo: f32, hi: f32, max_ticks: usize) -> Self {
        let (mut lo, mut hi) = if lo.is_finite() && hi.is_finite() {
            (lo.min(hi), lo.max(hi))
        } else {
            (0.0, 1.0)
        };
        if (hi - lo).abs() < f32::EPSILON {
            let pad = if lo.abs() > f32::EPSILON {
                lo.abs() * 0.1
            } else {
                1.0
            };
            lo -= pad;
            hi += pad;
        }
        let intervals = max_ticks.max(1) as f32;
        let step = nice_step((hi - lo) / intervals);
        let min = (lo / step).floor() * step;
        let max = (hi / step).ceil() * step;
        let count = ((max - min) / step).round() as usize;
        let ticks = (0..=count).map(|i| min + step * i as f32).collect();
        Self {
            min,
            max,
            step,
            ticks,
        }
    }
}

fn nice_step(raw: f32) -> f32 {
    let raw = raw.max(f32::MIN_POSITIVE);
    let exponent = raw.log10().floor() as i32;
    // Dividing by an exact power of ten keeps steps like 0.5 exact; 10^-1 is not representable.
    let scale = |x: f32| {
        if exponent >= 0 {
            x * 10_f32.powi(exponent)
        } else {
            x / 10_f32.powi(-exponent)
        }
    };
    let fraction = raw / scale(1.0);
    let nice = [1.0, 2.0, 2.5, 5.0, 10.0]
        .into_iter()
        .find(|n| fraction <= *n + 1e-4)
        .unwrap_or(10.0);
    scale(nice)
}

/// One labelled time-axis tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeTick {
    pub at: UnixMs,
    pub label: String,
}

/// Time-axis tick placement and labelling in a fixed UTC offset; the default is the machine's
/// local offset at the moment of creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeAxis {
    offset: UtcOffset,
}

impl Default for TimeAxis {
    fn default() -> Self {
        Self::new(crate::format::time::LocalOffset::current())
    }
}

impl TimeAxis {
    pub fn new(offset: UtcOffset) -> Self {
        Self { offset }
    }

    /// Smallest step giving at most `max_ticks` ticks across the window.
    pub fn step_for(window: TimeRange, max_ticks: usize) -> i64 {
        let span = window.duration_ms().max(1);
        let max_ticks = max_ticks.max(1) as i64;
        TIME_STEPS
            .iter()
            .copied()
            .find(|step| span / step <= max_ticks)
            .unwrap_or(365 * DAY)
    }

    /// Ticks on local multiples of the chosen step, so hours and midnights line up with the
    /// wall clock rather than with UTC.
    pub fn ticks(&self, window: TimeRange, max_ticks: usize) -> Vec<TimeTick> {
        let step = Self::step_for(window, max_ticks);
        let shift = i64::from(self.offset.whole_seconds()) * SECOND;
        let local_start = window.start_unix_ms + shift;
        let mut at = local_start.div_euclid(step) * step - shift;
        if at < window.start_unix_ms {
            at += step;
        }
        let mut ticks = Vec::new();
        while at < window.end_unix_ms {
            ticks.push(TimeTick {
                at,
                label: self.tick_label(at, step),
            });
            at += step;
        }
        ticks
    }

    fn local(&self, at: UnixMs) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp_nanos(i128::from(at) * 1_000_000)
            .unwrap_or(OffsetDateTime::UNIX_EPOCH)
            .to_offset(self.offset)
    }

    /// Clock time for sub-day steps, the date at local midnight and for day steps, and the
    /// year for year steps.
    pub fn tick_label(&self, at: UnixMs, step: i64) -> String {
        let t = self.local(at);
        let midnight = t.hour() == 0 && t.minute() == 0 && t.second() == 0;
        if step >= 365 * DAY {
            t.year().to_string()
        } else if step >= DAY || (midnight && step >= HOUR) {
            date(t)
        } else if step < MINUTE {
            format!("{:02}:{:02}:{:02}", t.hour(), t.minute(), t.second())
        } else {
            format!("{:02}:{:02}", t.hour(), t.minute())
        }
    }

    /// Full timestamp for tooltips; the date is included once the window spans a day.
    pub fn point_label(&self, at: UnixMs, window: TimeRange) -> String {
        let t = self.local(at);
        let clock = format!("{:02}:{:02}:{:02}", t.hour(), t.minute(), t.second());
        if window.duration_ms() >= DAY {
            format!("{} {clock}", date(t))
        } else {
            clock
        }
    }
}

fn date(t: OffsetDateTime) -> String {
    format!(
        "{} {}",
        MONTHS[usize::from(u8::from(t.month())) - 1],
        t.day()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-11-30T14:07:23Z
    const NOW: i64 = 1_796_047_643_000;

    fn window(span: i64) -> TimeRange {
        TimeRange::new(NOW - span, NOW)
    }

    fn assert_aligned(ticks: &[TimeTick], range: TimeRange, step: i64) {
        assert!(!ticks.is_empty());
        for pair in ticks.windows(2) {
            assert_eq!(pair[1].at - pair[0].at, step);
        }
        for tick in ticks {
            assert!(range.contains(tick.at));
            assert_eq!(tick.at.rem_euclid(step.min(DAY)), 0);
        }
    }

    #[test]
    fn five_minutes() {
        let axis = TimeAxis::default();
        let range = window(5 * MINUTE);
        let ticks = axis.ticks(range, 6);
        assert_eq!(TimeAxis::step_for(range, 6), MINUTE);
        assert_aligned(&ticks, range, MINUTE);
        assert_eq!(ticks.len(), 5);
        assert_eq!(ticks[0].label, "14:03");
    }

    #[test]
    fn one_hour() {
        let axis = TimeAxis::default();
        let range = window(HOUR);
        let ticks = axis.ticks(range, 6);
        assert_eq!(TimeAxis::step_for(range, 6), 10 * MINUTE);
        assert_aligned(&ticks, range, 10 * MINUTE);
        assert_eq!(ticks[0].label, "13:10");
        assert_eq!(ticks.last().unwrap().label, "14:00");
    }

    #[test]
    fn twenty_four_hours_marks_midnight_with_the_date() {
        let axis = TimeAxis::default();
        let range = window(DAY);
        let ticks = axis.ticks(range, 6);
        assert_eq!(TimeAxis::step_for(range, 6), 4 * HOUR);
        assert_aligned(&ticks, range, 4 * HOUR);
        let labels: Vec<&str> = ticks.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(
            labels,
            ["16:00", "20:00", "Nov 30", "04:00", "08:00", "12:00"]
        );
    }

    #[test]
    fn seven_days_uses_dates() {
        let axis = TimeAxis::default();
        let range = window(7 * DAY);
        let ticks = axis.ticks(range, 8);
        assert_eq!(TimeAxis::step_for(range, 8), DAY);
        assert_aligned(&ticks, range, DAY);
        assert_eq!(ticks.len(), 7);
        assert_eq!(ticks[0].label, "Nov 24");
        assert_eq!(ticks.last().unwrap().label, "Nov 30");
    }

    #[test]
    fn local_offset_aligns_to_local_hours() {
        let offset = UtcOffset::from_hms(5, 30, 0).unwrap();
        let axis = TimeAxis::new(offset);
        let range = window(DAY);
        let ticks = axis.ticks(range, 6);
        let shift = 5 * HOUR + 30 * MINUTE;
        assert!(ticks
            .iter()
            .all(|t| (t.at + shift).rem_euclid(4 * HOUR) == 0));
        assert!(ticks.iter().any(|t| t.label == "Nov 30"));
    }

    #[test]
    fn nice_scale_rounds_outward() {
        let s = NiceScale::new(3.2, 97.1, 5);
        assert_eq!((s.min, s.max, s.step), (0.0, 100.0, 20.0));
        assert_eq!(s.ticks, vec![0.0, 20.0, 40.0, 60.0, 80.0, 100.0]);
        let flat = NiceScale::new(5.0, 5.0, 4);
        assert!(flat.min < 5.0 && flat.max > 5.0);
        let bad = NiceScale::new(f32::NAN, 1.0, 4);
        assert!(bad.max > bad.min);
        let small = NiceScale::new(0.0, 2.0, 5);
        assert_eq!((small.step, small.max), (0.5, 2.0));
    }

    #[test]
    fn point_label_adds_date_for_long_windows() {
        let axis = TimeAxis::default();
        assert_eq!(axis.point_label(NOW, window(HOUR)), "14:07:23");
        assert_eq!(axis.point_label(NOW, window(7 * DAY)), "Nov 30 14:07:23");
    }
}
