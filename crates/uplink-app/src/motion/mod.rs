//! Eased values and frame scheduling.
//!
//! Components own their [`Animated`], [`AnimatedVec`] or [`AnimatedColor`]
//! state and retarget it whenever new data arrives; a retarget continues from
//! the value currently on screen and never restarts from zero. Every query
//! takes the shared [`MotionClock`], which snaps values to their targets when
//! reduced motion is in effect. The app subscribes to frames through
//! [`frames`] only while [`MotionClock::any_active`] reports running motion.

mod animated;
mod clock;
mod reduced;
mod tokens;

pub use animated::{Animated, AnimatedColor, AnimatedVec};
pub use clock::{frame_interval, frames, Animate, MotionClock, MotionPreference};
pub use reduced::system_prefers_reduced_motion;
pub use tokens::{Easing, MotionDuration};
