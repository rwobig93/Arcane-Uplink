//! System tray: icon, quick-stats menu item, Show/Hide/Quit, and the
//! close-to-tray decision (item 1-5, plan steps 6-7).
//!
//! **Tray availability is a platform fact, not a bug to fix further.** On
//! Windows and KDE Plasma (which ships a working StatusNotifierItem host),
//! tray creation and visibility are reliable. On **GNOME Wayland**, the
//! shell does not implement the StatusNotifierItem/AppIndicator protocol at
//! all unless the user has installed the "AppIndicator and KStatusNotifierItem
//! Support" GNOME Shell extension - `TrayIconBuilder::build` can still
//! return `Ok` there (the icon is registered with the (non-existent) host)
//! while nothing is ever visible. Because Tauri has no reliable
//! "is my icon actually visible" signal, close-to-tray defaults to
//! **disabled** even when `TrayIconBuilder::build` succeeds, and the
//! Settings page only offers to enable it after both (a) tray creation
//! succeeded here and (b) the user has ticked a "I can see the tray icon"
//! confirmation - see `set_close_to_tray_enabled` and
//! `ui/src/features/settings/CloseToTraySection.tsx`. This is the
//! plan's documented workaround, not a workaround for a bug: never trap
//! the user in a windowless state.
//!
//! The menu is always attached to the tray icon (never a bare icon with no
//! menu), since GNOME's AppIndicator extension requires a menu to be
//! present for the icon to render at all.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use serde::Serialize;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Listener, Manager, State};
use uplink_core::collector::CollectorHealth;
use uplink_proto::agent::AgentStatus;
use uplink_proto::client::ConnectionStatus;

/// Connection state as tracked for the tray's quick-stats line - a reduced
/// projection of [`ConnectionStatus`] since the tray only needs
/// connected/connecting/disconnected, not retry timers or error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnState {
    Connecting,
    Connected,
    Disconnected,
}

struct TrayDynamic {
    conn: ConnState,
    collectors_total: usize,
    collectors_degraded: usize,
    quick_stats_item: Option<MenuItem<tauri::Wry>>,
}

/// Managed Tauri state: whether tray creation succeeded, and the
/// currently-effective close-to-tray setting (already ANDed with
/// `created` - see [`effective_close_to_tray`]).
pub struct TrayState {
    created: AtomicBool,
    close_to_tray_enabled: AtomicBool,
    dynamic: Mutex<TrayDynamic>,
}

/// A user's close-to-tray preference is only ever honoured while a tray
/// icon was actually created - see the module doc for why "created"
/// doesn't guarantee "visible", and why the Settings UI additionally
/// requires the user to confirm visibility before enabling this at all.
fn effective_close_to_tray(user_enabled: bool, tray_created: bool) -> bool {
    user_enabled && tray_created
}

/// Tray entry that hides or shows every widget window (item 6-13).
fn widgets_toggle_text(hidden: bool) -> &'static str {
    if hidden {
        "Show widgets"
    } else {
        "Hide widgets"
    }
}

fn format_quick_stats(
    conn: ConnState,
    collectors_total: usize,
    collectors_degraded: usize,
) -> String {
    match conn {
        ConnState::Connecting => "Agent: connecting...".to_string(),
        ConnState::Disconnected => "Agent: disconnected (degraded mode)".to_string(),
        ConnState::Connected if collectors_total == 0 => "Agent: connected".to_string(),
        ConnState::Connected => {
            let noun = if collectors_total == 1 {
                "collector"
            } else {
                "collectors"
            };
            format!("Agent: connected - {collectors_total} {noun} ({collectors_degraded} degraded)")
        }
    }
}

