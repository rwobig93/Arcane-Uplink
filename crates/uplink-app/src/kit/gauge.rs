//! Ring gauge for a 0-100 reading with an eased sweep and status colour.

use std::f32::consts::{FRAC_PI_2, TAU};
use std::time::Instant;

use iced::alignment::Vertical;
use iced::mouse::Cursor;
use iced::widget::canvas::{
    self, path::Arc, Action, Event, Frame, Geometry, LineCap, Path, Stroke, Text,
};
use iced::widget::text::Alignment as TextAlign;
use iced::widget::Canvas;
use iced::{Color, Element, Point, Radians, Rectangle, Renderer, Theme};

use crate::kit::chart::{is_moving, AnimatedTone, ChartColors, KeyedCache, Tone};
use crate::motion::{
    Animate, Animated, Easing, FramePace, MotionClock, MotionDuration, PacedFrame,
};
use crate::theme::color::with_alpha;
use crate::theme::Palette;

const EASING: Easing = Easing::EaseOutCubic;

#[derive(Debug, Clone, PartialEq)]
struct GaugeKey {
    moving: Option<Instant>,
    value: f32,
    color: Color,
    track: Color,
    text: Color,
    muted: Color,
    label: Option<String>,
    loading: bool,
    thickness: f32,
}

/// Owned gauge state: the eased reading and its tone.
#[derive(Debug)]
pub struct GaugeState {
    value: Animated,
    tone: AnimatedTone,
    cache: KeyedCache<GaugeKey>,
}

impl GaugeState {
    pub fn new(value: f32, tone: Tone) -> Self {
        let duration = MotionDuration::Gauge;
        Self {
            value: Animated::new(value.clamp(0.0, 100.0), duration, EASING),
            tone: AnimatedTone::new(tone, duration, EASING),
            cache: KeyedCache::default(),
        }
    }

    /// Eases to `value` (clamped to 0-100) and `tone` over 500 ms; reduced motion snaps.
    pub fn set(&mut self, value: f32, tone: Tone, clock: &MotionClock) {
        let value = if value.is_finite() {
            value.clamp(0.0, 100.0)
        } else {
            0.0
        };
        self.value.set(value, clock);
        self.tone.set(tone, clock);
    }

    pub fn target(&self) -> f32 {
        self.value.target()
    }

    pub fn value(&self, clock: &MotionClock) -> f32 {
        self.value.value(clock)
    }

    pub fn view(&self, clock: &MotionClock, palette: &Palette) -> Gauge<'_> {
        Gauge {
            state: self,
            clock: *clock,
            palette: *palette,
            size: 120.0,
            thickness: 10.0,
            label: None,
            loading: false,
            pace: None,
        }
    }
}

impl Animate for GaugeState {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        is_moving(&self.value, clock) || self.tone.is_animating(clock)
    }
}

/// Canvas view of a [`GaugeState`].
pub struct Gauge<'a> {
    state: &'a GaugeState,
    clock: MotionClock,
    palette: Palette,
    size: f32,
    thickness: f32,
    label: Option<String>,
    loading: bool,
    pace: Option<FramePace>,
}

