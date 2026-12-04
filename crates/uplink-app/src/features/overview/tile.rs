//! One summary tile: label, value, detail and an eased gauge, bar or sparkline.

use std::time::Duration;

use iced::widget::text::Wrapping;
use iced::widget::{column, container, mouse_area, row, space, text};
use iced::{mouse, Alignment, Element, Length};

use super::tiles::TileView;
use crate::features::Route;
use crate::kit::badge::Tone;
use crate::kit::bar::BarState;
use crate::kit::chart::Tone as ChartTone;
use crate::kit::gauge::GaugeState;
use crate::kit::panel::Panel;
use crate::kit::skeleton::Skeleton;
use crate::kit::sparkline::{SparkRange, SparklineState};
use crate::kit::tooltip::Tooltip;
use crate::motion::{Animate, FramePace, MotionClock};
use crate::theme::Palette;

/// Outer height shared by every stat tile; fits the gauge tiles plus the panel padding.
pub const TILE_HEIGHT: f32 = 108.0;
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

    /// Takes the next reading; the visual eases to it. Unknown readings leave the visual where
    /// it is (a sparkline records a gap) rather than drawing a zero.
    pub fn apply(&mut self, view: TileView, clock: &MotionClock) {
        let tone = chart_tone(view.tone);
        match (&mut self.visual, view.reading) {
            (Visual::Gauge(gauge), Some(reading)) => gauge.set(reading as f32, tone, clock),
            (Visual::Bar(bar), Some(reading)) => bar.set(reading as f32 / 100.0, tone, clock),
            (Visual::Spark(spark), reading) => spark.push(reading.map(|r| r as f32), clock),
            _ => {}
        }
        self.content = view;
    }

    pub fn view<'a>(&'a self, p: Palette, clock: &MotionClock) -> Element<'a, Route> {
        let content = &self.content;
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
                body = body.push(bar.view(clock, &p).thickness(6.0));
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
                    .loading(content.reading.is_none()),
            );
        } else {
            line = line.push(space().width(0));
        }

        let centred = container(line)
            .height(Length::Fill)
            .align_y(Alignment::Center)
            .clip(true);
        let card: Element<'a, Route> = mouse_area(
            Panel::new(centred)
                .height(Length::Fixed(TILE_HEIGHT))
                .view(p),
        )
        .on_press(self.route)
        .interaction(mouse::Interaction::Pointer)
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
}