/// Tauri `setup` hook. Never fails the app if tray creation itself fails
/// (see module doc) - only propagates errors building the menu items
/// themselves, which would indicate a real bug.
pub fn setup(app: &mut tauri::App) -> tauri::Result<()> {
    let show_i = MenuItem::with_id(app, "show", "Show", true, None::<&str>)?;
    let hide_i = MenuItem::with_id(app, "hide", "Hide", true, None::<&str>)?;
    let quit_i = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let widgets_i = MenuItem::with_id(
        app,
        "widgets-toggle",
        widgets_toggle_text(false),
        true,
        None::<&str>,
    )?;
    let quick_stats_i = MenuItem::with_id(
        app,
        "quick-stats",
        format_quick_stats(ConnState::Connecting, 0, 0),
        false,
        None::<&str>,
    )?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    // Menu is always attached - required for AppIndicator/StatusNotifierItem
    // visibility on GNOME (see module doc).
    let menu = Menu::with_items(
        app,
        &[
            &quick_stats_i,
            &sep1,
            &show_i,
            &hide_i,
            &widgets_i,
            &sep2,
            &quit_i,
        ],
    )?;

    let created = match app.default_window_icon().cloned() {
        None => {
            eprintln!("uplink-ui tray: no bundled default window icon available, skipping tray");
            false
        }
        Some(icon) => {
            let tray_result = TrayIconBuilder::with_id("main-tray")
                .icon(icon)
                .tooltip("Arcane Uplink")
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(move |app, event| match event.id.as_ref() {
                    "show" => {
                        if let Some(window) = app.get_webview_window("main") {
                            crate::webview_visibility::WindowVisibility::show(&window);
                            let _ = window.set_focus();
                        }
                        crate::widgets::on_main_shown(app);
                    }
                    "hide" => {
                        if let Some(window) = app.get_webview_window("main") {
                            crate::webview_visibility::WindowVisibility::hide(&window);
                        }
                        crate::widgets::on_main_hidden(app);
                    }
                    "widgets-toggle" => {
                        let hidden = crate::widgets::toggle_hidden(app);
                        let _ = widgets_i.set_text(widgets_toggle_text(hidden));
                    }
                    "quit" => {
                        crate::widgets::on_quit(app);
                        app.exit(0);
                    }
                    _ => {}
                })
                .build(app);

            match tray_result {
                Ok(_) => true,
                Err(err) => {
                    eprintln!(
                        "uplink-ui tray: tray icon creation failed (expected on some Linux \
                         desktops without a StatusNotifierItem/AppIndicator host, e.g. GNOME \
                         without the AppIndicator GNOME Shell extension - close-to-tray stays \
                         disabled): {err}"
                    );
                    false
                }
            }
        }
    };

    app.manage(TrayState {
        created: AtomicBool::new(created),
        close_to_tray_enabled: AtomicBool::new(false),
        dynamic: Mutex::new(TrayDynamic {
            conn: ConnState::Connecting,
            collectors_total: 0,
            collectors_degraded: 0,
            quick_stats_item: Some(quick_stats_i),
        }),
    });

    register_window_close_guard(app);
    register_status_listeners(app);
    Ok(())
}

/// Intercepts the main window's close request (native close button, Alt+F4,
/// taskbar close - anything, not just our custom titlebar's close button)
/// and hides instead of closing when close-to-tray is effectively enabled.
fn register_window_close_guard(app: &tauri::App) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let app_handle = app.handle().clone();
    let window_for_hide = window.clone();
    window.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            let state = app_handle.state::<TrayState>();
            if state.close_to_tray_enabled.load(Ordering::Relaxed) {
                api.prevent_close();
                crate::webview_visibility::WindowVisibility::hide(&window_for_hide);
                crate::widgets::on_main_hidden(&app_handle);
            }
        }
    });
}

