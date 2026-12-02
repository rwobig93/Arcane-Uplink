//! Linux notifications over D-Bus; the action wait runs on its own thread.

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

pub fn show(toast: &Toast) -> Result<(), String> {
    let handle = notify_rust::Notification::new()
        .summary(&escape_markup(&toast.title))
        .body(&escape_markup(&toast.body))
        .action("default", "Open Arcane Uplink")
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
    use super::escape_markup;

    #[test]
    fn markup_characters_are_escaped() {
        assert_eq!(
            escape_markup("<b>a & b</b>"),
            "&lt;b&gt;a &amp; b&lt;/b&gt;"
        );
    }
}
