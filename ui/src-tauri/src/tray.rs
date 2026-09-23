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
//!
//! **The preference is host state, not webview state.** [`TrayState`]'s
//! close-to-tray flag is seeded from [`TraySettingsStore`] during
//! [`setup`], which runs before the event loop can deliver the first
//! `CloseRequested`. The frontend never pushes a startup value at it - see
//! `tray_settings.rs`'s module doc for the defect that behaviour caused.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use serde::Serialize;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Listener, Manager, State};
use uplink_core::collector::CollectorHealth;
use uplink_proto::agent::AgentStatus;
use uplink_proto::client::ConnectionStatus;

use crate::hostlog::host_log;
use crate::tray_settings::TraySettingsStore;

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

/// Managed Tauri state: whether tray creation succeeded, the
/// currently-effective close-to-tray setting (already ANDed with
/// `created` - see [`effective_close_to_tray`]), and the store that
/// preference is loaded from and saved to.
pub struct TrayState {
    created: AtomicBool,
    close_to_tray_enabled: AtomicBool,
    settings: TraySettingsStore,
    dynamic: Mutex<TrayDynamic>,
}

impl TrayState {
    /// Whether a tray icon was actually created this launch - see the
    /// module doc for why that is not the same as "the icon is visible".
    pub(crate) fn created(&self) -> bool {
        self.created.load(Ordering::Relaxed)
    }

    /// The store backing the persisted close-to-tray preference and the
    /// "stay hidden across an update relaunch" flag (item 13-4) - shared so
    /// `update_exit` writes through the same instance [`setup`] already
    /// loaded, instead of opening a second copy of `tray.json`.
    pub(crate) fn settings(&self) -> &TraySettingsStore {
        &self.settings
    }
}

/// A user's close-to-tray preference is only ever honoured while a tray
/// icon was actually created - see the module doc for why "created"
/// doesn't guarantee "visible", and why the Settings UI additionally
/// requires the user to confirm visibility before enabling this at all.
fn effective_close_to_tray(user_enabled: bool, tray_created: bool) -> bool {
    user_enabled && tray_created
}

/// Whether the main window should be shown at startup (item 13-4), given
/// the persisted "stay hidden across this relaunch" flag `update_exit`
/// wrote just before `app.exit(0)`, and whether a tray icon was actually
/// created this launch.
///
/// Fails safe exactly like [`effective_close_to_tray`]: staying hidden
/// requires *both* the flag *and* a working tray, so a tray icon that
/// failed to create - or a missing/corrupt `tray.json`, which
/// `TraySettingsStore::read` already turns into a default `false` flag -
/// can never leave the user with no way to reach a window that starts
/// hidden. Kept a plain function of its inputs, like `effective_close_to_tray`
/// and `startup_close_to_tray` above, so it stays provable without a Tauri
/// runtime.
pub(crate) fn should_show_main_window_at_startup(stay_hidden: bool, tray_created: bool) -> bool {
    !(stay_hidden && tray_created)
}

/// The value the close guard must already hold when the event loop starts:
/// the *saved* preference vetoed against tray availability, never a
/// hard-coded default waiting to be corrected over IPC.
///
/// This is the whole fix for the 2026-09-20 "the app quit itself with exit
/// code 0" defect - see `tray_settings.rs`'s module doc. Keep it a plain
/// function of its inputs so it stays provable without a Tauri runtime.
fn startup_close_to_tray(saved_preference: bool, tray_created: bool) -> bool {
    effective_close_to_tray(saved_preference, tray_created)
}

/// What a tray icon click should do, decided by [`dispatch_tray_click`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrayClickAction {
    /// Show (or re-focus) and focus the main window.
    ShowAndFocus,
    /// Take no action from `on_tray_icon_event` - either this button/state
    /// pair is one we never act on, or (right-click) the underlying
    /// `tray-icon` crate already shows its context menu itself without
    /// routing through this callback at all.
    Delegate,
}

