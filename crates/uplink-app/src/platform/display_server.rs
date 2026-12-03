//! Display server choice on Linux Wayland sessions.
//!
//! winit connects to Wayland whenever `WAYLAND_DISPLAY` is set, and Wayland ignores window
//! levels such as always on top. The opt-in setting moves the whole app onto XWayland by
//! clearing the Wayland variables before the toolkit starts.

use crate::config::UiConfig;

/// Applies the display server choice. Call it before iced starts and before any other thread
/// reads the environment; the config writer thread only waits on a channel.
pub fn apply_before_boot(config: &UiConfig) {
    #[cfg(target_os = "linux")]
    if config.use_xwayland {
        use uplink_host::hostlog::HostLog;
        use uplink_host::widgets::desktop_linux::force_xwayland;

        if force_xwayland() {
            HostLog::record(format_args!("display: running through XWayland"));
        } else {
            HostLog::record(format_args!(
                "display: XWayland requested but DISPLAY is not set; staying on Wayland"
            ));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = config;
}
