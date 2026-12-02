//! Gauges: one eased ring per configured percent-shaped tile.

use std::collections::HashMap;

use iced::widget::{container, text, Row};
use iced::{Element, Length, Size};
use serde_json::Value;

use crate::config::NetworkRateUnit;
use crate::kit::chart::Tone;
use crate::kit::gauge::GaugeState;
use crate::motion::{Animate, FramePace, MotionClock};
use crate::theme::Palette;
use crate::widgets::lib::feed::FeedState;
use crate::widgets::lib::tiles::{
    build_tiles, is_percent_tile_id, resolve_tile_ids, TileValue, GAUGE_DEFAULT_TILE_IDS,
};

/// Three 56 px rings with 8 px gaps plus chrome, with a little vertical slack for labels.
pub const MIN_SIZE: Size = Size::new(200.0, 80.0);
/// A ring's fixed size, in the window and in the Widgets page preview.
pub const GAUGE_SIZE: f32 = 56.0;
const GAUGE_THICKNESS: f32 = 6.0;
const GAUGE_GAP: f32 = 8.0;

/// Status band of a reading; no reading yet is informational.
pub fn status_tone(value: Option<f64>) -> Tone {
    match value {
        None => Tone::Info,
        Some(v) if v >= 90.0 => Tone::Danger,
        Some(v) if v >= 70.0 => Tone::Warning,
        Some(_) => Tone::Success,
    }
}

fn clamp_pct(value: Option<f64>) -> f32 {
    value
        .filter(|v| v.is_finite())
        .map_or(0.0, |v| v.clamp(0.0, 100.0) as f32)
}

/// One ring with the tile it shows.
#[derive(Debug)]
pub struct GaugeTile {
    value: TileValue,
    gauge: GaugeState,
}

impl GaugeTile {
    pub fn new(value: TileValue) -> Self {
        let gauge = GaugeState::new(clamp_pct(value.raw), status_tone(value.raw));
        Self { value, gauge }
    }

    pub fn value(&self) -> &TileValue {
        &self.value
    }

    /// Eases the ring to the tile's new reading.
    pub fn set(&mut self, value: TileValue, clock: &MotionClock) {
        self.gauge
            .set(clamp_pct(value.raw), status_tone(value.raw), clock);
        self.value = value;
    }

    pub fn view<'a, M: 'a>(
        &'a self,
        palette: &Palette,
        clock: &MotionClock,
        pace: Option<FramePace>,
    ) -> Element<'a, M> {
        let gauge: Element<'a, M> = self
            .gauge
            .view(clock, palette)
            .paced(pace)
            .size(GAUGE_SIZE)
            .thickness(GAUGE_THICKNESS)
            .label(self.value.label.clone())
            .loading(self.value.raw.is_none())
            .into();
        container(gauge).width(GAUGE_SIZE).height(GAUGE_SIZE).into()
    }
}

impl Animate for GaugeTile {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.gauge.is_animating(clock)
    }
}

#[derive(Debug)]
pub struct GaugesBody {
    settings: Value,
    gauges: Vec<GaugeTile>,
}

impl GaugesBody {
    pub fn new(settings: &Value) -> Self {
        Self {
            settings: settings.clone(),
            gauges: Vec::new(),
        }
    }

    pub fn set_settings(&mut self, settings: &Value) {
        self.settings = settings.clone();
    }

    /// Every configured percent-shaped tile gets a ring; a missing GPU drops its ring.
    pub fn apply(&mut self, feed: &FeedState, unit: NetworkRateUnit, clock: &MotionClock) {
        let snapshot = feed.snapshot.as_deref();
        let ids: Vec<String> =
            resolve_tile_ids(&GAUGE_DEFAULT_TILE_IDS, &self.settings, snapshot, false)
                .into_iter()
                .filter(|id| is_percent_tile_id(id))
                .collect();
        let mut previous: HashMap<String, GaugeTile> = self
            .gauges
            .drain(..)
            .map(|g| (g.value.id.clone(), g))
            .collect();
        for value in build_tiles(snapshot, &ids, unit) {
            let gauge = match previous.remove(&value.id) {
                Some(mut gauge) => {
                    gauge.set(value, clock);
                    gauge
                }
                None => GaugeTile::new(value),
            };
            self.gauges.push(gauge);
        }
    }

    pub fn view<'a, M: 'a>(
        &'a self,
        palette: &Palette,
        clock: &MotionClock,
        pace: Option<FramePace>,
    ) -> Element<'a, M> {
        if self.gauges.is_empty() {
            return container(
                text("Nothing selected. Open the Items list and pick what to show.")
                    .size(12)
                    .color(palette.text_muted),
            )
            .center(Length::Fill)
            .into();
        }
        let rings = self.gauges.iter().map(|g| g.view(palette, clock, pace));
        container(Row::with_children(rings).spacing(GAUGE_GAP).wrap())
            .center(Length::Fill)
            .clip(true)
            .into()
    }
}

impl Animate for GaugesBody {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.gauges.iter().any(|g| g.is_animating(clock))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use serde_json::json;

    use super::*;
    use crate::widgets::lib::fixtures::snapshot;

    #[test]
    fn status_bands_match_the_overview() {
        assert_eq!(status_tone(None), Tone::Info);
        assert_eq!(status_tone(Some(95.0)), Tone::Danger);
        assert_eq!(status_tone(Some(90.0)), Tone::Danger);
        assert_eq!(status_tone(Some(70.0)), Tone::Warning);
        assert_eq!(status_tone(Some(10.0)), Tone::Success);
    }

    #[test]
    fn only_percent_tiles_become_rings_and_a_missing_gpu_drops_its_ring() {
        let clock = MotionClock::new(Instant::now(), true);
        let settings = json!({ "tiles": ["cpu-load", "cpu-temp", "gpu-load", "memory"] });
        let mut body = GaugesBody::new(&settings);
        let feed = FeedState {
            snapshot: Some(Arc::new(snapshot())),
            ..FeedState::default()
        };
        body.apply(&feed, NetworkRateUnit::Bits, &clock);
        let ids: Vec<_> = body.gauges.iter().map(|g| g.value.id.as_str()).collect();
        assert_eq!(ids, vec!["cpu-load", "memory"]);
    }
}