impl Gauge<'_> {
    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    pub fn thickness(mut self, thickness: f32) -> Self {
        self.thickness = thickness;
        self
    }

    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Shows the track, a dash and the label while no reading is available.
    pub fn loading(mut self, loading: bool) -> Self {
        self.loading = loading;
        self
    }

    /// Eases by redrawing its own window at `pace` instead of waiting for app frames.
    pub fn paced(mut self, pace: Option<FramePace>) -> Self {
        self.pace = pace;
        self
    }

    fn key(&self, clock: &MotionClock) -> GaugeKey {
        let colors = ChartColors::from_palette(&self.palette);
        GaugeKey {
            moving: self.state.is_animating(clock).then(|| clock.now()),
            value: self.state.value(clock),
            color: self.state.tone.color(&self.palette, clock),
            track: colors.track,
            text: self.palette.text,
            muted: self.palette.text_secondary,
            label: self.label.clone(),
            loading: self.loading,
            thickness: self.thickness,
        }
    }

    fn paint(frame: &mut Frame, key: &GaugeKey) {
        let size = frame.size();
        let center = frame.center();
        let radius = ((size.width.min(size.height) - key.thickness) / 2.0).max(1.0);
        let track = Path::circle(center, radius);
        frame.stroke(
            &track,
            Stroke::default()
                .with_color(key.track)
                .with_width(key.thickness),
        );
        let fraction = if key.loading { 0.0 } else { key.value / 100.0 };
        if fraction > 0.0005 {
            let start = -FRAC_PI_2;
            let arc = Path::new(|b| {
                b.arc(Arc {
                    center,
                    radius,
                    start_angle: Radians(start),
                    end_angle: Radians(start + TAU * fraction.min(1.0)),
                });
            });
            frame.stroke(
                &arc,
                Stroke::default()
                    .with_color(with_alpha(key.color, key.color.a * 0.25))
                    .with_width(key.thickness + 6.0)
                    .with_line_cap(LineCap::Round),
            );
            frame.stroke(
                &arc,
                Stroke::default()
                    .with_color(key.color)
                    .with_width(key.thickness)
                    .with_line_cap(LineCap::Round),
            );
        }
        let value_size = (size.height * 0.24).max(10.0);
        let value_y = if key.label.is_some() {
            center.y - value_size * 0.3
        } else {
            center.y
        };
        frame.fill_text(Text {
            content: if key.loading {
                "-".to_owned()
            } else {
                format!("{}", key.value.round() as i32)
            },
            position: Point::new(center.x, value_y),
            color: key.text,
            size: value_size.into(),
            align_x: TextAlign::Center,
            align_y: Vertical::Center,
            ..Text::default()
        });
        if let Some(label) = &key.label {
            frame.fill_text(Text {
                content: label.clone(),
                position: Point::new(center.x, value_y + value_size * 0.75),
                color: key.muted,
                size: (value_size * 0.45).max(9.0).into(),
                align_x: TextAlign::Center,
                align_y: Vertical::Center,
                ..Text::default()
            });
        }
    }
}

impl<M> canvas::Program<M> for Gauge<'_> {
    type State = PacedFrame;

    fn update(
        &self,
        state: &mut PacedFrame,
        event: &Event,
        _bounds: Rectangle,
        _cursor: Cursor,
    ) -> Option<Action<M>> {
        state.on_event(self.pace, event, &self.clock, |clock| {
            self.state.is_animating(clock)
        })
    }

    fn draw(
        &self,
        state: &PacedFrame,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<Geometry> {
        let key = self.key(&state.clock(&self.clock));
        let paint_key = key.clone();
        vec![self
            .state
            .cache
            .draw(renderer, bounds.size(), key, |f| Self::paint(f, &paint_key))]
    }
}

impl<'a, M: 'a> From<Gauge<'a>> for Element<'a, M> {
    fn from(gauge: Gauge<'a>) -> Self {
        let size = gauge.size;
        Canvas::new(gauge).width(size).height(size).into()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn gauge_eases_over_500ms_and_snaps_when_reduced() {
        let t0 = Instant::now();
        let mut g = GaugeState::new(0.0, Tone::Success);
        g.set(80.0, Tone::Danger, &MotionClock::new(t0, false));
        let mid = MotionClock::new(t0 + Duration::from_millis(250), false);
        assert!(g.value(&mid) > 0.0 && g.value(&mid) < 80.0);
        assert!(g.is_animating(&mid));
        let end = MotionClock::new(t0 + Duration::from_millis(500), false);
        assert_eq!(g.value(&end), 80.0);
        assert!(!g.is_animating(&end));

        let reduced = MotionClock::new(t0, true);
        g.set(12.0, Tone::Success, &reduced);
        assert_eq!(g.value(&reduced), 12.0);
    }

    #[test]
    fn gauge_clamps_and_rejects_non_finite() {
        let clock = MotionClock::new(Instant::now(), true);
        let mut g = GaugeState::new(0.0, Tone::Info);
        g.set(140.0, Tone::Info, &clock);
        assert_eq!(g.target(), 100.0);
        g.set(f32::NAN, Tone::Info, &clock);
        assert_eq!(g.target(), 0.0);
    }
}
