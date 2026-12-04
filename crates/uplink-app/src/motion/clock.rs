use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use iced::{window, Subscription};

use crate::platform::renderer::{Backend, RendererInfo};

/// User-facing reduced-motion setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MotionPreference {
    #[default]
    Auto,
    Reduce,
    Full,
}

impl MotionPreference {
    /// Resolves the setting; `Auto` with an unknown OS value means full motion.
    pub fn resolve(self, system_reduced: Option<bool>) -> bool {
        match self {
            Self::Reduce => true,
            Self::Full => false,
            Self::Auto => system_reduced.unwrap_or(false),
        }
    }
}

/// Anything that can report whether it is still moving.
pub trait Animate {
    fn is_animating(&self, clock: &MotionClock) -> bool;
}

/// Frame time plus the resolved reduced-motion flag, shared by all animated values.
#[derive(Debug, Clone, Copy)]
pub struct MotionClock {
    now: Instant,
    reduced: bool,
}

impl MotionClock {
    pub fn new(now: Instant, reduced: bool) -> Self {
        Self { now, reduced }
    }

    pub fn now(&self) -> Instant {
        self.now
    }

    pub fn reduced(&self) -> bool {
        self.reduced
    }

    pub fn tick(&mut self, now: Instant) {
        self.now = now;
    }

    pub fn set_reduced(&mut self, reduced: bool) {
        self.reduced = reduced;
    }

    /// True while any of the given animations still moves; always false when reduced.
    pub fn any_active<'a>(&self, items: impl IntoIterator<Item = &'a dyn Animate>) -> bool {
        !self.reduced && items.into_iter().any(|item| item.is_animating(self))
    }
}

/// Delivery interval for animation frames on the software renderer, about 30 fps. Every frame
/// rebuilds and redraws all windows on the CPU, so a higher rate only burns cores.
const SOFTWARE_FRAME_INTERVAL: Duration = Duration::from_millis(33);

/// How often frames are delivered on `backend`: `None` follows the display's vsync (wgpu);
/// tiny-skia is not vsync-limited and would redraw as fast as the CPU allows.
pub fn frame_interval(backend: Backend) -> Option<Duration> {
    match backend {
        Backend::Wgpu { .. } => None,
        Backend::TinySkia => Some(SOFTWARE_FRAME_INTERVAL),
    }
}

/// Whether the main window shows. Every frame message rebuilds and redraws every open window,
/// widget windows included, so main-window motion nobody can see must not produce frames.
static MAIN_SHOWN: AtomicBool = AtomicBool::new(true);

/// Records whether the main window shows; [`frames`] stays off while it is hidden.
pub fn set_main_shown(shown: bool) {
    MAIN_SHOWN.store(shown, Ordering::Relaxed);
}

/// Whether the main window shows.
pub fn main_shown() -> bool {
    MAIN_SHOWN.load(Ordering::Relaxed)
}

fn frames_wanted(active: bool, main_shown: bool) -> bool {
    active && main_shown
}

/// Frame subscription for main-window motion that exists only while `active` and the main
/// window shows, so an idle or hidden app draws nothing.
pub fn frames(active: bool) -> Subscription<Instant> {
    frames_for(
        frames_wanted(active, MAIN_SHOWN.load(Ordering::Relaxed)),
        RendererInfo::current().backend,
    )
}

fn frames_for(active: bool, backend: Backend) -> Subscription<Instant> {
    if !active {
        return Subscription::none();
    }
    match frame_interval(backend) {
        None => window::frames(),
        Some(interval) => iced::time::every(interval),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preference_resolution() {
        assert!(MotionPreference::Reduce.resolve(Some(false)));
        assert!(!MotionPreference::Full.resolve(Some(true)));
        assert!(MotionPreference::Auto.resolve(Some(true)));
        assert!(!MotionPreference::Auto.resolve(None));
    }

    #[test]
    fn a_hidden_main_window_gets_no_frames() {
        assert!(frames_wanted(true, true));
        assert!(!frames_wanted(true, false));
        assert!(!frames_wanted(false, true));
    }

    #[test]
    fn only_the_software_renderer_is_capped() {
        assert_eq!(frame_interval(Backend::Wgpu { low_power: true }), None);
        assert_eq!(frame_interval(Backend::Wgpu { low_power: false }), None);
        let capped = frame_interval(Backend::TinySkia).expect("capped");
        assert_eq!(capped, Duration::from_millis(33));
    }

    fn recipe_id(subscription: Subscription<Instant>) -> Vec<u64> {
        use iced::advanced::subscription::{into_recipes, Hasher};
        use std::hash::Hasher as _;
        into_recipes(subscription)
            .iter()
            .map(|recipe| {
                let mut state = Hasher::default();
                recipe.hash(&mut state);
                state.finish()
            })
            .collect()
    }

    #[test]
    fn concurrent_callers_resolve_to_one_frame_recipe() {
        for backend in [Backend::TinySkia, Backend::Wgpu { low_power: false }] {
            let first = recipe_id(frames_for(true, backend));
            let second = recipe_id(frames_for(true, backend));
            assert_eq!(first.len(), 1);
            assert_eq!(first, second);
        }
    }
}
