//! One metric tile: a border in its group colour, the label, the value and an eased
//! five-minute sparkline. Shared by every tile-strip kind and the Widgets page preview.

use iced::widget::{column, container, row, space, text};
use iced::{Background, Border, Element, Length};

use crate::kit::sparkline::{SparkRange, SparklineState};
use crate::motion::{Animate, FramePace, MotionClock};
use crate::theme::color::with_alpha;
use crate::theme::Palette;
use crate::widgets::layout::TileArrangement;
use crate::widgets::lib::sparkline::{
    SparklineSample, SparklineSeed, TileHistory, SPARKLINE_WINDOW_MS,
};
use crate::widgets::lib::tiles::{is_temperature_tile_id, ChartConfig, ChartScale, TileValue};

/// One-second slots across the five-minute window.
pub const SPARKLINE_SLOTS: usize = (SPARKLINE_WINDOW_MS / 1_000) as usize;
const PERCENT_RANGE: SparkRange = SparkRange::Fixed {
    min: 0.0,
    max: 100.0,
};
const LABEL_SIZE: f32 = 10.5;
const VALUE_SIZE: f32 = 12.0;

/// Tile density: the full strip or the compact layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileSize {
    Full,
    Compact,
}

impl TileSize {
    /// The narrowest a tile may get before its row scrolls.
    pub fn min_width(self) -> f32 {
        match self {
            Self::Full => super::full::TILE_MIN_WIDTH,
            Self::Compact => super::compact_horizontal::TILE_MIN_WIDTH,
        }
    }

    fn padding(self) -> [f32; 2] {
        match self {
            Self::Full => [2.0, 4.0],
            Self::Compact => [1.0, 3.0],
        }
    }

    /// Sparkline height in the stacked arrangement when the tile has no spare height.
    fn chart_height(self) -> f32 {
        match self {
            Self::Full => 32.0,
            Self::Compact => 18.0,
        }
    }
}

/// Percent tiles stay pinned to 0-100 and temperature tiles to the widget's temperature range
/// unless the widget asks for a dynamic scale; everything else auto-scales from zero.
pub fn spark_range(tile: &TileValue, config: ChartConfig) -> SparkRange {
    if config.scale == Some(ChartScale::Dynamic) {
        SparkRange::AutoFromZero
    } else if tile.is_percent {
        PERCENT_RANGE
    } else if is_temperature_tile_id(&tile.id) {
        SparkRange::Fixed {
            min: config.temp_range.min as f32,
            max: config.temp_range.max as f32,
        }
    } else {
        SparkRange::AutoFromZero
    }
}

/// A tile's live value plus its sparkline history.
#[derive(Debug)]
pub struct TileState {
    value: TileValue,
    history: TileHistory,
    spark: SparklineState,
    range: SparkRange,
}

impl TileState {
    pub fn new(value: TileValue, config: ChartConfig) -> Self {
        let range = spark_range(&value, config);
        Self {
            value,
            history: TileHistory::default(),
            spark: SparklineState::new(SPARKLINE_SLOTS, range),
            range,
        }
    }

    pub fn value(&self) -> &TileValue {
        &self.value
    }

    pub fn history(&self) -> &TileHistory {
        &self.history
    }

    /// Takes the tile's newest value; `ts` is the snapshot time the reading belongs to.
    pub fn set_value(
        &mut self,
        value: TileValue,
        ts: Option<i64>,
        config: ChartConfig,
        clock: &MotionClock,
    ) {
        let range = spark_range(&value, config);
        if range != self.range {
            self.range = range;
            self.spark = SparklineState::new(SPARKLINE_SLOTS, range);
            self.spark
                .replace(&self.history.slots(SPARKLINE_SLOTS + 1), clock);
        }
        if let (Some(raw), Some(ts)) = (value.raw, ts) {
            let previous = self.history.newest();
            let sample = SparklineSample { ts, value: raw };
            if self.history.append(sample, SPARKLINE_WINDOW_MS) {
                for slot in self.history.slots_after(previous, SPARKLINE_SLOTS + 1) {
                    self.spark.push(slot, clock);
                }
            }
        }
        self.value = value;
    }

    /// Merges stored history; the sparkline eases into the merged window.
    pub fn merge_seed(&mut self, seed: &SparklineSeed, clock: &MotionClock) {
        if self.history.merge(seed, SPARKLINE_WINDOW_MS) {
            self.spark
                .replace(&self.history.slots(SPARKLINE_SLOTS + 1), clock);
        }
    }

