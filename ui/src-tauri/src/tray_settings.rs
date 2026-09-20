//! Host-owned persistence of the close-to-tray preference
//! (`<app config dir>/tray.json`), read by [`crate::tray`]'s close guard.
//!
//! **Why the host owns this.** The preference used to live *only* in the
//! main window's `localStorage`: `TrayState::close_to_tray_enabled` started
//! `false` on every launch and was corrected only once the React app had
//! mounted, resolved `tray_status`, and pushed the stored value back over
//! IPC. Until that push landed, the close guard read a value that
//! contradicted the user's saved preference - so a close arriving first was
//! not intercepted, the main window was genuinely destroyed, and
//! `widgets::watch_main_window`'s `Destroyed` handler quit the whole app
//! (with its widgets) through `app.exit(0)`.
//!
//! That is the intermittent "`uplink-ui` vanished with exit code 0" defect
//! (2026-09-20). The host log measured the margin directly: with no widgets
//! the frontend's push landed 1207ms after the close was handled, but with
//! one widget restoring at startup it landed **7ms** after it - close
//! enough that ordinary scheduling jitter decided whether closing the
//! window hid it or quit the app.
//!
//! Loading the preference here means [`crate::tray::setup`] already holds
//! the right value before the event loop can deliver the first
//! `CloseRequested`, so the guard's decision no longer depends on frontend
//! timing at all. The frontend became a consumer: it *reads* the current
//! value from `tray_status` and only writes on an explicit user gesture.
//!
//! File conventions follow `widgets/config.rs`'s `ConfigStore` - unknown
//! fields ignored, missing ones defaulted, an unparseable file moved aside
//! to `tray.json.bad` rather than failing startup, and writes staged
//! through a temp file so a crash mid-write cannot truncate it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::hostlog::host_log;

pub const SETTINGS_FILE_NAME: &str = "tray.json";
pub const SETTINGS_VERSION: u32 = 1;

/// The persisted tray preferences.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraySettings {
    #[serde(default = "default_version")]
    pub version: u32,
    /// The close-to-tray value the user asked for, exactly as the Settings
    /// page requested it (already ANDed with its "I can see the tray icon"
    /// confirmation - see `ui/src/features/settings/CloseToTraySection.tsx`).
    ///
    /// Stored *before* being ANDed with "a tray icon was actually created",
    /// so a launch on a machine where tray creation happens to fail cannot
    /// silently erase the preference.
    #[serde(default)]
    pub close_to_tray_enabled: bool,
}

impl Default for TraySettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            close_to_tray_enabled: false,
        }
    }
}

fn default_version() -> u32 {
    SETTINGS_VERSION
}

/// Reads [`TraySettings`] once at construction and writes every change
/// straight through, so the file on disk always matches what the guard is
/// using and the next launch starts from it.
pub struct TraySettingsStore {
    path: PathBuf,
    settings: Mutex<TraySettings>,
}

impl TraySettingsStore {
    /// Opens the store over `dir`, loading whatever is already saved there.
    /// Constructing the store *is* the load: there is deliberately no
    /// "empty then populate later" state for the guard to race against.
    pub fn in_dir(dir: &Path) -> Self {
        let path = dir.join(SETTINGS_FILE_NAME);
        let settings = Self::read(&path);
        Self {
            path,
            settings: Mutex::new(settings),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The saved preference. See [`TraySettings::close_to_tray_enabled`]:
    /// this is the *request*, not the effective value - callers still AND
    /// it with tray availability via `tray::effective_close_to_tray`.
    pub fn requested(&self) -> bool {
        self.current().close_to_tray_enabled
    }

    /// Records a new preference and persists it. Returns the value stored,
    /// which is always what was asked for - vetoing against tray
    /// availability is the caller's job and must not reach the file.
    pub fn set_requested(&self, enabled: bool) -> bool {
        let settings = {
            let mut current = self.current_locked();
            if current.close_to_tray_enabled == enabled {
                return enabled;
            }
            current.close_to_tray_enabled = enabled;
            current.version = SETTINGS_VERSION;
            *current
        };
        if let Err(err) = self.write(&settings) {
            host_log!(
                "tray-settings: saving {} failed: {err}",
                self.path.display()
            );
        }
        enabled
    }

    fn current(&self) -> TraySettings {
        *self.current_locked()
    }

    fn current_locked(&self) -> std::sync::MutexGuard<'_, TraySettings> {
        self.settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Missing file means defaults; an unparseable one is moved aside.
    fn read(path: &Path) -> TraySettings {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return TraySettings::default(),
            Err(err) => {
                host_log!("tray-settings: cannot read {}: {err}", path.display());
                return TraySettings::default();
            }
        };
        match serde_json::from_str::<TraySettings>(&text) {
            Ok(settings) => settings,
            Err(err) => {
                let aside = path.with_extension("json.bad");
                host_log!(
                    "tray-settings: {} is not valid ({err}); moved to {} and reset",
                    path.display(),
                    aside.display()
                );
                let _ = fs::rename(path, aside);
                TraySettings::default()
            }
        }
    }

    fn write(&self, settings: &TraySettings) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec_pretty(settings).map_err(io::Error::other)?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &self.path)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Scratch dirs live under the workspace `target/` (repo rule).
    pub(crate) fn scratch_dir(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-scratch/uplink-ui-tray")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_file_means_the_preference_is_off() {
        let dir = scratch_dir("missing");
        assert!(!TraySettingsStore::in_dir(&dir).requested());
    }

    #[test]
    fn the_saved_preference_survives_a_restart() {
        let dir = scratch_dir("roundtrip");
        TraySettingsStore::in_dir(&dir).set_requested(true);
        assert!(TraySettingsStore::in_dir(&dir).requested());

        TraySettingsStore::in_dir(&dir).set_requested(false);
        assert!(!TraySettingsStore::in_dir(&dir).requested());
    }

    #[test]
    fn an_unparseable_file_is_moved_aside_instead_of_failing_startup() {
        let dir = scratch_dir("corrupt");
        let path = dir.join(SETTINGS_FILE_NAME);
        fs::write(&path, "{ not json").unwrap();

        let store = TraySettingsStore::in_dir(&dir);
        assert!(!store.requested());
        assert!(path.with_extension("json.bad").exists());
    }

    #[test]
    fn unknown_fields_and_missing_fields_are_tolerated() {
        let dir = scratch_dir("forward-compat");
        fs::write(
            dir.join(SETTINGS_FILE_NAME),
            r#"{ "closeToTrayEnabled": true, "somethingNewer": 42 }"#,
        )
        .unwrap();
        assert!(TraySettingsStore::in_dir(&dir).requested());
    }
}
