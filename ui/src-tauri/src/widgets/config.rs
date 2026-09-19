//! Widget config model and its UI-local JSON persistence
//! (`<app config dir>/widgets.json`).
//!
//! The file is owned by the UI process only - the agent never sees it. Unknown
//! fields are ignored and missing ones take their defaults, so older and newer
//! builds can share one file. A file that cannot be parsed is moved aside to
//! `widgets.json.bad` and replaced by the defaults rather than failing startup.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CONFIG_FILE_NAME: &str = "widgets.json";
pub const CONFIG_VERSION: u32 = 1;

/// How a widget window is layered against other windows.
///
/// `OnDesktop` (always below every application window) is served by the
/// platform [`super::desktop::DesktopLayer`]; until 6-15 / 6-16 land it
/// reports unavailable and widgets asking for it run in `Window` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WidgetMode {
    Window,
    AlwaysOnTop,
    OnDesktop,
}

impl WidgetMode {
    pub const ALL: [WidgetMode; 3] = [
        WidgetMode::Window,
        WidgetMode::AlwaysOnTop,
        WidgetMode::OnDesktop,
    ];
}

/// Logical (DPI-independent) window geometry. `x`/`y` are `None` until the
/// window has been placed once, letting the OS choose the first position.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetGeometry {
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
    pub width: f64,
    pub height: f64,
}

impl WidgetGeometry {
    pub const MIN_WIDTH: f64 = 80.0;
    pub const MIN_HEIGHT: f64 = 40.0;

    pub fn sized(width: f64, height: f64) -> Self {
        Self {
            x: None,
            y: None,
            width,
            height,
        }
        .clamped()
    }

    /// Never lets a corrupt or hand-edited size produce an invisible window.
    pub fn clamped(mut self) -> Self {
        if !self.width.is_finite() || self.width < Self::MIN_WIDTH {
            self.width = Self::MIN_WIDTH;
        }
        if !self.height.is_finite() || self.height < Self::MIN_HEIGHT {
            self.height = Self::MIN_HEIGHT;
        }
        self.x = self.x.filter(|v| v.is_finite());
        self.y = self.y.filter(|v| v.is_finite());
        self
    }
}

/// One configured widget. `kind` and `settings` are opaque to Rust: the
/// frontend widget type registry (`ui/src/features/widgets/registry/`)
/// owns their meaning, so new widget types never need a Rust change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetConfig {
    pub id: String,
    pub kind: String,
    pub mode: WidgetMode,
    /// `false` once the user closed the window; kept so its settings survive.
    #[serde(default = "default_true")]
    pub open: bool,
    pub geometry: WidgetGeometry,
    #[serde(default)]
    pub settings: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetsFile {
    #[serde(default = "default_version")]
    pub version: u32,
    /// "Keep widgets open when the main window is closed" (default on). Off
    /// means hiding the main window to the tray hides the widgets too.
    #[serde(default = "default_true")]
    pub keep_open_when_main_closed: bool,
    #[serde(default)]
    pub widgets: Vec<WidgetConfig>,
}

impl Default for WidgetsFile {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            keep_open_when_main_closed: true,
            widgets: Vec::new(),
        }
    }
}

impl WidgetsFile {
    pub fn get(&self, id: &str) -> Option<&WidgetConfig> {
        self.widgets.iter().find(|w| w.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut WidgetConfig> {
        self.widgets.iter_mut().find(|w| w.id == id)
    }
}

fn default_true() -> bool {
    true
}

fn default_version() -> u32 {
    CONFIG_VERSION
}

/// Reads and atomically writes [`WidgetsFile`] at a fixed path.
#[derive(Debug, Clone)]
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn in_dir(dir: &Path) -> Self {
        Self::new(dir.join(CONFIG_FILE_NAME))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Missing file means defaults; an unreadable one is moved aside first.
    pub fn load(&self) -> WidgetsFile {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return WidgetsFile::default(),
            Err(err) => {
                eprintln!(
                    "uplink-ui widgets: cannot read {}: {err}",
                    self.path.display()
                );
                return WidgetsFile::default();
            }
        };
        match serde_json::from_str::<WidgetsFile>(&text) {
            Ok(mut file) => {
                for widget in &mut file.widgets {
                    widget.geometry = widget.geometry.clamped();
                }
                file
            }
            Err(err) => {
                let aside = self.path.with_extension("json.bad");
                eprintln!(
                    "uplink-ui widgets: {} is not valid ({err}); moved to {} and reset",
                    self.path.display(),
                    aside.display()
                );
                let _ = fs::rename(&self.path, aside);
                WidgetsFile::default()
            }
        }
    }

    /// Writes to a sibling temp file then renames, so a crash mid-write never
    /// leaves a truncated config behind.
    pub fn save(&self, file: &WidgetsFile) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec_pretty(file).map_err(io::Error::other)?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &self.path)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::json;

