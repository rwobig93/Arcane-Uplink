//! Desktop widgets (item 6-13): small frameless `widget-<id>` windows that
//! show live resource stats, managed from the Widgets page (`/widgets`) and
//! rendered by the `/widget/:id` route.
//!
//! - [`WidgetManager`] (`manager.rs`) owns config, windows, layering mode,
//!   visibility and broadcast demand; windows go through
//!   [`host::WidgetWindowHost`] (`host.rs`).
//! - Config: `<app config dir>/widgets.json` (`config.rs`), including the
//!   "Keep widgets open when the main window is closed" setting (default on).
//! - Data: one host-side resources subscription re-emitted to every widget as
//!   [`broadcast::EVENT_WIDGET_FEED`] (`broadcast.rs`), plus a one-shot
//!   five-minute history seed for the tile sparklines (`seed.rs`).
//! - Modes: `window` and `alwaysOnTop` here; `onDesktop` is the
//!   [`desktop::DesktopLayer`] hook filled by 6-15 (Windows) and 6-16 (Linux).
//! - Scoping: `capabilities/widgets.json` plus the command-level caller checks
//!   in `scope.rs`.
//! - Lifecycle: widgets live while the app runs (including when the main
//!   window is hidden to the tray); a real close of the main window quits the
//!   app and so closes them. Tray hooks: [`on_main_hidden`], [`on_main_shown`],
//!   [`toggle_hidden`], [`on_quit`].

mod broadcast;
mod config;
mod desktop;
#[cfg(target_os = "linux")]
mod desktop_linux;
#[cfg(windows)]
mod desktop_windows;
mod host;
mod manager;
pub mod scope;
mod seed;

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tauri::{AppHandle, Manager, WebviewWindow, WindowEvent};

pub use self::broadcast::WidgetFeed;
pub use self::config::{WidgetMinSize, WidgetMode};
pub use self::manager::{NewWidget, WidgetManager, WidgetView, WidgetsOverview};

use self::broadcast::SnapshotBroadcaster;
use self::config::ConfigStore;
use self::host::TauriWindowHost;
use self::scope::{require_main, MAIN_LABEL};
use crate::hostlog::host_log;

/// Sent to one widget window when its config (mode, settings) changes.
pub const EVENT_WIDGET_CONFIG: &str = "widgets://config";
/// Sent to the main window whenever the widget list or state changes.
pub const EVENT_WIDGETS_CHANGED: &str = "widgets://changed";

/// Pause after the last geometry change before writing the config.
const GEOMETRY_SAVE_DEBOUNCE: Duration = Duration::from_millis(750);

/// Tauri `setup` hook: loads the config, restores open widgets and wires the
/// main-window lifecycle. Must run after `ipc::setup` (the broadcast uses the
/// pillar router).
pub fn setup(app: &mut tauri::App) -> tauri::Result<()> {
    let handle = app.handle().clone();
    let store = ConfigStore::in_dir(&app.path().app_config_dir()?);
    let host = Arc::new(TauriWindowHost::new(
        handle.clone(),
        desktop::platform_desktop_layer(),
    ));
    let feed = Arc::new(SnapshotBroadcaster::new(handle.clone()));
    app.manage(WidgetManager::new(store, host, feed));
    app.state::<WidgetManager>().restore();

    let saver = handle.clone();
    tauri::async_runtime::spawn(async move {
        let manager = saver.state::<WidgetManager>();
        loop {
            manager.save_requested().notified().await;
            tokio::time::sleep(GEOMETRY_SAVE_DEBOUNCE).await;
            manager.flush();
        }
    });

    if let Some(main) = app.get_webview_window(MAIN_LABEL) {
        watch_main_window(&main, handle);
    }
    Ok(())
}

/// Widget windows would otherwise keep the process alive after a real close
/// of the main window (close-to-tray off), leaving the user without the app
/// they just closed - so that close quits, as it did before widgets existed.
fn watch_main_window(main: &WebviewWindow, app: AppHandle) {
    main.on_window_event(move |event| {
        if matches!(event, WindowEvent::Destroyed) {
            host_log!(
                "exit: main window destroyed (close-to-tray did not intercept its close) - \
                 calling app.exit(0)"
            );
            on_quit(&app);
            app.exit(0);
        }
    });
}

/// The main window was hidden to the tray.
pub fn on_main_hidden(app: &AppHandle) {
    if let Some(manager) = app.try_state::<WidgetManager>() {
        manager.main_hidden();
    }
}

