//! Indeterminate rotating ring, plus the looping phase helper shared by pulsing components.

use std::f32::consts::TAU;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use iced::mouse;
use iced::widget::canvas::{self, Canvas, Frame, Geometry, LineCap, Path, Stroke};
use iced::{Element, Point, Radians, Rectangle, Renderer, Theme};

use crate::motion::MotionClock;
use crate::theme::color::with_alpha;
use crate::theme::Palette;

/// Position within a repeating cycle of `period`, in 0..1; frozen at 0 under reduced motion.
pub fn loop_phase(clock: &MotionClock, period: Duration) -> f32 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    if clock.reduced() || period.is_zero() {
        return 0.0;
    }
    let origin = *ORIGIN.get_or_init(Instant::now);
    let elapsed = clock.now().saturating_duration_since(origin).as_secs_f32();
    (elapsed / period.as_secs_f32()).fract()
}

/// Smooth 0..1 pulse over a cycle phase.
pub fn pulse_level(phase: f32) -> f32 {
    0.5 + 0.5 * (phase * TAU).sin()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpinnerSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl SpinnerSize {
    pub fn diameter(self) -> f32 {
        match self {
            Self::Small => 14.0,
            Self::Medium => 20.0,
            Self::Large => 32.0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Spinner {
    size: SpinnerSize,
}

impl Default for Spinner {
    fn default() -> Self {
        Self::new()
    }
}

impl Spinner {
    const PERIOD: Duration = Duration::from_millis(900);

    pub fn new() -> Self {
        Self {
            size: SpinnerSize::Medium,
        }
    }

    pub fn size(mut self, size: SpinnerSize) -> Self {
        self.size = size;
        self
    }

    /// True while the ring turns, so the owner keeps frames subscribed.
    pub fn is_animating(clock: &MotionClock) -> bool {
        !clock.reduced()
    }

    pub fn view<'a, M: 'a>(self, p: Palette, clock: &MotionClock) -> Element<'a, M> {
        let d = self.size.diameter();
        Canvas::new(Ring {
            palette: p,
            angle: loop_phase(clock, Self::PERIOD) * TAU,
            width: (d / 7.0).max(2.0),
        })
        .width(d)
        .height(d)
        .into()
    }
}

struct Ring {
    palette: Palette,
    angle: f32,
    width: f32,
}

impl<M> canvas::Program<M> for Ring {
    type State = ();

    fn draw(
        &self,
        _state: &(),
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let center = Point::new(bounds.width / 2.0, bounds.height / 2.0);
        let radius = (bounds.width.min(bounds.height) - self.width) / 2.0;
        frame.stroke(
            &Path::circle(center, radius),
            Stroke::default()
                .with_color(with_alpha(self.palette.text_secondary, 0.25))
                .with_width(self.width),
        );
        let arc = Path::new(|b| {
            b.arc(canvas::path::Arc {
                center,
                radius,
                start_angle: Radians(self.angle),
                end_angle: Radians(self.angle + TAU * 0.28),
            });
        });
        frame.stroke(
            &arc,
            Stroke::default()
                .with_color(self.palette.accent)
                .with_width(self.width)
                .with_line_cap(LineCap::Round),
        );
        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduced_motion_freezes_the_phase() {
        let clock = MotionClock::new(Instant::now() + Duration::from_secs(5), true);
        assert_eq!(loop_phase(&clock, Duration::from_secs(1)), 0.0);
        assert!(!Spinner::is_animating(&clock));
    }

    #[test]
    fn phase_stays_within_a_cycle() {
        let clock = MotionClock::new(Instant::now() + Duration::from_millis(2500), false);
        let phase = loop_phase(&clock, Duration::from_secs(1));
        assert!((0.0..1.0).contains(&phase));
        assert!((0.0..=1.0).contains(&pulse_level(phase)));
    }
}
