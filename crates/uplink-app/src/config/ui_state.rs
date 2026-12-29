//! Typed access to the free-form `ui_state` map persisted in `ui.json`.

use serde::de::DeserializeOwned;
use serde::Serialize;

use super::model::UiConfig;

/// Dotted keys for persisted UI state; keep every key here so features do not collide.
pub mod keys {
    /// Whether the desktop last allowed the Flatpak app to start at sign-in; the portal cannot be
    /// asked.
    pub const STARTUP_PORTAL_AUTOSTART: &str = "startup.portal_autostart";
    /// Whether the per-core CPU section on the live resources view is expanded.
    pub const RESOURCES_LIVE_CORES_OPEN: &str = "resources.live.cores_open";
    /// Prefix of the per-section open flags on the History tab; the section id follows.
    pub const RESOURCES_HISTORY_SECTION_PREFIX: &str = "resources.history.section.";
    /// Last normal size and position of the main window, and whether it was maximised.
    pub const MAIN_WINDOW: &str = "window.main";
    /// Whether the Events log shows only unread events; off unless stored as `true`.
    pub const EVENTS_LOG_UNREAD_ONLY: &str = "events.log.unread_only";
    /// Whether the Overview uses its compact Zen layout; off unless stored as `true`.
    pub const OVERVIEW_ZEN: &str = "overview.zen";
    /// Which size the Storage tab shows: `allocated` (default) or `logical`.
    pub const STORAGE_SIZE_MODE: &str = "resources.storage.size_mode";
    /// The volume open on the Storage tab.
    pub const STORAGE_SELECTED_VOLUME: &str = "resources.storage.selected_volume";
    /// Whether eligible volumes are scanned through the NTFS file table; the default depends on administrator access.
    pub const STORAGE_FAST_SCAN: &str = "resources.storage.fast_scan";
    /// The explorer view open under a scan: `folders` (default), `files`, `types`, `apps`, `services` or `categories`.
    pub const STORAGE_VIEW: &str = "resources.storage.view";
    /// Whether the Storage tab scans the open volume once the drives are listed; off unless stored as `true`.
    pub const STORAGE_AUTOSCAN: &str = "resources.storage.autoscan";
}

impl UiConfig {
    /// Stored value for `key`, or `None` when absent or not deserializable as `T`.
    pub fn ui_state<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        serde_json::from_value(self.ui_state.get(key)?.clone()).ok()
    }

    pub fn ui_state_or<T: DeserializeOwned>(&self, key: &str, default: T) -> T {
        self.ui_state(key).unwrap_or(default)
    }

    pub fn ui_state_bool(&self, key: &str, default: bool) -> bool {
        self.ui_state_or(key, default)
    }

    /// Stores `value`; a value equal to `default` removes the key so the file stays minimal.
    pub fn set_ui_state_or<T: Serialize>(&mut self, key: &str, value: T, default: T) {
        let (Ok(value), Ok(default)) = (serde_json::to_value(value), serde_json::to_value(default))
        else {
            return;
        };
        if value == default {
            self.ui_state.remove(key);
        } else {
            self.ui_state.insert(key.to_owned(), value);
        }
    }

    pub fn set_ui_state_bool(&mut self, key: &str, value: bool, default: bool) {
        self.set_ui_state_or(key, value, default);
    }
}
