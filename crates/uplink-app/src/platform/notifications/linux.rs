//! Linux notifications over D-Bus; the action wait runs on its own thread.

use super::bridge::{Activation, Bridge};
use super::toast::Toast;

pub fn show(toast: &Toast) -> Result<(), String> {
    let handle = notify_rust::Notification::new()
        .summary(&toast.title)
        .body(&toast.body)
        .action("default", "Open")
        .show()
        .map_err(|e| e.to_string())?;
    let target = toast.target;
    // `wait_for_action` blocks until the user acts or the notification closes.
    std::thread::spawn(move || {
        handle.wait_for_action(|action| {
            if action != "__closed" {
                Bridge::send(Activation { target });
            }
        });
    });
    Ok(())
}