/// Keeps the quick-stats menu item current by listening to the same
/// `ipc://connection-status` / `agent://status` events the frontend
/// consumes (see `crate::ipc`), rather than opening a second IPC
/// subscription from the tray.
fn register_status_listeners(app: &tauri::App) {
    let conn_handle = app.handle().clone();
    app.listen(crate::ipc::EVENT_CONNECTION_STATUS, move |event| {
        let Ok(status) = serde_json::from_str::<ConnectionStatus>(event.payload()) else {
            return;
        };
        let conn = match status {
            ConnectionStatus::Connecting { .. } => ConnState::Connecting,
            ConnectionStatus::Connected { .. } => ConnState::Connected,
            ConnectionStatus::Disconnected { .. } => ConnState::Disconnected,
        };
        update_quick_stats(&conn_handle, |d| d.conn = conn);
    });

    let agent_handle = app.handle().clone();
    app.listen(crate::ipc::EVENT_AGENT_STATUS, move |event| {
        let Ok(status) = serde_json::from_str::<AgentStatus>(event.payload()) else {
            return;
        };
        let total = status.collectors.len();
        // `Starting` (item 4-10) is a collector warming up, not a failure -
        // counting it here would flash the tray "degraded" for every
        // collector's first sampling interval on every agent start.
        let degraded = status
            .collectors
            .iter()
            .filter(|c| {
                !matches!(
                    c.health,
                    CollectorHealth::Healthy | CollectorHealth::Starting
                )
            })
            .count();
        update_quick_stats(&agent_handle, |d| {
            d.collectors_total = total;
            d.collectors_degraded = degraded;
        });
    });
}

fn update_quick_stats(app: &AppHandle, mutate: impl FnOnce(&mut TrayDynamic)) {
    let state = app.state::<TrayState>();
    let mut dynamic = state.dynamic.lock().expect("tray dynamic state poisoned");
    mutate(&mut dynamic);
    let text = format_quick_stats(
        dynamic.conn,
        dynamic.collectors_total,
        dynamic.collectors_degraded,
    );
    if let Some(item) = &dynamic.quick_stats_item {
        let _ = item.set_text(text);
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayStatus {
    /// Whether `TrayIconBuilder::build` succeeded - **not** a guarantee the
    /// icon is visually visible (see module doc).
    pub created: bool,
}

/// Whether tray icon creation succeeded, for the Settings page's
/// close-to-tray gate.
#[tauri::command]
pub fn tray_status(state: State<'_, TrayState>) -> TrayStatus {
    TrayStatus {
        created: state.created.load(Ordering::Relaxed),
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetCloseToTrayResult {
    /// The value actually applied - may be `false` even when `enabled: true`
    /// was requested, if no tray was created.
    pub applied: bool,
}

/// Sets the user's close-to-tray preference. Always vetoed (never applied)
/// when no tray was created, regardless of what the frontend requests -
/// see [`effective_close_to_tray`].
#[tauri::command]
pub fn set_close_to_tray_enabled(
    enabled: bool,
    state: State<'_, TrayState>,
) -> SetCloseToTrayResult {
    let created = state.created.load(Ordering::Relaxed);
    let applied = effective_close_to_tray(enabled, created);
    state
        .close_to_tray_enabled
        .store(applied, Ordering::Relaxed);
    SetCloseToTrayResult { applied }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_to_tray_is_vetoed_without_a_created_tray() {
        assert!(!effective_close_to_tray(true, false));
        assert!(effective_close_to_tray(true, true));
        assert!(!effective_close_to_tray(false, true));
        assert!(!effective_close_to_tray(false, false));
    }

    #[test]
    fn widgets_toggle_offers_the_opposite_of_the_current_state() {
        assert_eq!(widgets_toggle_text(false), "Hide widgets");
        assert_eq!(widgets_toggle_text(true), "Show widgets");
    }

    #[test]
    fn quick_stats_text_reflects_connection_state() {
        assert_eq!(
            format_quick_stats(ConnState::Connecting, 0, 0),
            "Agent: connecting..."
        );
        assert_eq!(
            format_quick_stats(ConnState::Disconnected, 0, 0),
            "Agent: disconnected (degraded mode)"
        );
        assert_eq!(
            format_quick_stats(ConnState::Connected, 0, 0),
            "Agent: connected"
        );
    }

    #[test]
    fn quick_stats_text_pluralises_collector_counts() {
        assert_eq!(
            format_quick_stats(ConnState::Connected, 1, 0),
            "Agent: connected - 1 collector (0 degraded)"
        );
        assert_eq!(
            format_quick_stats(ConnState::Connected, 3, 1),
            "Agent: connected - 3 collectors (1 degraded)"
        );
    }
}
