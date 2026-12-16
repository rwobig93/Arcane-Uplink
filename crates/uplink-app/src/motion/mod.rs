//! Eased values and frame scheduling.
//!
//! Components own their [`Animated`], [`AnimatedVec`] or [`AnimatedColor`]
//! state and retarget it whenever new data arrives; a retarget continues from
//! the value currently on screen and never restarts from zero. Every query
//! takes the shared [`MotionClock`], which snaps values to their targets when
//! reduced motion is in effect. The app subscribes to frames through
//! [`frames`] only while [`MotionClock::any_active`] reports running motion;
//! canvases in widget windows pace their own window's redraws instead
//! ([`FramePace`]).

mod animated;
mod clock;
mod pace;
mod reduced;
mod tokens;

pub use animated::{Animated, AnimatedColor, AnimatedVec};
#[cfg(test)]
pub(crate) use clock::frame_stream_count;
pub use clock::{
    frame_interval, frames, is_main_window, main_shown, set_main_shown, set_main_window, Animate,
    MotionClock, MotionPreference,
};
pub use pace::{
    set_app_focused, set_effects_off, set_smooth_chart_scroll, FramePace, PacedFrame, ScrollGate,
};
pub use reduced::system_prefers_reduced_motion;
pub use tokens::{Easing, MotionDuration};
