// Learn more about Tauri commands at https://tauri.app/develop/calling-rust/
mod ipc;
mod notifications;
mod platform;
mod tray;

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
                let _ = window.show();
                let _ = window.set_focus();
            }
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
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
