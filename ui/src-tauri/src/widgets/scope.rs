//! Window labels and caller scoping for widget windows.
//!
//! Two layers keep `widget-*` windows at least privilege:
//!
//! 1. `capabilities/widgets.json` grants only drag, resize-drag, close and
//!    event listen of the core permissions - never `core:default` (checked by
//!    the tests below) - plus a four-command app surface. App commands are
//!    ACL-checked because `build.rs` declares an app manifest from
//!    [`crate::commands::APP_COMMANDS`]; anything not listed in the capability
//!    is refused by Tauri before the command body runs
//!    (`tests/command_acl.rs`).
//! 2. Defence in depth, because the ACL is a static allow-list and cannot see
//!    arguments: every command that can change state also checks its caller
//!    here, so widget windows only ever get `Read` tier
//!    ([`caller_tier_allowed`]) and cannot call the widget management commands
//!    ([`require_main`]).

use uplink_core::tier::PermissionTier;

pub const MAIN_LABEL: &str = "main";
pub const WIDGET_LABEL_PREFIX: &str = "widget-";

pub fn label_for(id: &str) -> String {
    format!("{WIDGET_LABEL_PREFIX}{id}")
}

pub fn is_widget_label(label: &str) -> bool {
    label.starts_with(WIDGET_LABEL_PREFIX)
}

/// Widget windows are read-only consumers: `Configure` and `Act` are refused
/// whatever route would serve them. Other windows keep the router's own
/// tier rules.
pub fn caller_tier_allowed(label: &str, tier: PermissionTier) -> bool {
    !is_widget_label(label) || tier == PermissionTier::Read
}

/// Widget management (add, remove, change mode, keep-open setting) is only
/// accepted from the main window.
pub fn require_main(label: &str) -> Result<(), String> {
    if label == MAIN_LABEL {
        Ok(())
    } else {
        Err(format!("window '{label}' may not manage widgets"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    const WIDGETS_CAPABILITY: &str = include_str!("../../capabilities/widgets.json");
    const DEFAULT_CAPABILITY: &str = include_str!("../../capabilities/default.json");

    /// Exactly the core (non-app) permissions a widget window needs: move,
    /// resize, close itself, and receive the snapshot broadcast. The app
    /// command half of `widgets.json` is asserted against the resolved ACL in
    /// `tests/command_acl.rs`.
    const ALLOWED_WIDGET_CORE_PERMISSIONS: &[&str] = &[
        "core:window:allow-start-dragging",
        "core:window:allow-start-resize-dragging",
        "core:window:allow-close",
        "core:event:allow-listen",
        "core:event:allow-unlisten",
    ];

    fn string_list(capability: &Value, key: &str) -> Vec<String> {
        capability[key]
            .as_array()
            .unwrap_or_else(|| panic!("capability has no '{key}' array"))
            .iter()
            .map(|v| v.as_str().expect("string entry").to_string())
            .collect()
    }

    #[test]
    fn widget_windows_never_get_configure_or_act() {
        assert!(caller_tier_allowed("widget-abc", PermissionTier::Read));
        assert!(!caller_tier_allowed(
            "widget-abc",
            PermissionTier::Configure
        ));
        assert!(!caller_tier_allowed("widget-abc", PermissionTier::Act));
        assert!(caller_tier_allowed("main", PermissionTier::Configure));
    }

    #[test]
    fn only_main_manages_widgets() {
        assert!(require_main("main").is_ok());
        assert!(require_main("widget-abc").is_err());
        assert!(require_main("other").is_err());
    }

    #[test]
    fn widget_labels_match_the_capability_glob() {
        assert_eq!(label_for("k3x"), "widget-k3x");
        assert!(is_widget_label(&label_for("k3x")));
        assert!(!is_widget_label(MAIN_LABEL));
    }

    #[test]
    fn widget_capability_is_least_privilege() {
        let capability: Value = serde_json::from_str(WIDGETS_CAPABILITY).unwrap();
        assert_eq!(string_list(&capability, "windows"), vec!["widget-*"]);
        // Plugin/core permissions carry a `<plugin>:` prefix; app command
        // permissions (`allow-…`) do not.
        let core: Vec<String> = string_list(&capability, "permissions")
            .into_iter()
            .filter(|p| p.contains(':'))
            .collect();
        for permission in &core {
            assert!(
                ALLOWED_WIDGET_CORE_PERMISSIONS.contains(&permission.as_str()),
                "widgets.json grants unexpected permission '{permission}'"
            );
        }
        for required in ALLOWED_WIDGET_CORE_PERMISSIONS {
            assert!(
                core.iter().any(|p| p == required),
                "widgets.json is missing '{required}'"
            );
        }
    }

    #[test]
    fn main_capability_does_not_cover_widget_windows() {
        let capability: Value = serde_json::from_str(DEFAULT_CAPABILITY).unwrap();
        let windows = string_list(&capability, "windows");
        assert!(
            windows.iter().all(|w| w == MAIN_LABEL),
            "default.json must stay scoped to the main window, got {windows:?}"
        );
    }
}