    /// `pace` makes the sparkline redraw its own window while it eases.
    pub fn view<'a, M: 'a>(
        &'a self,
        size: TileSize,
        arrangement: TileArrangement,
        palette: &Palette,
        clock: &MotionClock,
        pace: Option<FramePace>,
    ) -> Element<'a, M> {
        let p = *palette;
        let color = self.value.group.tone().color(&p);
        let label = text(self.value.label.as_str())
            .size(LABEL_SIZE)
            .color(p.text_secondary)
            .wrapping(text::Wrapping::None);
        let value = text(self.value.value.as_str())
            .size(VALUE_SIZE)
            .color(p.text)
            .wrapping(text::Wrapping::None);
        let spark = self.spark.view(clock, color).paced(pace);
        let content: Element<'a, M> = match arrangement {
            TileArrangement::SideBySide => row![
                column![label, space().height(Length::Fill), value]
                    .width(Length::FillPortion(1))
                    .height(Length::Fill)
                    .clip(true),
                container(spark.height(Length::Fill))
                    .width(Length::FillPortion(1))
                    .height(Length::Fill),
            ]
            .spacing(4)
            .into(),
            TileArrangement::Stacked => column![
                label,
                container(spark.height(Length::Fill))
                    .height(Length::Fill)
                    .max_height(size.chart_height() * 4.0),
                value,
            ]
            .spacing(1)
            .clip(true)
            .into(),
        };
        container(content)
            .padding(size.padding())
            .width(Length::Fill)
            .height(Length::Fill)
            .clip(true)
            .style(move |_| container::Style {
                text_color: Some(p.text),
                background: Some(Background::Color(with_alpha(p.raised, p.raised.a * 0.6))),
                border: Border {
                    color,
                    width: 1.0,
                    radius: 4.0.into(),
                },
                ..container::Style::default()
            })
            .into()
    }
}

impl Animate for TileState {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.spark.is_animating(clock)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::widgets::lib::tiles::{TempRange, TileGroup};

    fn value(raw: Option<f64>, is_percent: bool) -> TileValue {
        TileValue {
            id: "cpu-load".into(),
            group: TileGroup::Cpu,
            label: "CPU".into(),
            value: "x".into(),
            raw,
            is_percent,
        }
    }

    fn temp(id: &str) -> TileValue {
        TileValue {
            id: id.into(),
            group: TileGroup::Gpu,
            label: "Temp".into(),
            value: "x".into(),
            raw: None,
            is_percent: false,
        }
    }

    fn config(scale: Option<ChartScale>) -> ChartConfig {
        ChartConfig {
            scale,
            ..ChartConfig::default()
        }
    }

    #[test]
    fn percent_tiles_pin_unless_dynamic() {
        let pct = value(None, true);
        assert_eq!(spark_range(&pct, config(None)), PERCENT_RANGE);
        assert_eq!(
            spark_range(&pct, config(Some(ChartScale::Absolute))),
            PERCENT_RANGE
        );
        assert_eq!(
            spark_range(&pct, config(Some(ChartScale::Dynamic))),
            SparkRange::AutoFromZero
        );
        assert_eq!(
            spark_range(&value(None, false), config(None)),
            SparkRange::AutoFromZero
        );
    }

    #[test]
    fn temperature_tiles_default_to_zero_through_one_hundred() {
        assert_eq!(
            spark_range(&temp("gpu-temp"), ChartConfig::default()),
            PERCENT_RANGE
        );
        assert_eq!(
            spark_range(&temp("cpu-temp"), config(Some(ChartScale::Absolute))),
            PERCENT_RANGE
        );
    }

    #[test]
    fn temperature_tiles_use_the_configured_range_unless_dynamic() {
        let custom = ChartConfig {
            scale: None,
            temp_range: TempRange::new(20.0, 90.0),
        };
        assert_eq!(
            spark_range(&temp("gpu-temp"), custom),
            SparkRange::Fixed {
                min: 20.0,
                max: 90.0
            }
        );
        let dynamic = ChartConfig {
            scale: Some(ChartScale::Dynamic),
            ..custom
        };
        assert_eq!(
            spark_range(&temp("gpu-temp"), dynamic),
            SparkRange::AutoFromZero
        );
    }

    #[test]
    fn an_invalid_temperature_range_falls_back_to_the_default() {
        let bad = ChartConfig {
            scale: None,
            temp_range: TempRange::new(90.0, 20.0),
        };
        assert_eq!(spark_range(&temp("cpu-temp"), bad), PERCENT_RANGE);
    }

    #[test]
    fn unknown_readings_never_reach_the_history() {
        let clock = MotionClock::new(Instant::now(), true);
        let cfg = ChartConfig::default();
        let mut tile = TileState::new(value(None, true), cfg);
        tile.set_value(value(None, true), Some(1_000), cfg, &clock);
        assert!(tile.history().is_empty());
        tile.set_value(value(Some(10.0), true), Some(2_000), cfg, &clock);
        tile.set_value(value(Some(20.0), true), Some(3_000), cfg, &clock);
        assert_eq!(tile.history().len(), 2);
        assert_eq!(tile.spark.len(), 2);
    }

    #[test]
    fn a_seed_fills_the_sparkline() {
        let clock = MotionClock::new(Instant::now(), true);
        let cfg = ChartConfig::default();
        let mut tile = TileState::new(value(Some(5.0), true), cfg);
        tile.set_value(value(Some(5.0), true), Some(10_000), cfg, &clock);
        tile.merge_seed(
            &SparklineSeed {
                ts: vec![7_000, 8_000, 9_000],
                values: vec![1.0, 2.0, 3.0],
            },
            &clock,
        );
        assert_eq!(tile.history().len(), 4);
        assert_eq!(tile.spark.len(), 4);
    }
}
