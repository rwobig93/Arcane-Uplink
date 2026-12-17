//! Widget config model and its UI-local JSON persistence
//! (`<app config dir>/widgets.json`).
//!
//! The file is owned by the UI process only - the agent never sees it. Unknown
//! fields are ignored and missing ones take their defaults, so older and newer
//! builds can share one file. A file that cannot be parsed is moved aside to
//! `widgets.json.bad` and replaced by the defaults rather than failing startup.
//!
//! Versions: 1 had the `window`, `alwaysOnTop` and `onDesktop` modes; 2 adds the `dock` mode
//! and the per-widget `monitor`. A version 1 file loads unchanged and is written back as
//! version 2. A build older than version 2 cannot read the `dock` mode and resets a file that
//! uses it; this build loads a mode it does not know as `window` instead.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::hostlog::host_log;

pub const CONFIG_FILE_NAME: &str = "widgets.json";
pub const CONFIG_VERSION: u32 = 2;

/// How a widget window is layered against other windows.
///
/// `OnDesktop` (always below every application window) and `Dock` (spans the
/// top of a display and reserves that space) are served by the platform
/// [`super::desktop::DesktopLayer`]; where they are unavailable, widgets asking
/// for them run in `Window` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WidgetMode {
    Window,
    AlwaysOnTop,
    OnDesktop,
    Dock,
}

impl WidgetMode {
    pub const ALL: [WidgetMode; 4] = [
        WidgetMode::Window,
        WidgetMode::AlwaysOnTop,
        WidgetMode::OnDesktop,
        WidgetMode::Dock,
    ];
}

/// Reads a widget's mode, taking a mode written by a newer build as `Window`
/// so one unknown value never resets the whole file.
fn mode_or_window<'de, D>(deserializer: D) -> Result<WidgetMode, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or(WidgetMode::Window))
}

/// A per-widget minimum size, chosen by the widget type (it knows
/// how many tiles a kind renders) and carried across the host/UI
/// boundary as plain numbers on [`WidgetConfig`] - `kind` and `settings` stay
/// opaque to Rust, which never has to know *why* this widget needs 780px.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetMinSize {
    pub width: f64,
    pub height: f64,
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
    /// Absolute floor for every widget, regardless of kind - guards corrupt
    /// or hand-edited values. A per-widget minimum ([`WidgetMinSize`]) can
    /// only raise this floor, never lower it.
    pub const MIN_WIDTH: f64 = 80.0;
    pub const MIN_HEIGHT: f64 = 40.0;

    /// The floor actually enforced for one widget: the flat constants above,
    /// raised by its own per-kind minimum when it has one. `min_size` is
    /// `None` for widgets saved before this field existed, so legacy configs
    /// keep the flat floor rather than being silently bumped to a kind's
    /// current minimum (see `loaded_geometry_below_a_new_minimum_keeps_the_flat_floor`).
    pub fn effective_min(min_size: Option<WidgetMinSize>) -> (f64, f64) {
        let width = min_size
            .map(|m| m.width)
            .unwrap_or(Self::MIN_WIDTH)
            .max(Self::MIN_WIDTH);
        let height = min_size
            .map(|m| m.height)
            .unwrap_or(Self::MIN_HEIGHT)
            .max(Self::MIN_HEIGHT);
        (width, height)
    }

    pub fn sized(width: f64, height: f64, min_size: Option<WidgetMinSize>) -> Self {
        Self {
            x: None,
            y: None,
            width,
            height,
        }
        .clamped(min_size)
    }

    /// Never lets a corrupt or hand-edited size produce an invisible window,
    /// or one too small for its kind's tiles once `min_size` is set.
    pub fn clamped(mut self, min_size: Option<WidgetMinSize>) -> Self {
        let (min_width, min_height) = Self::effective_min(min_size);
        if !self.width.is_finite() || self.width < min_width {
            self.width = min_width;
        }
        if !self.height.is_finite() || self.height < min_height {
            self.height = min_height;
        }
        self.x = self.x.filter(|v| v.is_finite());
        self.y = self.y.filter(|v| v.is_finite());
        self
    }
}

