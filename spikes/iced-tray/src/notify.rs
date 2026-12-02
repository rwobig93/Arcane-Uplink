//! Raises a desktop notification and routes its activation back into the bridge.

use crate::bridge::{Bridge, BridgeEvent};

/// AUMID used for toasts. Defaults to the PowerShell AUMID, which always has a Start Menu entry;
/// set `ICED_TRAY_AUMID` to the id of the dev shortcut to test with an app-specific identity.
#[cfg(windows)]
fn app_user_model_id() -> String {
    std::env::var("ICED_TRAY_AUMID")
        .unwrap_or_else(|_| tauri_winrt_notification::Toast::POWERSHELL_APP_ID.to_owned())
}

#[cfg(windows)]
pub fn show(title: &str, body: &str) -> Result<(), String> {
    use tauri_winrt_notification::Toast;

    Toast::new(&app_user_model_id())
        .title(title)
        .text1(body)
        .add_button("Open", "open")
        .on_activated(|action| {
            Bridge::send(BridgeEvent::NotificationActivated(action));
            Ok(())
        })
        .on_dismissed(|_| {
            Bridge::send(BridgeEvent::NotificationDismissed);
            Ok(())
        })
        .show()
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "linux")]
pub fn show(title: &str, body: &str) -> Result<(), String> {
    let handle = notify_rust::Notification::new()
        .summary(title)
        .body(body)
        .action("default", "Open")
        .show()
        .map_err(|e| e.to_string())?;
    // `wait_for_action` blocks until the user acts or the notification closes.
    std::thread::spawn(move || {
        handle.wait_for_action(|action| match action {
            "__closed" => Bridge::send(BridgeEvent::NotificationDismissed),
            other => Bridge::send(BridgeEvent::NotificationActivated(Some(other.to_owned()))),
        });
    });
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn show(_title: &str, _body: &str) -> Result<(), String> {
    Err("notifications are only implemented for Windows and Linux".to_owned())
}
