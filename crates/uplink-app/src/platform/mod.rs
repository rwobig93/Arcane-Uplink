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
pub const LINUX_APPLICATION_ID: &str = "uplink-ui";

/// The id the windows carry. In a Flatpak it is the sandbox's app id, which names its desktop
/// file.
#[cfg(target_os = "linux")]
pub fn linux_application_id() -> &'static str {
    use uplink_core::flatpak::Flatpak;

    application_id_for(Flatpak::current().and_then(Flatpak::app_id))
}

/// [`LINUX_APPLICATION_ID`] outside a sandbox or when the sandbox names no app.
pub fn application_id_for(sandbox_id: Option<&str>) -> &str {
    sandbox_id.unwrap_or(LINUX_APPLICATION_ID)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sandbox_that_names_an_app_names_the_windows() {
        assert_eq!(
            application_id_for(Some("dev.arcaneuplink.app")),
            "dev.arcaneuplink.app"
        );
        assert_eq!(application_id_for(None), "uplink-ui");
    }
}
