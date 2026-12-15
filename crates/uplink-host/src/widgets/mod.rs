//! Desktop widgets: small frameless windows that show live resource stats.
//!
//! - [`WidgetManager`] (`manager.rs`) owns config, windows, layering mode,
//!   visibility and feed demand; windows go through
//!   [`window_host::WidgetWindowHost`], which the UI implements.
//! - Config: `<app config dir>/widgets.json` (`config.rs`), including the
//!   "Keep widgets open when the main window is closed" setting (default on).
//! - Data: one host-side resources subscription re-broadcast to every widget
//!   as [`feed::WidgetFeed`] frames (`feed.rs`), plus a one-shot five-minute
//!   history seed for the tile sparklines (`seed.rs`).
//! - Modes: `window` and `alwaysOnTop` are window levels; `onDesktop` and
//!   `dock` go through the [`desktop::DesktopLayer`] (`desktop_windows.rs`,
//!   `desktop_linux.rs`, with docking in `dock_windows.rs` and `dock_x11.rs`).
//!   Where a mode is unavailable (Wayland) the widget runs as a normal window.
//! - Scoping: [`scope::Caller`] keeps widget windows read-only and unable to
//!   manage widgets.

pub mod config;
pub mod desktop;
pub mod desktop_linux;
#[cfg(windows)]
pub mod desktop_windows;
#[cfg(windows)]
pub mod dock_windows;
#[cfg(target_os = "linux")]
pub mod dock_x11;
pub mod feed;
pub mod manager;
pub mod scope;
pub mod seed;
pub mod source;
pub mod window_host;

pub use self::config::{ConfigStore, WidgetMinSize, WidgetMode};
pub use self::desktop::{
    DesktopLayer, DesktopStacking, DisplayInfo, DockRequest, ModeAvailability,
};
pub use self::feed::{FeedReceiver, SnapshotFeed, WidgetFeed, WidgetFeedHub};
pub use self::manager::{NewWidget, WidgetManager, WidgetView, WidgetsOverview};
pub use self::scope::Caller;
pub use self::source::PillarSource;
pub use self::window_host::WidgetWindowHost;
