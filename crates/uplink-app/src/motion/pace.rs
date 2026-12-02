//! Self-paced redraws for canvases that ease inside their own window.
//!
//! An app-level frame subscription turns every animation tick into an update, and iced
//! rebuilds and redraws every open window after any update. A paced canvas instead asks its
//! own window for the next redraw while its values move, and draws them at the redraw's time,
//! so an easing widget costs one window's redraw per frame and nothing once it settles.

use std::time::{Duration, Instant};

use iced::widget::canvas::{Action, Event};
use iced::window;

use super::clock::MotionClock;
use crate::platform::renderer::{Backend, RendererInfo};

/// Widget easing on the software renderer, about 15 fps; every frame is a CPU raster.
const SOFTWARE_INTERVAL: Duration = Duration::from_millis(66);
/// Widget easing on wgpu, about 30 fps; the eased motion is a short slide or ring sweep.
const GPU_INTERVAL: Duration = Duration::from_millis(33);

/// How often a paced canvas redraws its window while it moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FramePace {
    interval: Duration,
}

impl FramePace {
    pub fn new(interval: Duration) -> Self {
        Self { interval }
    }

    /// The pace for desktop widget windows on the renderer this process runs.
    pub fn for_widgets() -> Self {
        Self::for_backend(RendererInfo::current().backend)
    }

    pub fn for_backend(backend: Backend) -> Self {
        Self::new(match backend {
            Backend::TinySkia => SOFTWARE_INTERVAL,
            Backend::Wgpu { .. } => GPU_INTERVAL,
        })
    }

    pub fn interval(self) -> Duration {
        self.interval
    }
}

/// Canvas state of a paced program: the time of the redraw it is drawing.
#[derive(Debug, Default, Clone, Copy)]
pub struct PacedFrame {
    at: Option<Instant>,
}

impl PacedFrame {
    /// Records a redraw of the canvas's window and, while `animating` holds at that time,
    /// asks the same window for the next one. Unpaced canvases and other events get nothing,
    /// so they keep following the app's own frames.
    pub fn on_event<M>(
        &mut self,
        pace: Option<FramePace>,
        event: &Event,
        base: &MotionClock,
        animating: impl FnOnce(&MotionClock) -> bool,
    ) -> Option<Action<M>> {
        let pace = pace?;
        let Event::Window(window::Event::RedrawRequested(now)) = event else {
            return None;
        };
        self.at = Some(*now);
        animating(&self.clock(base)).then(|| Action::request_redraw_at(*now + pace.interval))
    }

    /// The clock to draw with: the latest of the view's clock and the redraw being drawn.
    pub fn clock(&self, base: &MotionClock) -> MotionClock {
        match self.at {
            Some(at) if at > base.now() => MotionClock::new(at, base.reduced()),
            _ => *base,
        }
    }
}

#[cfg(test)]
mod tests {
    use iced::mouse;

    use super::*;

    fn redraw(at: Instant) -> Event {
        Event::Window(window::Event::RedrawRequested(at))
    }

    fn requested_at(action: Option<Action<()>>) -> Option<window::RedrawRequest> {
        action.map(|action| action.into_inner().1)
    }

    #[test]
    fn software_widgets_ease_at_half_the_gpu_rate() {
        let software = FramePace::for_backend(Backend::TinySkia).interval();
        let gpu = FramePace::for_backend(Backend::Wgpu { low_power: false }).interval();
        assert!(software >= Duration::from_millis(66), "at most 15 fps");
        assert!(gpu < software);
    }

    #[test]
    fn a_moving_canvas_schedules_its_own_next_redraw() {
        let t0 = Instant::now();
        let base = MotionClock::new(t0, false);
        let pace = FramePace::new(Duration::from_millis(66));
        let mut frame = PacedFrame::default();
        let at = t0 + Duration::from_millis(10);
        let action = frame.on_event::<()>(Some(pace), &redraw(at), &base, |_| true);
        assert_eq!(
            requested_at(action),
            Some(window::RedrawRequest::At(at + pace.interval()))
        );
        assert_eq!(frame.clock(&base).now(), at, "draws at the redraw's time");
    }

    #[test]
    fn a_settled_canvas_asks_for_nothing() {
        let base = MotionClock::new(Instant::now(), false);
        let pace = FramePace::new(Duration::from_millis(66));
        let mut frame = PacedFrame::default();
        let action = frame.on_event::<()>(Some(pace), &redraw(base.now()), &base, |_| false);
        assert!(action.is_none());
    }

    #[test]
    fn unpaced_canvases_and_other_events_follow_the_view_clock() {
        let t0 = Instant::now();
        let base = MotionClock::new(t0, false);
        let mut frame = PacedFrame::default();
        let later = redraw(t0 + Duration::from_secs(1));
        assert!(frame
            .on_event::<()>(None, &later, &base, |_| true)
            .is_none());
        assert_eq!(frame.clock(&base).now(), t0);

        let pace = Some(FramePace::new(Duration::from_millis(66)));
        let moved = Event::Mouse(mouse::Event::CursorLeft);
        assert!(frame
            .on_event::<()>(pace, &moved, &base, |_| true)
            .is_none());
        assert_eq!(frame.clock(&base).now(), t0);
    }

    #[test]
    fn a_newer_view_clock_wins_and_reduced_motion_carries_over() {
        let t0 = Instant::now();
        let mut frame = PacedFrame::default();
        let pace = Some(FramePace::new(Duration::from_millis(66)));
        let old = MotionClock::new(t0, true);
        let _ = frame.on_event::<()>(pace, &redraw(t0), &old, |_| false);
        let newer = MotionClock::new(t0 + Duration::from_secs(1), true);
        let clock = frame.clock(&newer);
        assert_eq!(clock.now(), newer.now());
        assert!(clock.reduced());
    }
}
