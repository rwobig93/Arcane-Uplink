//! Memory grid: the Memory tab's allocation grid over its legend. Its data is not in the widget
//! broadcast; [`crate::widgets::memory_feed`] polls for it.

use iced::widget::{column, container, text};
use iced::{Element, Length, Size};
use serde_json::{json, Value};

use crate::features::resources::memory::client::Loaded;
use crate::features::resources::memory::{grid, model};
use crate::kit::memory_grid::{LegendOptions, MemoryGridState, Slice};
use crate::motion::{Animate, FramePace, MotionClock};
use crate::theme::Palette;

/// Fits the grid and all seven legend entries with both options on.
pub const MIN_SIZE: Size = Size::new(380.0, 150.0);
/// A new widget opens larger than its minimum, so the grid has room.
pub const DEFAULT_SIZE: Size = Size::new(440.0, 240.0);
/// Gaps tighter than the Memory tab's, so the legend leaves the grid its room.
const ENTRY_GAP: f32 = 8.0;
const LINE_GAP: f32 = 2.0;
const GRID_GAP: f32 = 6.0;

pub const SHOW_PERCENT: &str = "showPercent";
pub const SHOW_VALUE: &str = "showValue";

/// The widget's two legend switches, as stored in its settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemorySettings {
    pub show_percent: bool,
    pub show_value: bool,
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            show_percent: true,
            show_value: true,
        }
    }
}

impl MemorySettings {
    /// A missing or invalid key takes its default.
    pub fn parse(settings: &Value) -> Self {
        let default = Self::default();
        let flag = |key, default| {
            settings
                .get(key)
                .and_then(Value::as_bool)
                .unwrap_or(default)
        };
        Self {
            show_percent: flag(SHOW_PERCENT, default.show_percent),
            show_value: flag(SHOW_VALUE, default.show_value),
        }
    }

    pub fn to_value(self) -> Value {
        json!({ SHOW_PERCENT: self.show_percent, SHOW_VALUE: self.show_value })
    }

    /// `settings` with `key` switched, keeping every other key it holds.
    pub fn switched(settings: &Value, key: &str, on: bool) -> Value {
        let mut object = settings.as_object().cloned().unwrap_or_default();
        object.insert(key.to_owned(), Value::Bool(on));
        Value::Object(object)
    }

    fn legend(self) -> LegendOptions {
        LegendOptions {
            percent: self.show_percent,
            value: self.show_value,
        }
    }
}

/// One answer of the agent, as the grid draws it.
#[derive(Debug, Clone)]
pub struct MemoryReading {
    slices: Vec<Slice>,
    total: u64,
}

impl MemoryReading {
    pub fn new(loaded: &Loaded) -> Self {
        let model = model::build(&loaded.processes, &loaded.breakdown);
        Self {
            slices: grid::slices(&model),
            total: model.allocation.total(),
        }
    }

    #[cfg(test)]
    pub fn sample() -> Self {
        use uplink_proto::resources::MemoryBreakdown;

        Self::new(&Loaded {
            processes: Vec::new(),
            breakdown: MemoryBreakdown {
                total: 1 << 34,
                free: Some(1 << 33),
                ..MemoryBreakdown::default()
            },
        })
    }
}

#[derive(Debug, Default)]
pub struct MemoryGridBody {
    grid: MemoryGridState,
    settings: MemorySettings,
    /// Why the latest request failed.
    problem: Option<String>,
}

impl MemoryGridBody {
    pub fn new(settings: &Value) -> Self {
        Self {
            settings: MemorySettings::parse(settings),
            ..Self::default()
        }
    }

    pub fn set_settings(&mut self, settings: &Value) {
        self.settings = MemorySettings::parse(settings);
    }

    /// A failure keeps the grid already shown.
    pub fn apply(&mut self, reading: &Result<MemoryReading, String>, clock: &MotionClock) {
        match reading {
            Ok(reading) => {
                self.grid.set(reading.slices.clone(), reading.total, clock);
                self.problem = None;
            }
            Err(reason) => self.problem = Some(reason.clone()),
        }
    }

    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    #[cfg(test)]
    pub fn loaded(&self) -> bool {
        !self.grid.is_empty()
    }

    #[cfg(test)]
    pub fn options(&self) -> LegendOptions {
        self.settings.legend()
    }

    pub fn view<'a, M: 'a>(
        &'a self,
        palette: &Palette,
        clock: &MotionClock,
        pace: Option<FramePace>,
    ) -> Element<'a, M> {
        if self.grid.is_empty() {
            let message = if self.problem.is_some() {
                "Memory breakdown unavailable"
            } else {
                "Loading memory use..."
            };
            return container(text(message).size(12).color(palette.text_muted))
                .center(Length::Fill)
                .into();
        }
        column![
            self.grid
                .view(clock, palette)
                .height(Length::Fill)
                .hover_tooltip(false)
                .paced(pace),
            self.grid
                .legend_spaced(palette, self.settings.legend(), ENTRY_GAP, LINE_GAP),
        ]
        .spacing(GRID_GAP)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }
}

impl Animate for MemoryGridBody {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.grid.is_animating(clock)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::memory_grid::{test_readings, Layout};
    use crate::kit::modal::test_layout::{lay_out, Layouter};
    use crate::widgets::layout::{CHROME_HEIGHT, CHROME_WIDTH};

    /// The smallest grid that still reads as one.
    const GRID_FLOOR: f32 = 40.0;
    /// One line of 12 px legend text, with room for font rounding.
    const ONE_LINE: f32 = 20.0;

