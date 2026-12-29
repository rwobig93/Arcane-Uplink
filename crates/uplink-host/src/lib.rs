//! Desktop host logic shared by the UI shell, independent of any GUI framework.
//! Everything the host pushes toward the UI goes through [`events::HostEvents`].

pub mod compositor;
pub mod events;
pub mod geolocation;
pub mod hostlog;
pub mod ipc;
pub mod paths;
pub mod portal;
pub mod shell_actions;
pub mod startup;
pub mod tray_extension;
pub mod tray_settings;
pub mod update_exit;
pub mod widgets;
