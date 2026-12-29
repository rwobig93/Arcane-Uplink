//! One summary tile: label, value, detail and an eased gauge, bar or sparkline.

use std::time::Duration;

use iced::widget::text::Wrapping;
use iced::widget::{button, column, container, row, space, text};
use iced::{Alignment, Element, Length};

use super::tiles::TileView;
use crate::features::Route;
use crate::kit::badge::Tone;
use crate::kit::bar::BarState;
use crate::kit::chart::Tone as ChartTone;
use crate::kit::focus_button::focus_button;
use crate::kit::gauge::GaugeState;
use crate::kit::panel::Panel;
use crate::kit::skeleton::Skeleton;
use crate::kit::sparkline::{SparkRange, SparklineState};
use crate::kit::tooltip::Tooltip;
use crate::motion::{Animate, FramePace, MotionClock};
use crate::theme::Palette;

/// Outer height shared by every stat tile; fits the gauge tiles plus the panel padding.
pub const TILE_HEIGHT: f32 = 108.0;
/// Outer height and padding of a tile in the compact Zen layout.
pub const ZEN_TILE_HEIGHT: f32 = 40.0;
const ZEN_PADDING: f32 = 6.0;
const GAUGE_SIZE: f32 = 68.0;
const GAUGE_THICKNESS: f32 = 7.0;
const SPARK_SAMPLES: usize = 60;

/// How a tile draws its reading.
#[derive(Debug)]
pub enum Visual {
    /// Ring for a 0-100 reading.
    Gauge(GaugeState),
    /// Horizontal fill for a 0-100 reading.
    Bar(BarState),
    /// Sliding history of an unbounded reading.
    Spark(SparklineState),
}

impl Visual {
    pub fn gauge() -> Self {
        Self::Gauge(GaugeState::new(0.0, ChartTone::Muted))
    }

    pub fn bar() -> Self {
        Self::Bar(BarState::new(0.0, ChartTone::Muted))
    }

    pub fn spark() -> Self {
        Self::Spark(
            SparklineState::new(SPARK_SAMPLES, SparkRange::AutoFromZero)
                .scrolling(Duration::from_millis(1000)),
        )
    }
}

fn chart_tone(tone: Tone) -> ChartTone {
    match tone {
        Tone::Neutral => ChartTone::Muted,
        Tone::Success => ChartTone::Success,
        Tone::Warning => ChartTone::Warning,
        Tone::Danger => ChartTone::Danger,
        Tone::Info => ChartTone::Info,
    }
}

#[derive(Debug)]
pub struct Tile {
    label: &'static str,
    route: Route,
    content: TileView,
    visual: Visual,
}

impl Tile {
    pub fn new(label: &'static str, route: Route, visual: Visual) -> Self {
        Self {
            label,
            route,
            content: TileView {
                value: None,
                detail: None,
                tone: Tone::Neutral,
                reason: Some("Loading...".into()),
                loading: true,
                reading: None,
            },
            visual,
        }
    }

    pub fn is_loading(&self) -> bool {
        self.content.loading
    }

    /// Takes the next reading; the visual eases to it. An unknown reading empties a bar and
    /// records a gap in a sparkline.
    pub fn apply(&mut self, view: TileView, clock: &MotionClock) {
        let tone = chart_tone(view.tone);
        match (&mut self.visual, view.reading) {
            (Visual::Gauge(gauge), Some(reading)) => gauge.set(reading as f32, tone, clock),
            (Visual::Bar(bar), reading) => {
                bar.set(reading.unwrap_or(0.0) as f32 / 100.0, tone, clock);
            }
            (Visual::Spark(spark), reading) => spark.push(reading.map(|r| r as f32), clock),
            _ => {}
        }
        self.content = view;
    }

