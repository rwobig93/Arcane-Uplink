//! Window labels and caller scoping for widget windows.
//!
//! Two layers keep `widget-*` windows at least privilege:
//!
//! 1. `capabilities/widgets.json` grants only drag, resize-drag, close, the
//!    monitor/geometry read+write pair the double-click full-width toggle
//!    needs (item 9-8), and event listen of the core permissions - never
//!    `core:default` (checked by the tests below) - plus a four-command app
//!    surface. App commands are ACL-checked because `build.rs` declares an
//!    app manifest from [`crate::commands::APP_COMMANDS`]; anything not
//!    listed in the capability is refused by Tauri before the command body
//!    runs (`tests/command_acl.rs`).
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

    /// Exactly the core (non-app) permissions a widget window needs. Every
    /// entry below must earn its place with a specific caller - this is the
    /// list a future PR has to edit (and justify) to widen the surface, not
    /// just paste into:
    /// - `allow-start-dragging` / `allow-start-resize-dragging`: the frame's
    ///   own drag handle and eight resize edges (`WidgetFrame.tsx`).
    /// - `allow-close`: the frame's close button.
    /// - `allow-current-monitor`: the full-strip double-click "expand to
    ///   work-area width" toggle (item 9-8) reads the current monitor so it
    ///   expands to *that* monitor's work area, not the primary one, and
    ///   never under the taskbar.
    /// - `allow-outer-position` / `allow-outer-size`: same toggle reads its
    ///   own pre-expand geometry before changing anything, so a second
    ///   double-click can restore it exactly.
    /// - `allow-set-position`: same toggle moves the window's left edge to
    ///   the work area's left edge, and restores it afterward. Tauri's
    ///   `setPosition` only takes a whole `Position` (x and y together, see
    ///   `window.d.ts`) - there is no set-x-only command - so this permission
    ///   is required even though the feature only ever intends to change x
    ///   and always passes the window's existing y straight through.
    /// - `allow-set-size`: same toggle sets the window's width to the work
    ///   area's width, and restores the original size afterward.
    /// - `allow-set-min-size` (item 14-18): a widget window pushes its own
    ///   recomputed minimum size live (`WidgetHost`'s `liveMinSize`) whenever
    ///   its own settings change or it reopens - the window constraining its
    ///   own future resizes, the same self-geometry category as the grants
    ///   above, never widget management (which stays behind `require_main`).
    /// - `core:event:allow-listen` / `allow-unlisten`: receiving the
    ///   `widgets://feed` snapshot broadcast.
    ///
    /// The app command half of `widgets.json` is asserted against the
    /// resolved ACL in `tests/command_acl.rs`.
    const ALLOWED_WIDGET_CORE_PERMISSIONS: &[&str] = &[
        "core:window:allow-start-dragging",
        "core:window:allow-start-resize-dragging",
        "core:window:allow-close",
        "core:window:allow-current-monitor",
        "core:window:allow-outer-position",
        "core:window:allow-outer-size",
        "core:window:allow-set-position",
        "core:window:allow-set-size",
        "core:window:allow-set-min-size",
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
                "widgets.json grants unexpected permission '{permission}' - widget windows are \
                 the least-trusted surface in the app, so every core:window/core:event \
                 permission must be justified by a specific caller and added to \
                 ALLOWED_WIDGET_CORE_PERMISSIONS's doc comment before it can be granted here"
            );
        }
        for required in ALLOWED_WIDGET_CORE_PERMISSIONS {
            assert!(
                core.iter().any(|p| p == required),
                "widgets.json is missing '{required}', which ALLOWED_WIDGET_CORE_PERMISSIONS \
                 documents as required for a specific widget feature - either restore the grant \
                 or, if that feature no longer needs it, remove it from \
                 ALLOWED_WIDGET_CORE_PERMISSIONS too"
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