    /// A body whose seven entries are as wide as a 1 TB machine can make them.
    fn widest() -> MemoryGridBody {
        let mut reading = MemoryReading::sample();
        for slice in &mut reading.slices {
            // 999.9 GiB of 1000 GiB, so every entry shows its longest size and share.
            slice.bytes = 9999 * (1 << 30) / 10;
        }
        reading.total = 1000 << 30;
        let mut body = MemoryGridBody::new(&Value::Null);
        body.apply(
            &Ok(reading),
            &MotionClock::new(std::time::Instant::now(), true),
        );
        body
    }

    /// The grid's height and each legend entry's bounds, inside a window of `size`.
    fn parts(body: &MemoryGridBody, size: Size) -> (f32, Vec<iced::Rectangle>) {
        let clock = MotionClock::new(std::time::Instant::now(), true);
        let element: Element<'_, ()> = body.view(&Palette::default(), &clock, None);
        let inner = Size::new(size.width - CHROME_WIDTH, size.height - CHROME_HEIGHT);
        let root = lay_out(element, inner.width, inner.height);
        let legend = &root.children()[1];
        let entries = legend
            .children()
            .iter()
            .map(|entry| entry.bounds() + iced::Vector::new(0.0, legend.bounds().y))
            .collect();
        (root.children()[0].size().height, entries)
    }

    #[test]
    fn the_grid_keeps_its_squares_whatever_the_reading_says() {
        let clock = MotionClock::new(std::time::Instant::now(), true);
        let layouter = Layouter::new();
        let readings = test_readings(&MemoryReading::sample().slices);
        for (percent, value) in [(false, false), (false, true), (true, false), (true, true)] {
            let settings = json!({ SHOW_PERCENT: percent, SHOW_VALUE: value });
            let mut body = MemoryGridBody::new(&settings);
            for width in (380..=1000).step_by(10) {
                for height in [150, 240, 320] {
                    let mut first = None;
                    for (slices, total) in &readings {
                        let reading = MemoryReading {
                            slices: slices.clone(),
                            total: *total,
                        };
                        body.apply(&Ok(reading), &clock);
                        let element: Element<'_, ()> = body.view(&Palette::default(), &clock, None);
                        let root = layouter.lay_out(
                            element,
                            width as f32 - CHROME_WIDTH,
                            height as f32 - CHROME_HEIGHT,
                        );
                        let canvas = root.children()[0].size();
                        let found = (canvas, Layout::fit(canvas));
                        assert_eq!(
                            *first.get_or_insert(found),
                            found,
                            "{width}x{height} {settings}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_minimum_and_default_sizes_show_the_grid_and_every_legend_entry() {
        let mut mib = widest();
        let mut reading = MemoryReading::sample();
        for slice in &mut reading.slices {
            slice.bytes = 10_239 * (1 << 20) / 10;
        }
        mib.apply(
            &Ok(reading),
            &MotionClock::new(std::time::Instant::now(), true),
        );
        for (body, size) in [widest(), mib]
            .iter()
            .flat_map(|body| [MIN_SIZE, DEFAULT_SIZE].map(|size| (body, size)))
        {
            let (grid, entries) = parts(body, size);
            assert!(grid >= GRID_FLOOR, "grid {grid} at {size:?}");
            assert_eq!(entries.len(), 7);
            for entry in entries {
                assert!(entry.height <= ONE_LINE, "{entry:?} wraps at {size:?}");
                assert!(entry.width > 100.0, "{entry:?}");
                assert!(
                    entry.x + entry.width <= size.width - CHROME_WIDTH
                        && entry.y + entry.height <= size.height - CHROME_HEIGHT,
                    "{entry:?} is cut off at {size:?}"
                );
            }
        }
    }

    #[test]
    fn settings_parse_leniently() {
        let both = MemorySettings::default();
        for settings in [
            Value::Null,
            json!({}),
            json!([1]),
            json!({ "showPercent": "no", "showValue": 0 }),
        ] {
            assert_eq!(MemorySettings::parse(&settings), both, "{settings}");
        }
        let parsed = MemorySettings::parse(&json!({ "showPercent": false, "other": 1 }));
        assert!(!parsed.show_percent && parsed.show_value);
        assert_eq!(
            MemorySettings::parse(&parsed.to_value()),
            parsed,
            "round trip"
        );
    }

    #[test]
    fn switching_one_key_keeps_the_others() {
        let stored = json!({ "showPercent": false, "later": [1] });
        assert_eq!(
            MemorySettings::switched(&stored, SHOW_VALUE, false),
            json!({ "showPercent": false, "showValue": false, "later": [1] })
        );
        assert_eq!(
            MemorySettings::switched(&Value::Null, SHOW_PERCENT, true),
            json!({ "showPercent": true })
        );
    }

    #[test]
    fn a_failure_is_reported_and_the_last_grid_stays() {
        let clock = MotionClock::new(std::time::Instant::now(), true);
        let mut body = MemoryGridBody::new(&Value::Null);
        body.apply(&Err("denied".into()), &clock);
        assert!(!body.loaded());
        assert_eq!(body.problem(), Some("denied"));
        body.apply(&Ok(MemoryReading::sample()), &clock);
        assert!(body.loaded() && body.problem().is_none());
        body.apply(&Err("lost".into()), &clock);
        assert!(body.loaded());
        assert_eq!(body.problem(), Some("lost"));
    }
}
