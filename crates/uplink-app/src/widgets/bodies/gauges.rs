//! Gauges: one eased ring per configured percent-shaped tile.

use std::collections::HashMap;

use iced::alignment::Horizontal;
use iced::widget::{column, container, responsive, text, Column, Row};
use iced::{Color, Element, Length, Size};
use serde_json::Value;

use crate::config::NetworkRateUnit;
use crate::kit::chart::Tone;
use crate::kit::gauge::GaugeState;
use crate::motion::{Animate, Easing, FramePace, MotionClock, MotionDuration};
use crate::theme::Palette;
use crate::widgets::lib::feed::FeedState;
use crate::widgets::lib::tiles::{
    build_tiles, is_percent_tile_id, resolve_item_colors, resolve_tile_ids, ItemColors, TileValue,
    GAUGE_DEFAULT_TILE_IDS,
};

/// One small ring with its title above it.
pub const MIN_SIZE: Size = Size::new(96.0, 80.0);
/// The ring size in the Widgets page preview; also the diameter below which the title moves
/// above the ring because it no longer fits inside.
pub const GAUGE_SIZE: f32 = 56.0;
const RING_MIN: f32 = 36.0;
const RING_MAX: f32 = 220.0;
const GAUGE_GAP: f32 = 8.0;
/// Room for the title when it sits above a ring.
const TITLE_HEIGHT: f32 = 16.0;

/// How the rings are laid out in a given space.
#[derive(Debug, Clone, Copy, PartialEq)]
struct RingLayout {
    columns: usize,
    diameter: f32,
    title_above: bool,
}

impl RingLayout {
    /// Ring diameter for a cell, and whether the title has to leave the ring to fit.
    fn fit_cell(cell_w: f32, cell_h: f32) -> (f32, bool) {
        let inside = cell_w.min(cell_h);
        if inside >= GAUGE_SIZE {
            return (inside.min(RING_MAX), false);
        }
        let above = cell_w.min(cell_h - TITLE_HEIGHT);
        (above.clamp(RING_MIN, RING_MAX), true)
    }

    /// The column count that gives `count` rings the largest diameter in `width` x `height`.
    fn plan(count: usize, width: f32, height: f32) -> Self {
        let mut best = Self {
            columns: 1,
            diameter: 0.0,
            title_above: false,
        };
        for columns in 1..=count.max(1) {
            let rows = count.max(1).div_ceil(columns);
            let cell_w = (width - GAUGE_GAP * (columns - 1) as f32) / columns as f32;
            let cell_h = (height - GAUGE_GAP * (rows - 1) as f32) / rows as f32;
            let (diameter, title_above) = Self::fit_cell(cell_w, cell_h);
            if diameter > best.diameter + 0.01 {
                best = Self {
                    columns,
                    diameter,
                    title_above,
                };
            }
        }
        best
    }
}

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

/// The item colour the ring shows instead of its status tone: only while the reading is below
/// the warning band, so warning and danger always show.
fn ring_color(value: Option<f64>, color: Option<Color>) -> Option<Color> {
    color.filter(|_| !matches!(status_tone(value), Tone::Warning | Tone::Danger))
}

/// One ring with the tile it shows.
#[derive(Debug)]
pub struct GaugeTile {
    value: TileValue,
    gauge: GaugeState,
    color: Option<Color>,
}

impl GaugeTile {
    /// `color` is the item colour, if one was chosen.
    pub fn new(value: TileValue, color: Option<Color>) -> Self {
        let gauge = GaugeState::with_motion(
            clamp_pct(value.raw),
            status_tone(value.raw),
            MotionDuration::WidgetGlide,
            Easing::Linear,
        )
        .with_color(ring_color(value.raw, color));
        Self {
            value,
            gauge,
            color,
        }
    }

    pub fn value(&self) -> &TileValue {
        &self.value
    }

    /// Eases the ring to the tile's new reading.
    pub fn set(&mut self, value: TileValue, clock: &MotionClock) {
        self.gauge
            .set(clamp_pct(value.raw), status_tone(value.raw), clock);
        self.gauge
            .set_color(ring_color(value.raw, self.color), clock);
        self.value = value;
    }

    /// Takes a new item colour; `None` returns to the status colours.
    pub fn set_color(&mut self, color: Option<Color>, clock: &MotionClock) {
        self.color = color;
        self.gauge
            .set_color(ring_color(self.value.raw, color), clock);
    }

    /// The ring colour on screen now.
    pub fn ring(&self, palette: &Palette, clock: &MotionClock) -> Color {
        self.gauge.color(palette, clock)
    }

    pub fn view<'a, M: 'a>(
        &'a self,
        palette: &Palette,
        clock: &MotionClock,
        pace: Option<FramePace>,
    ) -> Element<'a, M> {
        self.sized_view(palette, clock, pace, GAUGE_SIZE, false)
    }

    /// A ring `diameter` wide; the title sits above it when `title_above`, inside otherwise.
    fn sized_view<'a, M: 'a>(
        &'a self,
        palette: &Palette,
        clock: &MotionClock,
        pace: Option<FramePace>,
        diameter: f32,
        title_above: bool,
    ) -> Element<'a, M> {
        let mut gauge = self
            .gauge
            .view(clock, palette)
            .paced(pace)
            .size(diameter)
            .thickness((diameter * 0.11).clamp(4.0, 14.0))
            .loading(self.value.raw.is_none());
        if !title_above {
            gauge = gauge.label(self.value.label.clone());
        }
        let ring: Element<'a, M> = container(gauge).width(diameter).height(diameter).into();
        if !title_above {
            return ring;
        }
        column![
            text(self.value.label.clone())
                .size(11)
                .color(palette.text_muted),
            ring
        ]
        .align_x(Horizontal::Center)
        .into()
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
    colors: ItemColors,
    gauges: Vec<GaugeTile>,
}

