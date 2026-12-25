//! Platform integrations.

pub mod autostart;
pub mod display_server;
pub mod elevated_request;
pub mod elevation;
pub mod frame_probe;
pub mod icon;
pub mod notifications;
pub mod relaunch;
pub mod renderer;
pub mod single_instance;
pub mod tray;
pub mod ui_thread;
pub mod uninstall;
pub mod wayland_activation;
pub mod window_shape;

/// Wayland app id / X11 class; must match `StartupWMClass` in `uplink-ui.desktop`.
#[cfg(target_os = "linux")]
pub const LINUX_APPLICATION_ID: &str = "uplink-ui";