/// The main window was shown again (tray, second launch).
pub fn on_main_shown(app: &AppHandle) {
    if let Some(manager) = app.try_state::<WidgetManager>() {
        manager.main_shown();
    }
}

/// Tray "Hide widgets" / "Show widgets"; returns `true` when now hidden.
pub fn toggle_hidden(app: &AppHandle) -> bool {
    app.try_state::<WidgetManager>()
        .map(|manager| manager.toggle_hidden())
        .unwrap_or(false)
}

/// Writes pending geometry before the app exits.
pub fn on_quit(app: &AppHandle) {
    if let Some(manager) = app.try_state::<WidgetManager>() {
        manager.flush();
    }
}

// region: commands
//
// Async so window creation never runs on the main thread inside a command
// (creating a webview window from a synchronous command deadlocks on Windows).

#[tauri::command]
pub async fn widgets_list(
    state: tauri::State<'_, WidgetManager>,
) -> Result<WidgetsOverview, String> {
    Ok(state.overview())
}

/// Any window may read one widget's config (the widget host reads its own).
#[tauri::command]
pub async fn widget_get(
    state: tauri::State<'_, WidgetManager>,
    id: String,
) -> Result<WidgetView, String> {
    state.view(&id)
}

/// What a widget window that just opened missed - the history seed and the
/// last broadcast snapshot - so its tiles render a full window immediately.
#[tauri::command]
pub async fn widgets_feed_latest(
    state: tauri::State<'_, WidgetManager>,
) -> Result<Vec<WidgetFeed>, String> {
    Ok(state.feed_replay())
}

/// A new widget is created at exactly its kind's minimum size (the frontend
/// registry sets `defaultSize == minSize` for this reason, see
/// `ui/src/features/widgets/bodies/*/index.ts`), so the create-time
/// `width`/`height` already carry the value to persist as [`WidgetMinSize`] -
/// no separate `minWidth`/`minHeight` parameter is needed on this command.
#[tauri::command]
pub async fn widgets_add(
    window: tauri::Window,
    state: tauri::State<'_, WidgetManager>,
    kind: String,
    mode: WidgetMode,
    width: f64,
    height: f64,
    settings: Option<Value>,
) -> Result<WidgetView, String> {
    require_main(window.label())?;
    state.add(NewWidget {
        kind,
        mode,
        width,
        height,
        min_size: Some(WidgetMinSize { width, height }),
        settings: settings.unwrap_or(Value::Null),
    })
}

#[tauri::command]
pub async fn widgets_remove(
    window: tauri::Window,
    state: tauri::State<'_, WidgetManager>,
    id: String,
) -> Result<(), String> {
    require_main(window.label())?;
    state.remove(&id)
}

#[tauri::command]
pub async fn widgets_set_open(
    window: tauri::Window,
    state: tauri::State<'_, WidgetManager>,
    id: String,
    open: bool,
) -> Result<WidgetView, String> {
    require_main(window.label())?;
    state.set_open(&id, open)
}

#[tauri::command]
pub async fn widgets_set_mode(
    window: tauri::Window,
    state: tauri::State<'_, WidgetManager>,
    id: String,
    mode: WidgetMode,
) -> Result<WidgetView, String> {
    require_main(window.label())?;
    state.set_mode(&id, mode)
}

/// Item 14-18: `min_size` is an optional, separate, opaque parameter (never
/// derived from `settings` here - Rust still never inspects it) that lets a
/// caller which already knows the widget's new tile count (the frontend
/// registry, e.g. `WidgetTypeDefinition.liveMinSize`) persist the recomputed
/// floor in the same round trip as the settings change that caused it.
/// Omitted (`None`) leaves `min_size` untouched, matching every caller today.
#[tauri::command]
pub async fn widgets_set_settings(
    window: tauri::Window,
    state: tauri::State<'_, WidgetManager>,
    id: String,
    settings: Value,
    min_size: Option<WidgetMinSize>,
) -> Result<WidgetView, String> {
    require_main(window.label())?;
    let view = state.set_settings(&id, settings)?;
    match min_size {
        Some(min_size) => state.set_min_size(&id, min_size),
        None => Ok(view),
    }
}

#[tauri::command]
pub async fn widgets_set_keep_open(
    window: tauri::Window,
    state: tauri::State<'_, WidgetManager>,
    enabled: bool,
) -> Result<(), String> {
    require_main(window.label())?;
    state.set_keep_open(enabled);
    Ok(())
}

// endregion