    pub fn view<'a>(&'a self, p: Palette, clock: &MotionClock, zen: bool) -> Element<'a, Route> {
        let content = &self.content;
        if zen {
            return self.wrap(self.compact_line(p, clock), p, ZEN_TILE_HEIGHT, ZEN_PADDING);
        }
        let mut body = column![text(self.label)
            .size(12)
            .wrapping(Wrapping::None)
            .color(p.text_secondary)]
        .spacing(4);
        if content.loading {
            body = body.push(Skeleton::block(Length::Fill, 28.0).view(p, clock));
        } else {
            let value = content.value.as_deref().unwrap_or("-");
            body = body.push(
                text(value.to_owned())
                    .size(26)
                    .color(content.tone.value_color(&p)),
            );
            if let Some(detail) = &content.detail {
                body = body.push(
                    text(detail.clone())
                        .size(12)
                        .wrapping(Wrapping::None)
                        .color(p.text_muted),
                );
            }
        }
        match &self.visual {
            Visual::Bar(bar) => {
                body = body.push(
                    bar.view(clock, &p)
                        .thickness(6.0)
                        .paced(Some(FramePace::for_chart())),
                );
            }
            Visual::Spark(spark) => {
                body = body.push(
                    spark
                        .view(clock, content.tone.color(&p))
                        .paced(Some(FramePace::for_chart())),
                );
            }
            Visual::Gauge(_) => {}
        }

        let mut line = row![body.width(Length::Fill)]
            .spacing(12)
            .align_y(Alignment::Center);
        if let Visual::Gauge(gauge) = &self.visual {
            line = line.push(
                gauge
                    .view(clock, &p)
                    .size(GAUGE_SIZE)
                    .thickness(GAUGE_THICKNESS)
                    .loading(content.reading.is_none())
                    .paced(Some(FramePace::for_chart())),
            );
        } else {
            line = line.push(space().width(0));
        }

        self.wrap(line.into(), p, TILE_HEIGHT, 14.0)
    }

    /// Label, value and detail on one line, with no gauge, bar or sparkline.
    fn compact_line<'a>(&'a self, p: Palette, clock: &MotionClock) -> Element<'a, Route> {
        let content = &self.content;
        let mut line = row![text(self.label)
            .size(12)
            .wrapping(Wrapping::None)
            .color(p.text_secondary)]
        .spacing(8)
        .align_y(Alignment::Center);
        if content.loading {
            return line
                .push(Skeleton::block(Length::Fixed(48.0), 12.0).view(p, clock))
                .into();
        }
        line = line.push(
            text(content.value.as_deref().unwrap_or("-").to_owned())
                .size(15)
                .wrapping(Wrapping::None)
                .color(content.tone.value_color(&p)),
        );
        if let Some(detail) = &content.detail {
            line = line.push(
                text(detail.clone())
                    .size(12)
                    .wrapping(Wrapping::None)
                    .color(p.text_muted),
            );
        }
        line.into()
    }

    /// Clickable card of a fixed height around `line`, with the unavailable reason as tooltip.
    fn wrap<'a>(
        &'a self,
        line: Element<'a, Route>,
        p: Palette,
        height: f32,
        padding: f32,
    ) -> Element<'a, Route> {
        let content = &self.content;
        let centred = container(line)
            .height(Length::Fill)
            .align_y(Alignment::Center)
            .clip(true);
        // The panel draws the card, so the button adds only the press and the focus ring.
        let card: Element<'a, Route> = focus_button(
            p,
            Panel::new(centred)
                .padding(padding)
                .height(Length::Fixed(height))
                .view(p),
        )
        .padding(0)
        .on_press(self.route)
        .style(move |_, _| button::Style {
            text_color: p.text,
            ..button::Style::default()
        })
        .into();
        match (&content.value, &content.reason) {
            (None, Some(reason)) if !content.loading => Tooltip::new(card, reason.clone()).view(p),
            _ => card,
        }
    }
}

impl Animate for Tile {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        match &self.visual {
            Visual::Gauge(gauge) => gauge.is_animating(clock),
            Visual::Bar(bar) => bar.is_animating(clock),
            Visual::Spark(spark) => spark.is_animating(clock),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const _: () = assert!(TILE_HEIGHT >= GAUGE_SIZE + 2.0 * 14.0);

    #[test]
    fn every_visual_builds_in_both_layouts() {
        let p = Palette::default();
        let clock = MotionClock::new(std::time::Instant::now(), false);
        for visual in [Visual::gauge(), Visual::bar(), Visual::spark()] {
            let tile = Tile::new("CPU", Route::Resources, visual);
            for zen in [false, true] {
                let _: Element<'_, Route> = tile.view(p, &clock, zen);
            }
        }
    }

    #[test]
    fn a_bar_is_empty_once_its_reading_is_unknown() {
        let clock = MotionClock::new(std::time::Instant::now(), true);
        let mut tile = Tile::new("Disk space", Route::Resources, Visual::bar());
        let mut view = tile.content.clone();
        view.reading = Some(40.0);
        tile.apply(view.clone(), &clock);
        view.reading = None;
        tile.apply(view, &clock);
        assert!(matches!(&tile.visual, Visual::Bar(bar) if bar.target() == 0.0));
    }
}
