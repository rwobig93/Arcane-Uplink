//! Ambient scene effects: per-theme animated backdrops under the main window.
//!
//! [`EffectsHost`] renders the active theme's [`AmbientScene`] on a canvas
//! under the content, cross-fades scenes on theme change, picks the frame
//! rate from the tier setting and the [`TierController`], and schedules no
//! frames at all when effects are off, motion is reduced or the main window is
//! hidden or minimised. Widget windows never host a scene.
//!
//! Wiring: build with [`EffectsHost::for_main_window`], call
//! [`EffectsHost::sync`] with [`EffectsInputs::from_ctx`] after every update,
//! route [`EffectsHost::subscription`] messages to [`EffectsHost::update`] and
//! push [`EffectsHost::view`] under the main content with `Stack::push_under`.

pub mod debug;
pub mod host;
pub mod scene;
pub mod scenes;
pub mod tier;

pub use debug::DebugScene;
pub use host::{DevOverrides, EffectsHost, EffectsInputs, EffectsMessage, WindowSignal};
pub use scene::{AmbientScene, NullScene, SceneParams, SceneRegistry};
pub use tier::{FrameMeter, Quality, TierController, TierPolicy};