/// One configured widget. `kind` and `settings` are opaque to Rust: the
/// widget type registry owns their meaning, so new widget types never need a Rust change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetConfig {
    pub id: String,
    pub kind: String,
    #[serde(deserialize_with = "mode_or_window")]
    pub mode: WidgetMode,
    /// `false` once the user closed the window; kept so its settings survive.
    #[serde(default = "default_true")]
    pub open: bool,
    pub geometry: WidgetGeometry,
    /// The kind's own minimum size, set once at creation from the widget
    /// registry's `minSize` (see [`WidgetMinSize`]). `None` for widgets
    /// saved before this field existed - they fall back to the flat floor.
    #[serde(default)]
    pub min_size: Option<WidgetMinSize>,
    #[serde(default)]
    pub settings: Value,
    /// Pointer input passes through the window to whatever is below it. The widget itself can
    /// no longer be right-clicked, so this is undone from the tray menu or the Widgets page.
    /// Left out of the file while off, so files without it stay byte-identical.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub click_through: bool,
    /// The display a docked widget spans, as the platform names it (see
    /// [`super::desktop::DisplayInfo::id`]); `None` means the primary display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor: Option<String>,
    /// Eased rings and scrolling charts; off snaps values. Left out of the file while on.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub smooth_animations: bool,
    /// A name the user gave the widget; `None` shows the default "Kind N" label.
    /// Left out of the file while unset, so files without it stay byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

