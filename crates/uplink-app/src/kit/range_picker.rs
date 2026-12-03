//! Shared history time-range presets and the segmented picker that selects them.

use iced::widget::{text, Row};
use iced::Element;
use uplink_proto::query::{TimeRange, UnixMs};

use crate::kit::chart::PointCountOptions;
use crate::kit::focus_button::focus_button;
use crate::theme::{ButtonKind, Palette};

const SECOND: i64 = 1_000;
const MINUTE: i64 = 60 * SECOND;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// History window presets. Each maps to the store rollup tier that serves it (raw 1 s, 1 min,
/// 1 h), which bounds how many points the range can ever hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TimeRangePreset {
    FiveMinutes,
    OneHour,
    OneDay,
    SevenDays,
    ThirtyDays,
    OneYear,
}

impl TimeRangePreset {
    /// Every preset; resources history offers all of them.
    pub const ALL: &'static [Self] = &[
        Self::FiveMinutes,
        Self::OneHour,
        Self::OneDay,
        Self::SevenDays,
        Self::ThirtyDays,
        Self::OneYear,
    ];

    /// Network and reachability history stop at 30 days.
    pub const UP_TO_30_DAYS: &'static [Self] = &[
        Self::FiveMinutes,
        Self::OneHour,
        Self::OneDay,
        Self::SevenDays,
        Self::ThirtyDays,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::FiveMinutes => "5m",
            Self::OneHour => "1h",
            Self::OneDay => "24h",
            Self::SevenDays => "7d",
            Self::ThirtyDays => "30d",
            Self::OneYear => "1y",
        }
    }

    pub const fn label(self) -> &'static str {
        self.id()
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|p| p.id() == id)
    }

    pub const fn duration_ms(self) -> i64 {
        match self {
            Self::FiveMinutes => 5 * MINUTE,
            Self::OneHour => HOUR,
            Self::OneDay => DAY,
            Self::SevenDays => 7 * DAY,
            Self::ThirtyDays => 30 * DAY,
            Self::OneYear => 365 * DAY,
        }
    }

    /// Sample interval of the rollup tier the store serves for this range.
    pub const fn sample_interval_ms(self) -> i64 {
        match self {
            Self::FiveMinutes | Self::OneHour | Self::OneDay => SECOND,
            Self::SevenDays | Self::ThirtyDays => MINUTE,
            Self::OneYear => HOUR,
        }
    }

    /// Most samples the range can contain at its tier's granularity.
    pub const fn max_points(self) -> u32 {
        let d = self.duration_ms();
        let i = self.sample_interval_ms();
        ((d + i - 1) / i) as u32
    }

    /// `[now - duration, now)`.
    pub const fn window_ending_at(self, now_ms: UnixMs) -> TimeRange {
        TimeRange::new(now_ms - self.duration_ms(), now_ms)
    }

    /// Points worth requesting for a chart `pixel_width` wide: the pixel-derived count capped
    /// at what the range can hold, so a chart never asks for an un-ranged history.
    pub fn point_count(self, pixel_width: f32, options: &PointCountOptions) -> u32 {
        options.point_count(pixel_width).min(self.max_points())
    }
}

/// [`TimeRangePreset::point_count`] as a free function.
pub fn chart_point_count(
    pixel_width: f32,
    preset: TimeRangePreset,
    options: &PointCountOptions,
) -> u32 {
    preset.point_count(pixel_width, options)
}

/// Segmented preset picker. `selected` is `None` while a brushed or zoomed custom window is
/// shown, so no preset reads as active.
pub struct RangePicker<'a, M> {
    presets: &'a [TimeRangePreset],
    selected: Option<TimeRangePreset>,
    on_select: Box<dyn Fn(TimeRangePreset) -> M + 'a>,
    palette: Palette,
}

impl<'a, M: Clone + 'a> RangePicker<'a, M> {
    pub fn new(
        presets: &'a [TimeRangePreset],
        selected: Option<TimeRangePreset>,
        palette: Palette,
        on_select: impl Fn(TimeRangePreset) -> M + 'a,
    ) -> Self {
        Self {
            presets,
            selected,
            on_select: Box::new(on_select),
            palette,
        }
    }

    pub fn view(self) -> Element<'a, M> {
        let buttons = self.presets.iter().map(|&preset| {
            let active = self.selected == Some(preset);
            let kind = if active {
                ButtonKind::Primary
            } else {
                ButtonKind::Ghost
            };
            focus_button(self.palette, text(preset.label()).size(12))
                .padding([3, 10])
                .style(self.palette.button(kind))
                .on_press((self.on_select)(preset))
                .into()
        });
        Row::with_children(buttons).spacing(4).into()
    }
}

impl<'a, M: Clone + 'a> From<RangePicker<'a, M>> for Element<'a, M> {
    fn from(picker: RangePicker<'a, M>) -> Self {
        picker.view()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip() {
        for preset in TimeRangePreset::ALL {
            assert_eq!(TimeRangePreset::from_id(preset.id()), Some(*preset));
        }
        assert_eq!(TimeRangePreset::from_id("2h"), None);
        assert!(!TimeRangePreset::UP_TO_30_DAYS.contains(&TimeRangePreset::OneYear));
    }

    #[test]
    fn window_ends_at_now() {
        let w = TimeRangePreset::OneHour.window_ending_at(10_000_000);
        assert_eq!(w, TimeRange::new(10_000_000 - 3_600_000, 10_000_000));
    }

    #[test]
    fn max_points_per_tier() {
        let got: Vec<u32> = TimeRangePreset::ALL
            .iter()
            .map(|p| p.max_points())
            .collect();
        assert_eq!(got, vec![300, 3_600, 86_400, 10_080, 43_200, 8_760]);
    }

    // Cases ported from chartPointCount.test.ts.
    #[test]
    fn floors_at_min_points_for_unmeasured_width() {
        let d = PointCountOptions::default();
        assert_eq!(chart_point_count(0.0, TimeRangePreset::OneHour, &d), 2);
        assert_eq!(chart_point_count(-100.0, TimeRangePreset::OneHour, &d), 2);
    }

    #[test]
    fn one_point_per_two_px_below_the_cap() {
        let d = PointCountOptions::default();
        assert_eq!(chart_point_count(600.0, TimeRangePreset::OneYear, &d), 300);
        assert_eq!(chart_point_count(601.0, TimeRangePreset::OneYear, &d), 300);
    }

    #[test]
    fn wide_chart_caps_at_range_ceiling() {
        let d = PointCountOptions::default();
        assert_eq!(TimeRangePreset::FiveMinutes.max_points(), 300);
        assert_eq!(
            chart_point_count(100_000.0, TimeRangePreset::FiveMinutes, &d),
            300
        );
    }

    #[test]
    fn cap_changes_with_range_at_same_width() {
        let d = PointCountOptions::default();
        let count = |p| chart_point_count(100_000.0, p, &d);
        assert_eq!(
            count(TimeRangePreset::FiveMinutes),
            TimeRangePreset::FiveMinutes.max_points()
        );
        assert_eq!(
            count(TimeRangePreset::OneHour),
            TimeRangePreset::OneHour.max_points()
        );
        assert_eq!(
            count(TimeRangePreset::OneYear),
            TimeRangePreset::OneYear.max_points()
        );
        assert!(count(TimeRangePreset::FiveMinutes) < count(TimeRangePreset::OneHour));
        assert!(count(TimeRangePreset::OneHour) < count(TimeRangePreset::OneYear));
    }
}
