//! Meter bar with eased length and colour, horizontal or vertical.

use std::time::{Duration, Instant};

use iced::mouse::Cursor;
use iced::widget::canvas::{self, Frame, Geometry, Path};
use iced::widget::Canvas;
use iced::{Color, Element, Length, Point, Rectangle, Renderer, Size, Theme};

use crate::kit::chart::{
    is_moving, AnimatedTone, ChartColors, KeyedCache, Tone, CHART_DURATION, CHART_EASING,
};
use crate::motion::{Animate, Animated, Easing, MotionClock};
use crate::theme::Palette;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Orientation {
    #[default]
    Horizontal,
    /// Fills upwards from the bottom.
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct BarKey {
    moving: Option<Instant>,
    fraction: f32,
    color: Color,
    track: Color,
    orientation: Orientation,
}

/// Owned bar state: eased fill fraction (0-1) and tone.
#[derive(Debug)]
pub struct BarState {
    fraction: Animated,
    tone: AnimatedTone,
    cache: KeyedCache<BarKey>,
}

impl BarState {
    pub fn new(fraction: f32, tone: Tone) -> Self {
        Self::with_motion(fraction, tone, CHART_DURATION, CHART_EASING)
    }

    pub fn with_motion(
        fraction: f32,
        tone: Tone,
        duration: impl Into<Duration>,
        easing: Easing,
    ) -> Self {
        let duration = duration.into();
        Self {
            fraction: Animated::new(clamp_fraction(fraction), duration, easing),
            tone: AnimatedTone::new(tone, duration, easing),
            cache: KeyedCache::default(),
        }
    }

    /// Eases to `fraction` (clamped to 0-1; non-finite reads as empty) and `tone`.
    pub fn set(&mut self, fraction: f32, tone: Tone, clock: &MotionClock) {
        self.fraction.set(clamp_fraction(fraction), clock);
        self.tone.set(tone, clock);
    }

    pub fn target(&self) -> f32 {
        self.fraction.target()
    }

    pub fn fraction(&self, clock: &MotionClock) -> f32 {
        self.fraction.value(clock)
    }

    pub fn view(&self, clock: &MotionClock, palette: &Palette) -> Bar<'_> {
        Bar {
            state: self,
            clock: *clock,
            palette: *palette,
            orientation: Orientation::Horizontal,
            thickness: 6.0,
            length: Length::Fill,
        }
    }
}

impl Animate for BarState {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        is_moving(&self.fraction, clock) || self.tone.is_animating(clock)
    }
}

fn clamp_fraction(fraction: f32) -> f32 {
    if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Canvas view of a [`BarState`].
pub struct Bar<'a> {
    state: &'a BarState,
    clock: MotionClock,
    palette: Palette,
    orientation: Orientation,
    thickness: f32,
    length: Length,
}

impl Bar<'_> {
    pub fn orientation(mut self, orientation: Orientation) -> Self {
        self.orientation = orientation;
        self
    }

    pub fn vertical(self) -> Self {
        self.orientation(Orientation::Vertical)
    }

    /// Cross-axis size in pixels.
    pub fn thickness(mut self, thickness: f32) -> Self {
        self.thickness = thickness;
        self
    }

    /// Main-axis size.
    pub fn length(mut self, length: impl Into<Length>) -> Self {
        self.length = length.into();
        self
    }

    fn paint(frame: &mut Frame, key: BarKey) {
        let size = frame.size();
        let radius = match key.orientation {
            Orientation::Horizontal => size.height,
            Orientation::Vertical => size.width,
        } / 2.0;
        frame.fill(
            &Path::rounded_rectangle(Point::ORIGIN, size, radius.into()),
            key.track,
        );
        if key.fraction <= 0.0 {
            return;
        }
        let (origin, fill) = match key.orientation {
            Orientation::Horizontal => {
                let w = (size.width * key.fraction).max(size.height.min(size.width));
                (Point::ORIGIN, Size::new(w, size.height))
            }
            Orientation::Vertical => {
                let h = (size.height * key.fraction).max(size.width.min(size.height));
                (Point::new(0.0, size.height - h), Size::new(size.width, h))
            }
        };
        frame.fill(
            &Path::rounded_rectangle(origin, fill, radius.into()),
            key.color,
        );
    }
}

impl<M> canvas::Program<M> for Bar<'_> {
    type State = ();

    fn draw(
        &self,
        _state: &(),
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<Geometry> {
        let key = BarKey {
            moving: self
                .state
                .is_animating(&self.clock)
                .then(|| self.clock.now()),
            fraction: self.state.fraction(&self.clock),
            color: self.state.tone.color(&self.palette, &self.clock),
            track: ChartColors::from_palette(&self.palette).track,
            orientation: self.orientation,
        };
        vec![self
            .state
            .cache
            .draw(renderer, bounds.size(), key, |f| Self::paint(f, key))]
    }
}

impl<'a, M: 'a> From<Bar<'a>> for Element<'a, M> {
    fn from(bar: Bar<'a>) -> Self {
        let (width, height) = match bar.orientation {
            Orientation::Horizontal => (bar.length, Length::Fixed(bar.thickness)),
            Orientation::Vertical => (Length::Fixed(bar.thickness), bar.length),
        };
        Canvas::new(bar).width(width).height(height).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eased_bar_reaches_target_after_duration() {
        let t0 = Instant::now();
        let mut bar = BarState::new(0.1, Tone::Success);
        bar.set(0.9, Tone::Danger, &MotionClock::new(t0, false));
        let mid = MotionClock::new(t0 + CHART_DURATION.as_duration() / 2, false);
        let shown = bar.fraction(&mid);
        assert!(shown > 0.1 && shown < 0.9);
        assert!(bar.is_animating(&mid));
        let end = MotionClock::new(t0 + CHART_DURATION.as_duration(), false);
        assert!((bar.fraction(&end) - 0.9).abs() < 1e-6);
        assert_eq!(
            bar.tone.color(&Palette::default(), &end),
            Palette::default().danger
        );
        assert!(!bar.is_animating(&end));
    }

    #[test]
    fn bar_snaps_when_reduced() {
        let clock = MotionClock::new(Instant::now(), true);
        let mut bar = BarState::new(0.1, Tone::Success);
        bar.set(0.75, Tone::Warning, &clock);
        assert_eq!(bar.fraction(&clock), 0.75);
        assert_eq!(
            bar.tone.color(&Palette::default(), &clock),
            Palette::default().warning
        );
        assert!(!bar.is_animating(&clock));
    }

    #[test]
    fn bar_clamps_input() {
        let clock = MotionClock::new(Instant::now(), true);
        let mut bar = BarState::new(0.0, Tone::Accent);
        bar.set(3.0, Tone::Accent, &clock);
        assert_eq!(bar.target(), 1.0);
        bar.set(f32::INFINITY, Tone::Accent, &clock);
        assert_eq!(bar.target(), 0.0);
    }
}