fn is_true(value: &bool) -> bool {
    *value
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

    /// Brings a file from an older version to [`CONFIG_VERSION`]. Version 2 only added
    /// optional fields, so the widgets carry over as they are. A file from a newer build
    /// keeps its version.
    pub fn migrate(&mut self) {
        if self.version < CONFIG_VERSION {
            self.version = CONFIG_VERSION;
        }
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
                host_log!("widget: cannot read {}: {err}", self.path.display());
                return WidgetsFile::default();
            }
        };
        match serde_json::from_str::<WidgetsFile>(&text) {
            Ok(mut file) => {
                file.migrate();
                for widget in &mut file.widgets {
                    widget.geometry = widget.geometry.clamped(widget.min_size);
                }
                file
            }
            Err(err) => {
                let aside = self.path.with_extension("json.bad");
                host_log!(
                    "widget: {} is not valid ({err}); moved to {} and reset",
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
            .join("../../target/test-scratch/uplink-host-widgets")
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
            min_size: None,
            settings: json!({ "tiles": ["cpu", "memory"] }),
            click_through: false,
            monitor: None,
            smooth_animations: true,
            name: None,
        }
    }

    #[test]
    fn smooth_animations_default_on_and_are_written_only_while_off() {
        let old: WidgetConfig = serde_json::from_value(json!({
            "id": "w1", "kind": "summary", "mode": "window",
            "geometry": { "width": 320.0, "height": 120.0 }
        }))
        .unwrap();
        assert!(old.smooth_animations);
        let on = serde_json::to_value(sample_widget("w1", WidgetMode::Window)).unwrap();
        assert!(on.get("smoothAnimations").is_none());
        let off = WidgetConfig {
            smooth_animations: false,
            name: None,
            ..sample_widget("w1", WidgetMode::Window)
        };
        let value = serde_json::to_value(&off).unwrap();
        assert_eq!(value["smoothAnimations"], json!(false));
        let back: WidgetConfig = serde_json::from_value(value).unwrap();
        assert!(!back.smooth_animations);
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
    fn an_existing_file_gains_a_network_map_without_touching_the_older_widgets() {
        let store = ConfigStore::in_dir(&scratch_dir("network-map"));
        let existing = json!({
            "version": CONFIG_VERSION,
            "keepOpenWhenMainClosed": true,
            "widgets": [
                {
                    "id": "a",
                    "kind": "full",
                    "mode": "alwaysOnTop",
                    "geometry": { "width": 940.0, "height": 48.0 },
                    "settings": { "tiles": null }
                },
                {
                    "id": "b",
                    "kind": "per-core",
                    "mode": "window",
                    "geometry": { "width": 360.0, "height": 80.0 }
                }
            ]
        });
        fs::write(store.path(), serde_json::to_vec(&existing).unwrap()).unwrap();
        let mut file = store.load();
        assert_eq!(file.widgets.len(), 2);
        let before = file.widgets.clone();

        file.widgets.push(WidgetConfig {
            kind: "network-map".to_string(),
            geometry: WidgetGeometry::sized(360.0, 180.0, None),
            min_size: Some(WidgetMinSize {
                width: 200.0,
                height: 110.0,
            }),
            settings: Value::Null,
            ..sample_widget("c", WidgetMode::Window)
        });
        store.save(&file).unwrap();

        let loaded = store.load();
        assert_eq!(loaded.widgets[..2], before[..]);
        let map = &loaded.widgets[2];
        assert_eq!(map.kind, "network-map");
        assert_eq!(map.settings, Value::Null);
        assert_eq!(map.geometry.width, 360.0);
        assert_eq!(
            map.min_size.map(|m| (m.width, m.height)),
            Some((200.0, 110.0))
        );
    }

    #[test]
    fn settings_keep_fields_the_host_does_not_know() {
        let store = ConfigStore::in_dir(&scratch_dir("opaque-settings"));
        let settings = json!({
            "tiles": ["cpu-load", "memory"],
            "colors": { "memory": "#ff8800" },
            "fromANewerBuild": [1, 2]
        });
        let file = WidgetsFile {
            version: CONFIG_VERSION,
            keep_open_when_main_closed: true,
            widgets: vec![WidgetConfig {
                settings: settings.clone(),
                ..sample_widget("a", WidgetMode::Window)
            }],
        };
        store.save(&file).unwrap();
        assert_eq!(store.load().widgets[0].settings, settings);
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
        // A config entry written before `minSize` existed loads with `None` -
        // never a fabricated `0`, which would wrongly become a floor.
        assert_eq!(file.widgets[0].min_size, None);
        assert!(!file.widgets[0].click_through);
        assert_eq!(file.widgets[0].monitor, None);
        assert_eq!(file.widgets[0].name, None);
    }

    #[test]
    fn a_version_1_file_loads_unchanged_and_is_written_back_as_the_current_version() {
        let store = ConfigStore::in_dir(&scratch_dir("migrate-v1"));
        let v1 = json!({
            "version": 1,
            "keepOpenWhenMainClosed": true,
            "widgets": [{
                "id": "a",
                "kind": "full",
                "mode": "onDesktop",
                "open": true,
                "geometry": { "x": 5.0, "y": 6.0, "width": 940.0, "height": 48.0 },
                "clickThrough": true
            }]
        });
        fs::write(store.path(), serde_json::to_vec(&v1).unwrap()).unwrap();

        let file = store.load();
        assert_eq!(file.version, CONFIG_VERSION);
        let widget = &file.widgets[0];
        assert_eq!(widget.mode, WidgetMode::OnDesktop);
        assert_eq!(widget.monitor, None);
        assert!(widget.click_through);
        assert_eq!(widget.geometry.x, Some(5.0));

        store.save(&file).unwrap();
        let written: Value =
            serde_json::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
        assert_eq!(written["version"], json!(CONFIG_VERSION));
        assert!(written["widgets"][0].get("monitor").is_none());
    }

    #[test]
    fn a_newer_file_keeps_its_version_and_an_unknown_mode_runs_as_a_window() {
        let store = ConfigStore::in_dir(&scratch_dir("newer"));
        let newer = json!({
            "version": CONFIG_VERSION + 1,
            "widgets": [
                {
                    "id": "a",
                    "kind": "full",
                    "mode": "somewhereNew",
                    "geometry": { "width": 940.0, "height": 48.0 }
                },
                {
                    "id": "b",
                    "kind": "full",
                    "mode": "dock",
                    "geometry": { "width": 940.0, "height": 48.0 },
                    "monitor": "HDMI-1"
                }
            ]
        });
        fs::write(store.path(), serde_json::to_vec(&newer).unwrap()).unwrap();

        let file = store.load();
        assert_eq!(file.version, CONFIG_VERSION + 1);
        assert_eq!(file.widgets.len(), 2, "the file was not reset");
        assert_eq!(file.widgets[0].mode, WidgetMode::Window);
        assert_eq!(file.widgets[1].mode, WidgetMode::Dock);
        assert_eq!(file.widgets[1].monitor.as_deref(), Some("HDMI-1"));
        assert!(!store.path().with_extension("json.bad").exists());
    }

    #[test]
    fn a_docked_widget_round_trips_with_its_display() {
        let docked = WidgetConfig {
            monitor: Some(r"\\.\DISPLAY2".to_string()),
            ..sample_widget("a", WidgetMode::Dock)
        };
        let value = serde_json::to_value(&docked).unwrap();
        assert_eq!(value["mode"], json!("dock"));
        assert_eq!(value["monitor"], json!(r"\\.\DISPLAY2"));
        let back: WidgetConfig = serde_json::from_value(value).unwrap();
        assert_eq!(back, docked);
    }

    #[test]
    fn a_name_is_written_only_while_set_and_survives_a_round_trip() {
        let unnamed = serde_json::to_value(sample_widget("a", WidgetMode::Window)).unwrap();
        assert!(unnamed.get("name").is_none());

        let named = WidgetConfig {
            name: Some("Server rack".to_string()),
            ..sample_widget("a", WidgetMode::Window)
        };
        let value = serde_json::to_value(&named).unwrap();
        assert_eq!(value["name"], json!("Server rack"));
        let back: WidgetConfig = serde_json::from_value(value).unwrap();
        assert_eq!(back, named);
    }

    #[test]
    fn click_through_is_written_only_while_on_and_survives_a_round_trip() {
        let off = serde_json::to_value(sample_widget("a", WidgetMode::Window)).unwrap();
        assert!(off.get("clickThrough").is_none());

        let on = WidgetConfig {
            click_through: true,
            ..sample_widget("a", WidgetMode::Window)
        };
        let value = serde_json::to_value(&on).unwrap();
        assert_eq!(value["clickThrough"], json!(true));
        let back: WidgetConfig = serde_json::from_value(value).unwrap();
        assert_eq!(back, on);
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
    fn clamped_honours_a_per_widget_minimum_above_the_flat_constants() {
        let min_size = Some(WidgetMinSize {
            width: 780.0,
            height: 110.0,
        });
        // Below the per-widget minimum but above the flat constants - the
        // per-widget minimum wins.
        let geometry = WidgetGeometry {
            x: None,
            y: None,
            width: 200.0,
            height: 60.0,
        }
        .clamped(min_size);
        assert_eq!(geometry.width, 780.0);
        assert_eq!(geometry.height, 110.0);

        // Above the per-widget minimum stays untouched.
        let geometry = WidgetGeometry {
            x: None,
            y: None,
            width: 900.0,
            height: 200.0,
        }
        .clamped(min_size);
        assert_eq!(geometry.width, 900.0);
        assert_eq!(geometry.height, 200.0);
    }

    #[test]
    fn clamped_falls_back_to_the_flat_constants_without_a_per_widget_minimum() {
        let geometry = WidgetGeometry {
            x: None,
            y: None,
            width: 10.0,
            height: 5.0,
        }
        .clamped(None);
        assert_eq!(geometry.width, WidgetGeometry::MIN_WIDTH);
        assert_eq!(geometry.height, WidgetGeometry::MIN_HEIGHT);
    }

    #[test]
    fn a_per_widget_minimum_can_never_undercut_the_flat_floor() {
        // A corrupt or hand-edited `minSize` smaller than the flat constants
        // must not lower the absolute floor.
        let geometry = WidgetGeometry {
            x: None,
            y: None,
            width: 1.0,
            height: 1.0,
        }
        .clamped(Some(WidgetMinSize {
            width: 1.0,
            height: 1.0,
        }));
        assert_eq!(geometry.width, WidgetGeometry::MIN_WIDTH);
        assert_eq!(geometry.height, WidgetGeometry::MIN_HEIGHT);
    }

    #[test]
    fn a_widgets_file_in_the_current_format_loads_and_saves_unchanged() {
        const FIXTURE: &str = include_str!("fixtures/widgets.json");
        let dir = scratch_dir("fixture");
        let store = ConfigStore::in_dir(&dir);
        fs::write(store.path(), FIXTURE).unwrap();

        let file = store.load();
        assert_eq!(file.widgets.len(), 2);
        assert!(!file.keep_open_when_main_closed);
        assert_eq!(file.widgets[1].mode, WidgetMode::OnDesktop);
        assert_eq!(file.widgets[0].settings["chartScale"], "dynamic");

        store.save(&file).unwrap();
        assert_eq!(fs::read_to_string(store.path()).unwrap(), FIXTURE);
    }

    /// `widgets.json` exactly as the 0.1.0 and 0.5.0 releases wrote it.
    const RELEASED_V0_1_0: &str = include_str!("../testdata/released/widgets-v0.1.0.json");
    const RELEASED_V0_5_0: &str = include_str!("../testdata/released/widgets-v0.5.0.json");

    #[test]
    fn a_released_0_1_0_file_loads_and_round_trips_as_the_current_version() {
        let store = ConfigStore::in_dir(&scratch_dir("released-0.1.0"));
        fs::write(store.path(), RELEASED_V0_1_0).unwrap();

        let file = store.load();
        assert_eq!(file.version, CONFIG_VERSION);
        assert!(file.keep_open_when_main_closed);
        let widget = &file.widgets[0];
        assert_eq!(widget.id, "mx5cifmt0");
        assert_eq!(widget.mode, WidgetMode::AlwaysOnTop);
        assert!(!widget.open);
        assert_eq!(widget.geometry.x, Some(-1.0));
        assert_eq!(widget.min_size.map(|size| size.width), Some(572.0));
        assert_eq!(widget.settings["tiles"][5], "disk:");
        assert_eq!(widget.monitor, None);

        store.save(&file).unwrap();
        assert_eq!(store.load(), file);
    }

    #[test]
    fn a_released_0_5_0_file_loads_and_round_trips_unchanged() {
        let store = ConfigStore::in_dir(&scratch_dir("released-0.5.0"));
        fs::write(store.path(), RELEASED_V0_5_0).unwrap();

        let file = store.load();
        assert_eq!(file.version, CONFIG_VERSION);
        assert!(!file.keep_open_when_main_closed);
        assert_eq!(file.widgets.len(), 2);
        assert_eq!(file.widgets[0].mode, WidgetMode::Dock);
        assert_eq!(file.widgets[0].monitor.as_deref(), Some(r"\\.\DISPLAY1"));
        assert_eq!(file.widgets[1].min_size, None);
        assert!(file.widgets[1].click_through);

        store.save(&file).unwrap();
        let written: Value =
            serde_json::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
        let released: Value = serde_json::from_str(RELEASED_V0_5_0).unwrap();
        assert_eq!(written, released);
    }

    #[test]
    fn loading_a_newer_file_leaves_it_untouched() {
        let store = ConfigStore::in_dir(&scratch_dir("newer-untouched"));
        let newer = RELEASED_V0_5_0.replace(
            "\"version\": 2",
            &format!("\"version\": {}", CONFIG_VERSION + 1),
        );
        fs::write(store.path(), &newer).unwrap();

        let file = store.load();
        assert_eq!(file.version, CONFIG_VERSION + 1);
        assert_eq!(file.widgets.len(), 2);
        assert_eq!(fs::read_to_string(store.path()).unwrap(), newer);
        assert!(!store.path().with_extension("json.bad").exists());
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
        assert_eq!(
            serde_json::to_value(WidgetMode::Dock).unwrap(),
            json!("dock")
        );
    }
}
