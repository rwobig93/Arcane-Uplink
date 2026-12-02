//! Shared building blocks for the iced UI spike binaries.

pub mod anim;
pub mod mock;
pub mod palette;
pub mod style;
pub mod switcher;
pub mod widgets;

pub use anim::{pulse, Tween};
pub use palette::{NeonPalette, Preset};
pub use switcher::ThemeState;