impl GaugesBody {
    pub fn new(settings: &Value) -> Self {
        Self {
            settings: settings.clone(),
            colors: resolve_item_colors(settings),
            gauges: Vec::new(),
        }
    }

    pub fn set_settings(&mut self, settings: &Value) {
        self.settings = settings.clone();
        self.colors = resolve_item_colors(settings);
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
            let color = self.colors.get(&value.id).map(|c| c.color());
            let gauge = match previous.remove(&value.id) {
                Some(mut gauge) => {
                    gauge.color = color;
                    gauge.set(value, clock);
                    gauge
                }
                None => GaugeTile::new(value, color),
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
        let p = *palette;
        let clock = *clock;
        responsive(move |space| {
            let layout = RingLayout::plan(self.gauges.len(), space.width, space.height);
            let rows = self.gauges.chunks(layout.columns).map(|chunk| {
                let rings = chunk
                    .iter()
                    .map(|g| g.sized_view(&p, &clock, pace, layout.diameter, layout.title_above));
                Row::with_children(rings).spacing(GAUGE_GAP)
            });
            container(
                Column::with_children(rows.map(Element::from))
                    .spacing(GAUGE_GAP)
                    .align_x(Horizontal::Center),
            )
            .center(Length::Fill)
            .clip(true)
            .into()
        })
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
    fn rings_grow_with_the_space_and_reflow_to_the_shape() {
        let wide = RingLayout::plan(3, 600.0, 100.0);
        assert_eq!(wide.columns, 3);
        assert!(!wide.title_above);
        let tall = RingLayout::plan(3, 100.0, 600.0);
        assert_eq!(tall.columns, 1);
        let big = RingLayout::plan(3, 900.0, 900.0);
        assert!(big.diameter > GAUGE_SIZE);
        assert!(big.diameter <= RING_MAX);
    }

    #[test]
    fn a_small_ring_moves_its_title_above_and_never_drops_below_the_floor() {
        let tight = RingLayout::plan(1, 80.0, 50.0);
        assert!(tight.title_above);
        assert_eq!(tight.diameter, RING_MIN);
        let roomy = RingLayout::plan(1, 80.0, 80.0);
        assert!(!roomy.title_above);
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

    fn cpu(raw: f64) -> TileValue {
        TileValue {
            id: "cpu-load".into(),
            group: crate::widgets::lib::tiles::TileGroup::Cpu,
            label: "CPU".into(),
            value: format!("{raw}%"),
            raw: Some(raw),
            is_percent: true,
            link_max_bytes_per_sec: None,
        }
    }

    #[test]
    fn an_item_color_shows_only_while_the_reading_is_normal() {
        let p = Palette::default();
        let clock = MotionClock::new(Instant::now(), true);
        let orange = Color::from_rgb8(255, 136, 0);
        let mut tile = GaugeTile::new(cpu(20.0), Some(orange));
        assert_eq!(tile.ring(&p, &clock), orange);
        tile.set(cpu(75.0), &clock);
        assert_eq!(tile.ring(&p, &clock), p.warning);
        tile.set(cpu(95.0), &clock);
        assert_eq!(tile.ring(&p, &clock), p.danger);
        tile.set(cpu(30.0), &clock);
        assert_eq!(tile.ring(&p, &clock), orange);
        tile.set_color(None, &clock);
        assert_eq!(tile.ring(&p, &clock), p.success);
        assert_eq!(
            GaugeTile::new(cpu(92.0), Some(orange)).ring(&p, &clock),
            p.danger
        );
    }

    #[test]
    fn a_ring_glides_across_one_sample_interval() {
        let t0 = Instant::now();
        let mut tile = GaugeTile::new(cpu(0.0), None);
        tile.set(cpu(100.0), &MotionClock::new(t0, false));
        let at = |ms| {
            tile.gauge.value(&MotionClock::new(
                t0 + std::time::Duration::from_millis(ms),
                false,
            ))
        };
        assert!((at(500) - 50.0).abs() < 1.0, "linear glide");
        assert!(at(900) < 95.0, "still moving late in the interval");
        assert!((at(1_000) - 100.0).abs() < 0.01);
    }

    #[test]
    fn a_settings_change_recolors_the_rings_on_the_next_apply() {
        let clock = MotionClock::new(Instant::now(), true);
        let p = Palette::default();
        let feed = FeedState {
            snapshot: Some(Arc::new(snapshot())),
            ..FeedState::default()
        };
        let mut body = GaugesBody::new(&json!({ "tiles": ["memory"] }));
        body.apply(&feed, NetworkRateUnit::Bits, &clock);
        assert_eq!(body.gauges[0].ring(&p, &clock), p.success);
        body.set_settings(&json!({ "tiles": ["memory"], "colors": { "memory": "#123456" } }));
        body.apply(&feed, NetworkRateUnit::Bits, &clock);
        assert_eq!(
            body.gauges[0].ring(&p, &clock),
            Color::from_rgb8(0x12, 0x34, 0x56)
        );
    }
}
