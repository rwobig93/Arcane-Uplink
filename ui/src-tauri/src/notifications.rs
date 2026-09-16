//! Desktop toast delivery for the `alerts` pillar (item 1-3): subscribes to
//! `alerts::Topic::Toasts` over the IPC client from `crate::ipc` and shows
//! each `ToastNotification` via `tauri-plugin-notification`, since only the
//! UI (not the privileged agent service) can show OS notifications.
//!
//! Runs for the lifetime of the app in a background task, independent of
//! `ipc::forward_connection_status`: it re-subscribes after every
//! (re)connect and simply retries on disconnect, never panicking or
//! blocking startup when the agent (or the alerts pillar) isn't available
//! yet.

use std::time::Duration;

use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;
use uplink_proto::alerts;

const RETRY_DELAY: Duration = Duration::from_secs(2);

/// Tauri `setup` hook: spawns the forwarding task. Never fails.
pub fn setup(app: &tauri::App) {
    let app_handle = app.handle().clone();
    tauri::async_runtime::spawn(run(app_handle));
}

async fn run(app: AppHandle) {
    loop {
        let Ok(connection) = app.state::<crate::ipc::IpcState>().connection() else {
            tokio::time::sleep(RETRY_DELAY).await;
            continue;
        };
        let Ok(mut subscription) = connection.subscribe(&alerts::Topic::Toasts).await else {
            tokio::time::sleep(RETRY_DELAY).await;
            continue;
        };
        while let Some(Ok(alerts::Event::Toast(toast))) = subscription.next().await {
            show_toast(&app, &toast);
        }
        // Subscription ended (agent disconnected): loop and retry once
        // `IpcState`'s `ReconnectingClient` re-establishes a connection.
        tokio::time::sleep(RETRY_DELAY).await;
    }
}

fn show_toast(app: &AppHandle, toast: &alerts::ToastNotification) {
    let prefix = match (toast.resolved, toast.severity) {
        (true, _) => "Resolved",
        (false, alerts::Severity::Critical) => "Critical",
        (false, alerts::Severity::Warning) => "Warning",
        (false, alerts::Severity::Info) => "Info",
    };
    let title = format!("{prefix}: {}", toast.title);
    if let Err(err) = app
        .notification()
        .builder()
        .title(title)
        .body(toast.body.clone())
        .show()
    {
        eprintln!("uplink-ui notifications: failed to show toast: {err}");
    }
}
