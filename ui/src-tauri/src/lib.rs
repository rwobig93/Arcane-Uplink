// Learn more about Tauri commands at https://tauri.app/develop/calling-rust/
//
// Every command in the `generate_handler!` list below must also be named in
// `commands::APP_COMMANDS` (which `build.rs` turns into ACL permissions) and
// granted to a window in `capabilities/` - otherwise it is refused for every
// window. `tests/command_acl.rs` enforces both halves.
/// The app's IPC command surface as names - the list `build.rs` turns into
/// ACL permissions. See the file's own comments before adding a command.
pub mod commands;

mod geolocation;
mod ipc;
mod notifications;
mod platform;
mod tray;
mod webview_visibility;
mod widgets;

use tauri::Manager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut builder = tauri::Builder::default();

    // Single-instance must be registered before other plugins (per
    // `tauri-plugin-single-instance` docs): a second launch focuses the
    // existing window instead of opening a duplicate.
    #[cfg(desktop)]
    {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                webview_visibility::WindowVisibility::show(&window);
                let _ = window.set_focus();
            }
            widgets::on_main_shown(app);
        }));
    }

    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            #[cfg(desktop)]
            app.handle().plugin(tauri_plugin_autostart::init(
                tauri_plugin_autostart::MacosLauncher::LaunchAgent,
                None,
            ))?;
            ipc::setup(app)?;
            widgets::setup(app)?;
            tray::setup(app)?;
            notifications::setup(app);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            ipc::ipc_connection_status,
            ipc::agent_status,
            ipc::agent_set_log_level,
            ipc::pillars::pillar_request,
            ipc::pillars::pillar_subscribe,
            ipc::pillars::pillar_unsubscribe,
            ipc::pillars::pillar_mode,
            tray::tray_status,
            tray::set_close_to_tray_enabled,
            platform::current_platform,
            geolocation::current_location,
            widgets::widgets_list,
            widgets::widget_get,
            widgets::widgets_feed_latest,
            widgets::widgets_add,
            widgets::widgets_remove,
            widgets::widgets_set_open,
            widgets::widgets_set_mode,
            widgets::widgets_set_settings,
            widgets::widgets_set_keep_open,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