/// Decides the action for one tray icon click, given the raw button, its
/// state, and whether the main window is currently visible.
/// `TrayIconEvent` cannot be constructed in a unit test, so - like
/// [`startup_close_to_tray`] above - this stays a plain function of its
/// inputs to keep it provable without a Tauri runtime.
///
/// Matches on button-**up**, not button-down, so a click that starts on
/// the icon and is dragged off before release never shows the window.
///
/// Left-click always shows and focuses, even when the main window is
/// already visible - `main_window_visible` does not change the result.
/// This mirrors the "Show" menu item's unconditional behaviour exactly
/// (see the `on_menu_event` "show" arm below) and deliberately does
/// **not** toggle back to hidden on a second click: the "Hide" menu item
/// and close-to-tray already own hiding the window, so keeping a
/// left-click on the icon idempotent avoids surprising a user who
/// double-clicks out of habit.
///
/// Right-click (either button state) and every other button delegate:
/// with `show_menu_on_left_click(false)` set on the builder, the
/// `tray-icon` crate still shows its context menu on right-click by
/// default on every platform that emits `TrayIconEvent::Click` at all, so
/// handling it here would be redundant. A future mouse with extra buttons
/// also falls through to `Delegate`, never triggers a show.
fn dispatch_tray_click(
    button: MouseButton,
    button_state: MouseButtonState,
    _main_window_visible: bool,
) -> TrayClickAction {
    match (button, button_state) {
        (MouseButton::Left, MouseButtonState::Up) => TrayClickAction::ShowAndFocus,
        _ => TrayClickAction::Delegate,
    }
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
            host_log!("tray: no bundled default window icon, tray not created");
            false
        }
        Some(icon) => {
            let tray_result = TrayIconBuilder::with_id("main-tray")
                .icon(icon)
                .tooltip("Arcane Uplink")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_tray_icon_event(move |tray, event| {
                    let TrayIconEvent::Click {
                        button,
                        button_state,
                        ..
                    } = event
                    else {
                        return;
                    };
                    let app = tray.app_handle();
                    let window = app.get_webview_window("main");
                    let main_window_visible = window
                        .as_ref()
                        .and_then(|w| w.is_visible().ok())
                        .unwrap_or(false);
                    if dispatch_tray_click(button, button_state, main_window_visible)
                        != TrayClickAction::ShowAndFocus
                    {
                        return;
                    }
                    host_log!("tray: left-click - showing and focusing main window");
                    if let Some(window) = window {
                        crate::webview_visibility::WindowVisibility::show(&window);
                        let _ = window.set_focus();
                    }
                    crate::widgets::on_main_shown(app);
                })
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
                        host_log!("exit: tray menu 'Quit' - calling app.exit(0)");
                        crate::widgets::on_quit(app);
                        app.exit(0);
                    }
                    _ => {}
                })
                .build(app);

            match tray_result {
                Ok(_) => {
                    host_log!("tray: icon created");
                    true
                }
                Err(err) => {
                    host_log!("tray: icon creation failed ({err}) - close-to-tray stays disabled");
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

    // Loaded here, not pushed by the frontend later: the close guard
    // registered below must already know the answer the first time a close
    // arrives (see the module doc and `tray_settings.rs`).
    let settings = TraySettingsStore::in_dir(&app.path().app_config_dir()?);
    let close_to_tray_enabled = startup_close_to_tray(settings.requested(), created);
    host_log!(
        "close-to-tray: loaded saved preference={} tray_created={created} -> in effect={close_to_tray_enabled} (from {})",
        settings.requested(),
        settings.path().display()
    );

    app.manage(TrayState {
        created: AtomicBool::new(created),
        close_to_tray_enabled: AtomicBool::new(close_to_tray_enabled),
        settings,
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
            let enabled = state.close_to_tray_enabled.load(Ordering::Relaxed);
            host_log!(
                "close-guard: main close-requested, close_to_tray_enabled={enabled} -> {}",
                if enabled {
                    "intercepted, hiding to tray"
                } else {
                    "not intercepted, the window will be destroyed and the app will quit"
                }
            );
            if enabled {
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
    /// The close-to-tray preference currently in effect, loaded from
    /// `tray.json` at startup. The host owns this value; the Settings page
    /// renders what it reports here instead of keeping a second copy (see
    /// `tray_settings.rs`).
    pub close_to_tray_enabled: bool,
}

/// Whether tray icon creation succeeded and what close-to-tray is set to,
/// for the Settings page's close-to-tray gate.
#[tauri::command]
pub fn tray_status(state: State<'_, TrayState>) -> TrayStatus {
    TrayStatus {
        created: state.created.load(Ordering::Relaxed),
        close_to_tray_enabled: state.close_to_tray_enabled.load(Ordering::Relaxed),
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
///
/// Only ever called for an explicit user gesture (the Settings toggles).
/// The requested value is persisted so the next launch starts from it;
/// the *vetoed* value never reaches the file, so running on a machine
/// where tray creation fails cannot erase the preference.
#[tauri::command]
pub fn set_close_to_tray_enabled(
    enabled: bool,
    state: State<'_, TrayState>,
) -> SetCloseToTrayResult {
    let created = state.created.load(Ordering::Relaxed);
    let applied = effective_close_to_tray(enabled, created);
    state.settings.set_requested(enabled);
    let previous = state.close_to_tray_enabled.swap(applied, Ordering::Relaxed);
    host_log!(
        "close-to-tray: requested={enabled} tray_created={created} applied={applied} \
         (was {previous}), saved"
    );
    SetCloseToTrayResult { applied }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tray_settings::tests::scratch_dir;

    /// Regression test for the 2026-09-20 "`uplink-ui` quit itself with
    /// exit code 0 while hidden to the tray" defect.
    ///
    /// The guard used to start from a hard-coded `false` and wait for the
    /// main window's React app to push the real value over IPC. A close
    /// arriving before that push was not intercepted, so the main window
    /// was destroyed and `widgets::watch_main_window` quit the app. What
    /// makes the guard reliable is that the value it starts with comes
    /// from the *saved* preference - which is exactly what this asserts.
    #[test]
    fn the_close_guard_starts_from_the_saved_preference_not_a_default() {
        let dir = scratch_dir("startup-preference");

        // The user turns close-to-tray on in Settings; this launch saves it.
        TraySettingsStore::in_dir(&dir).set_requested(true);

        // The next launch, at the point `setup` seeds `TrayState` - before
        // any window exists and with nothing said by the frontend yet.
        let next_launch = TraySettingsStore::in_dir(&dir);
        assert!(
            startup_close_to_tray(next_launch.requested(), true),
            "close-to-tray was saved as on, so the guard must already be armed \
             at startup - starting from a default and waiting for the frontend \
             is the stale-value race that quit the whole app"
        );

        // And the converse still holds: nothing saved means nothing armed,
        // so closing the window with the preference off still quits, which
        // is the intended behaviour (2026-09-19 decision).
        let never_enabled = TraySettingsStore::in_dir(&scratch_dir("startup-default"));
        assert!(!startup_close_to_tray(never_enabled.requested(), true));
    }

    #[test]
    fn a_saved_preference_is_still_vetoed_when_no_tray_was_created() {
        let dir = scratch_dir("startup-no-tray");
        TraySettingsStore::in_dir(&dir).set_requested(true);
        let store = TraySettingsStore::in_dir(&dir);

        assert!(!startup_close_to_tray(store.requested(), false));
        // The veto must not be written back - the preference survives a
        // launch on a machine where tray creation failed.
        assert!(TraySettingsStore::in_dir(&dir).requested());
    }

    #[test]
    fn close_to_tray_is_vetoed_without_a_created_tray() {
        assert!(!effective_close_to_tray(true, false));
        assert!(effective_close_to_tray(true, true));
        assert!(!effective_close_to_tray(false, true));
        assert!(!effective_close_to_tray(false, false));
    }

    /// Item 13-4: the main window stays hidden across an update relaunch
    /// only when both the persisted flag says so *and* a tray icon exists
    /// to bring it back - every other combination fails safe to showing.
    #[test]
    fn main_window_only_stays_hidden_when_both_the_flag_and_a_tray_icon_are_present() {
        assert!(!should_show_main_window_at_startup(true, true));
        assert!(
            should_show_main_window_at_startup(true, false),
            "no tray icon means no way back - must show even though the flag says stay hidden"
        );
        assert!(
            should_show_main_window_at_startup(false, true),
            "ordinary startup: nothing was recorded, so the window shows"
        );
        assert!(
            should_show_main_window_at_startup(false, false),
            "no flag and no tray: still shows"
        );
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
    fn left_click_up_shows_and_focuses() {
        assert_eq!(
            dispatch_tray_click(MouseButton::Left, MouseButtonState::Up, false),
            TrayClickAction::ShowAndFocus
        );
    }

    #[test]
    fn left_click_down_does_nothing() {
        assert_eq!(
            dispatch_tray_click(MouseButton::Left, MouseButtonState::Down, false),
            TrayClickAction::Delegate
        );
    }

    #[test]
    fn right_click_delegates_to_the_platform_default_menu_regardless_of_button_state() {
        assert_eq!(
            dispatch_tray_click(MouseButton::Right, MouseButtonState::Up, false),
            TrayClickAction::Delegate
        );
        assert_eq!(
            dispatch_tray_click(MouseButton::Right, MouseButtonState::Down, false),
            TrayClickAction::Delegate
        );
    }

    /// Documents the already-visible decision from `dispatch_tray_click`'s
    /// doc comment: a left-click while the main window is already shown
    /// still shows and focuses - it never toggles back to hidden.
    #[test]
    fn left_click_up_is_idempotent_when_the_window_is_already_visible() {
        assert_eq!(
            dispatch_tray_click(MouseButton::Left, MouseButtonState::Up, true),
            TrayClickAction::ShowAndFocus
        );
    }

    #[test]
    fn middle_click_does_nothing() {
        assert_eq!(
            dispatch_tray_click(MouseButton::Middle, MouseButtonState::Up, false),
            TrayClickAction::Delegate
        );
        assert_eq!(
            dispatch_tray_click(MouseButton::Middle, MouseButtonState::Down, false),
            TrayClickAction::Delegate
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
