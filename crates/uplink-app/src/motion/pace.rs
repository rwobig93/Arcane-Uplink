//! Self-paced redraws for canvases that ease inside their own window.
//!
//! An app-level frame subscription turns every animation tick into an update, and iced
//! rebuilds and redraws every open window after any update. A paced canvas instead asks its
//! own window for the next redraw while its values move, and draws them at the redraw's time,
//! so an easing widget costs one window's redraw per frame and nothing once it settles.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use iced::widget::canvas::{Action, Event};
use iced::window;

use super::clock::{main_shown, MotionClock};
use crate::platform::renderer::{Backend, RendererInfo};

/// Widget easing on the software renderer, about 15 fps; every frame is a CPU raster.
const SOFTWARE_INTERVAL: Duration = Duration::from_millis(66);
/// Widget easing on wgpu, about 30 fps; the eased motion is a short slide or ring sweep.
const GPU_INTERVAL: Duration = Duration::from_millis(33);

/// How often a paced canvas redraws its window while it moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FramePace {
    interval: Duration,
    follows_main: bool,
}

/// Whether any window of the application has focus; unfocused charts stop scrolling.
static APP_FOCUSED: AtomicBool = AtomicBool::new(true);
/// Whether the effects tier is Off, which asks for a still interface.
static EFFECTS_OFF: AtomicBool = AtomicBool::new(false);
/// The Appearance setting for smooth chart scrolling.
static SMOOTH_CHART_SCROLL: AtomicBool = AtomicBool::new(true);

/// Records whether any window of the application has focus.
pub fn set_app_focused(focused: bool) {
    APP_FOCUSED.store(focused, Ordering::Relaxed);
}

/// Records whether the effects tier is Off.
pub fn set_effects_off(off: bool) {
    EFFECTS_OFF.store(off, Ordering::Relaxed);
}

/// Records the smooth chart scrolling setting.
pub fn set_smooth_chart_scroll(on: bool) {
    SMOOTH_CHART_SCROLL.store(on, Ordering::Relaxed);
}

/// The conditions under which continuous motion that no data change drives may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollGate {
    pub main_shown: bool,
    pub focused: bool,
    pub effects_off: bool,
    pub smooth_scroll: bool,
}

impl ScrollGate {
    pub fn current() -> Self {
        Self {
            main_shown: main_shown(),
            focused: APP_FOCUSED.load(Ordering::Relaxed),
            effects_off: EFFECTS_OFF.load(Ordering::Relaxed),
            smooth_scroll: SMOOTH_CHART_SCROLL.load(Ordering::Relaxed),
        }
    }

    /// Windows that follow the main window also need it shown and the app focused, and obey
    /// the Appearance setting; widget windows are gated by their own clock's `reduced`.
    pub fn allows(self, reduced: bool, follows_main: bool) -> bool {
        (self.smooth_scroll || !follows_main)
            && !reduced
            && !self.effects_off
            && (!follows_main || (self.main_shown && self.focused))
    }
}

impl FramePace {
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            follows_main: false,
        }
    }

    /// The pace for continuous scrolling in main-window charts: 30 fps on wgpu, 15 fps on
    /// tiny-skia. It pauses while the main window is hidden or the app is unfocused.
    pub fn for_chart() -> Self {
        Self {
            follows_main: true,
            ..Self::for_widgets()
        }
    }

    /// Whether continuous motion may run under `gate`.
    pub fn scroll_allowed(self, gate: ScrollGate, reduced: bool) -> bool {
        gate.allows(reduced, self.follows_main)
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
    fn continuous_motion_stops_behind_every_gate() {
        let open = ScrollGate {
            main_shown: true,
            focused: true,
            effects_off: false,
            smooth_scroll: true,
        };
        assert!(open.allows(false, true));
        let setting_off = ScrollGate {
            smooth_scroll: false,
            ..open
        };
        assert!(!setting_off.allows(false, true), "setting off");
        assert!(
            setting_off.allows(false, false),
            "the setting is for the main window only"
        );
        assert!(!open.allows(true, true), "reduced motion");
        assert!(!ScrollGate {
            main_shown: false,
            ..open
        }
        .allows(false, true));
        assert!(!ScrollGate {
            focused: false,
            ..open
        }
        .allows(false, true));
        assert!(!ScrollGate {
            effects_off: true,
            ..open
        }
        .allows(false, false));
        let away = ScrollGate {
            main_shown: false,
            focused: false,
            ..open
        };
        assert!(
            away.allows(false, false),
            "widget windows ignore the main window"
        );
    }

    #[test]
    fn only_chart_pace_follows_the_main_window() {
        assert!(FramePace::for_chart().follows_main);
        assert!(!FramePace::for_widgets().follows_main);
        assert_eq!(
            FramePace::for_chart().interval(),
            FramePace::for_widgets().interval()
        );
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