    use super::*;

    /// Scratch dirs live under the workspace `target/` (repo rule).
    pub(crate) fn scratch_dir(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-scratch/uplink-ui-widgets")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(crate) fn sample_widget(id: &str, mode: WidgetMode) -> WidgetConfig {
        WidgetConfig {
            id: id.to_string(),
            kind: "summary".to_string(),
            mode,
            open: true,
            geometry: WidgetGeometry {
                x: Some(10.0),
                y: Some(20.0),
                width: 320.0,
                height: 120.0,
            },
            settings: json!({ "tiles": ["cpu", "memory"] }),
        }
    }

    #[test]
    fn config_round_trips_through_the_file() {
        let store = ConfigStore::in_dir(&scratch_dir("round-trip"));
        let file = WidgetsFile {
            version: CONFIG_VERSION,
            keep_open_when_main_closed: false,
            widgets: vec![
                sample_widget("a", WidgetMode::AlwaysOnTop),
                WidgetConfig {
                    open: false,
                    ..sample_widget("b", WidgetMode::OnDesktop)
                },
            ],
        };
        store.save(&file).unwrap();
        assert_eq!(store.load(), file);
    }

    #[test]
    fn missing_file_loads_defaults_with_keep_open_on() {
        let store = ConfigStore::in_dir(&scratch_dir("missing"));
        let file = store.load();
        assert!(file.keep_open_when_main_closed);
        assert!(file.widgets.is_empty());
    }

    #[test]
    fn missing_fields_take_defaults() {
        let file: WidgetsFile = serde_json::from_value(json!({
            "widgets": [{
                "id": "a",
                "kind": "summary",
                "mode": "window",
                "geometry": { "width": 200.0, "height": 100.0 }
            }]
        }))
        .unwrap();
        assert!(file.keep_open_when_main_closed);
        assert!(file.widgets[0].open);
        assert_eq!(file.widgets[0].geometry.x, None);
        assert_eq!(file.widgets[0].settings, Value::Null);
    }

    #[test]
    fn corrupt_file_is_moved_aside_and_reset() {
        let dir = scratch_dir("corrupt");
        let store = ConfigStore::in_dir(&dir);
        fs::write(store.path(), b"{ not json").unwrap();
        assert_eq!(store.load(), WidgetsFile::default());
        assert!(dir.join("widgets.json.bad").exists());
    }

    #[test]
    fn loaded_geometry_is_clamped_to_a_visible_size() {
        let store = ConfigStore::in_dir(&scratch_dir("clamp"));
        let mut widget = sample_widget("a", WidgetMode::Window);
        widget.geometry.width = 0.0;
        widget.geometry.height = -5.0;
        store
            .save(&WidgetsFile {
                widgets: vec![widget],
                ..WidgetsFile::default()
            })
            .unwrap();
        let geometry = store.load().widgets[0].geometry;
        assert_eq!(geometry.width, WidgetGeometry::MIN_WIDTH);
        assert_eq!(geometry.height, WidgetGeometry::MIN_HEIGHT);
    }

    #[test]
    fn modes_serialise_as_camel_case() {
        assert_eq!(
            serde_json::to_value(WidgetMode::AlwaysOnTop).unwrap(),
            json!("alwaysOnTop")
        );
        assert_eq!(
            serde_json::to_value(WidgetMode::OnDesktop).unwrap(),
            json!("onDesktop")
        );
    }
}
