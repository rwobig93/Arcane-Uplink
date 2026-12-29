//! Linux notifications over D-Bus; the action wait runs on its own thread.

use uplink_core::flatpak::Flatpak;

use super::bridge::{Activation, Bridge};
use super::toast::Toast;

/// Notification servers render a markup subset in the summary and body.
fn escape_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

/// `sandbox_id` is the Flatpak app id; its desktop file gives the notification the app's name
/// and icon.
fn notification(toast: &Toast, sandbox_id: Option<&str>) -> notify_rust::Notification {
    let mut notification = notify_rust::Notification::new();
    notification
        .summary(&escape_markup(&toast.title))
        .body(&escape_markup(&toast.body))
        .action("default", "Open Arcane Uplink");
    if let Some(id) = sandbox_id {
        notification.hint(notify_rust::Hint::DesktopEntry(id.to_owned()));
    }
    notification
}

pub fn show(toast: &Toast) -> Result<(), String> {
    let handle = notification(toast, Flatpak::current().and_then(Flatpak::app_id))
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

#[cfg(test)]
mod tests {
    use super::super::toast::ToastKind;
    use super::{escape_markup, notification, Toast};

    #[test]
    fn only_a_sandbox_names_its_desktop_file() {
        let toast = Toast {
            title: "t".into(),
            body: "b".into(),
            kind: ToastKind::Event,
            target: None,
        };
        assert!(notification(&toast, None).hints.is_empty());
        let hint = notify_rust::Hint::DesktopEntry("dev.arcaneuplink.app".into());
        assert!(notification(&toast, Some("dev.arcaneuplink.app"))
            .hints
            .contains(&hint));
    }

    #[test]
    fn markup_characters_are_escaped() {
        assert_eq!(
            escape_markup("<b>a & b</b>"),
            "&lt;b&gt;a &amp; b&lt;/b&gt;"
        );
    }
}
