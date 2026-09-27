// Learn more about Tauri commands at https://tauri.app/develop/calling-rust/
//
// Every command in the `generate_handler!` list below must also be named in
// `commands::APP_COMMANDS` (which `build.rs` turns into ACL permissions) and
// granted to a window in `capabilities/` - otherwise it is refused for every
// window. `tests/command_acl.rs` enforces both halves.
/// The app's IPC command surface as names - the list `build.rs` turns into
/// ACL permissions. See the file's own comments before adding a command.
pub mod commands;

mod elevation;
mod geolocation;
pub mod hostlog;
mod ipc;
mod notifications;
mod platform;
mod tray;
mod tray_settings;
#[cfg(windows)]
mod update_exit;
mod webview_storage;
mod webview_visibility;
mod widgets;

use tauri::{Manager, RunEvent, WindowEvent};

use crate::hostlog::{host_log, HostLog};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    HostLog::install("run");
    let context = tauri::generate_context!();

    // Before `Builder::build`, deliberately: `build` creates the windows
    // declared in `tauri.conf.json`, and with them the WebView2 environment
    // that opens - and then holds - the profile directory. A reset the user
    // asked for on an earlier launch can only be applied while nothing has
    // that directory open. See `webview_storage.rs` for the whole story.
    let webview_storage =
        webview_storage::WebviewStorage::open_before_first_webview(&context.config().identifier);

    let mut builder = tauri::Builder::default();

    // Single-instance must be registered before other plugins (per
    // `tauri-plugin-single-instance` docs): a second launch focuses the
    // existing window instead of opening a duplicate.
    #[cfg(desktop)]
    {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            host_log!("single-instance: second launch handed to this process, showing main");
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
        .setup(move |app| {
            app.manage(webview_storage);
            #[cfg(desktop)]
            app.handle().plugin(tauri_plugin_autostart::init(
                tauri_plugin_autostart::MacosLauncher::LaunchAgent,
                None,
            ))?;
            ipc::setup(app)?;
            widgets::setup(app)?;
            tray::setup(app)?;
            notifications::setup(app);
            reveal_main_window_unless_staying_hidden(app);
            let mut labels: Vec<String> = app.webview_windows().into_keys().collect();
            labels.sort();
            host_log!("host: setup complete, windows=[{}]", labels.join(", "));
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
            elevation::elevated_pillar_request,
            widgets::widgets_list,
            widgets::widget_get,
            widgets::widgets_feed_latest,
            widgets::widgets_add,
            widgets::widgets_remove,
            widgets::widgets_set_open,
            widgets::widgets_set_mode,
            widgets::widgets_set_settings,
            widgets::widgets_set_keep_open,
            webview_storage::ui_storage_health,
            webview_storage::ui_storage_request_reset,
        ])
        .build(context)
        .expect("error while building tauri application")
        .run(log_run_event);
}

/// The `main` window starts `visible: false` (see `tauri.conf.json`) so it
/// never paints before this decides whether to show it - item 13-4. Runs
/// after [`tray::setup`], which is where the "stay hidden across this
/// relaunch" flag `update_exit` wrote is consumed and where tray-icon
/// availability is known.
fn reveal_main_window_unless_staying_hidden(app: &mut tauri::App) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let (stay_hidden, tray_created) = {
        let state = app.state::<tray::TrayState>();
        (
            state.settings().take_hidden_at_update_exit(),
            state.created(),
        )
    };

    if tray::should_show_main_window_at_startup(stay_hidden, tray_created) {
        webview_visibility::WindowVisibility::show(&window);
        widgets::on_main_shown(app.handle());
    } else {
        host_log!("startup: staying hidden to tray after an update relaunch");
        widgets::on_main_hidden(app.handle());
    }
}

/// Records the event-loop lifecycle so a shutdown is always attributable
/// (see `hostlog.rs`). `ExitRequested` with no code is Tauri's own
/// "every window is gone" exit - distinct from our `AppHandle::exit(0)`
/// call sites, which carry `Some(0)` - so the surviving-window list is
/// logged alongside it.
///
/// Deliberately silent for the high-frequency variants
/// (`MainEventsCleared`, `Moved`, `Resized`, drag/drop): those fire in the
/// measured idle path, which must stay free of log I/O.
fn log_run_event(app: &tauri::AppHandle, event: RunEvent) {
    match event {
        RunEvent::Ready => host_log!("run-event: ready"),
        RunEvent::ExitRequested { code, .. } => {
            let mut labels: Vec<String> = app.webview_windows().into_keys().collect();
            labels.sort();
            host_log!(
                "run-event: exit-requested code={code:?} surviving-windows=[{}]",
                labels.join(", ")
            );
        }
        RunEvent::Exit => host_log!("run-event: exit - event loop finished"),
        RunEvent::WindowEvent { label, event, .. } => match event {
            WindowEvent::CloseRequested { .. } => {
                host_log!("run-event: window '{label}' close-requested")
            }
            WindowEvent::Destroyed => host_log!("run-event: window '{label}' destroyed"),
            WindowEvent::Focused(focused) => {
                host_log!("run-event: window '{label}' focused={focused}")
            }
            _ => {}
        },
        _ => {}
    }
}
