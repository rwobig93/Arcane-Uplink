//! [`WidgetManager`]: the single owner of widget config, window lifecycle,
//! layering mode, visibility and the snapshot broadcast demand.
//!
//! Locking rule: the state mutex is never held while calling the window host
//! (window calls can synchronously dispatch window events that re-enter the
//! manager), so every operation plans under the lock, releases it, acts on
//! the host, then re-locks to record the outcome.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;
use tokio::sync::Notify;

use super::config::{
    ConfigStore, WidgetConfig, WidgetGeometry, WidgetMinSize, WidgetMode, WidgetsFile,
};
use super::desktop::ModeAvailability;
use super::feed::{SnapshotFeed, WidgetFeed};
use super::window_host::WidgetWindowHost;
use crate::hostlog::host_log;

/// Largest accepted per-widget `settings` JSON (tile lists etc.).
const MAX_SETTINGS_BYTES: usize = 16 * 1024;
const MAX_KIND_LEN: usize = 48;

/// The layer a widget actually runs in, which can differ from the one it
/// asked for (e.g. "on desktop" unavailable, or attaching failed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveMode {
    pub mode: WidgetMode,
    pub note: Option<String>,
}

/// Whether each layered mode can be used right now, as the window host reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerAvailability {
    pub desktop: ModeAvailability,
    pub always_on_top: ModeAvailability,
    pub dock: ModeAvailability,
}

impl LayerAvailability {
    fn of(host: &dyn WidgetWindowHost) -> Self {
        Self {
            desktop: host.desktop_availability(),
            always_on_top: host.always_on_top_availability(),
            dock: host.dock_availability(),
        }
    }

    /// The availability of `mode`; plain windows are always available.
    pub fn get(&self, mode: WidgetMode) -> Option<&ModeAvailability> {
        match mode {
            WidgetMode::OnDesktop => Some(&self.desktop),
            WidgetMode::AlwaysOnTop => Some(&self.always_on_top),
            WidgetMode::Dock => Some(&self.dock),
            WidgetMode::Window => None,
        }
    }
}

/// Falls back to `Window` (with the platform's reason) when the requested layer ("on
/// desktop", "always on top" or "dock") is not available.
pub fn resolve_mode(requested: WidgetMode, layers: &LayerAvailability) -> EffectiveMode {
    let layer = layers.get(requested);
    if let Some(layer) = layer.filter(|layer| !layer.available) {
        return EffectiveMode {
            mode: WidgetMode::Window,
            note: layer.reason.clone(),
        };
    }
    EffectiveMode {
        mode: requested,
        note: None,
    }
}

/// Longest widget name kept, in characters.
pub const WIDGET_NAME_MAX_CHARS: usize = 48;

/// One widget as the UI sees it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetView {
    pub id: String,
    pub kind: String,
    /// The mode the user chose.
    pub mode: WidgetMode,
    /// The mode in effect while open; `None` when closed.
    pub effective_mode: Option<WidgetMode>,
    /// Why `effective_mode` differs from `mode`.
    pub mode_note: Option<String>,
    pub open: bool,
    pub geometry: WidgetGeometry,
    pub settings: Value,
    /// Pointer input passes through the window.
    pub click_through: bool,
    /// The display a docked widget spans; `None` for the primary display.
    pub monitor: Option<String>,
    /// Rings and charts ease; off snaps them to their values.
    pub smooth_animations: bool,
    /// The user's name for the widget; `None` shows the default label.
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeInfo {
    pub mode: WidgetMode,
    pub available: bool,
    pub reason: Option<String>,
    /// Informational caveat shown even when `available` is `true`, e.g.
    /// "on desktop" behaving like a normal window on Wayland. Never an error.
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetsOverview {
    pub keep_open_when_main_closed: bool,
    /// Hidden from the tray menu ("Hide widgets").
    pub hidden: bool,
    pub widgets: Vec<WidgetView>,
    pub modes: Vec<ModeInfo>,
}

/// Arguments of `widgets_add`.
#[derive(Debug, Clone)]
pub struct NewWidget {
    pub kind: String,
    pub mode: WidgetMode,
    pub width: f64,
    pub height: f64,
    /// The kind's minimum size (the widget type's `minSize`). Stored on the created
    /// widget so the window host can enforce it
    /// per widget without knowing what `kind` means. `None` when the caller
    /// doesn't supply one - the widget then only gets the flat floor.
    pub min_size: Option<WidgetMinSize>,
    pub settings: Value,
}

struct ManagerState {
    file: WidgetsFile,
    effective: HashMap<String, EffectiveMode>,
    hidden_by_user: bool,
    hidden_with_main: bool,
    dirty: bool,
}

impl ManagerState {
    fn visible(&self) -> bool {
        !self.hidden_by_user && !self.hidden_with_main
    }

    fn view(&self, widget: &WidgetConfig) -> WidgetView {
        let effective = self.effective.get(&widget.id);
        WidgetView {
            id: widget.id.clone(),
            kind: widget.kind.clone(),
            mode: widget.mode,
            effective_mode: effective.map(|e| e.mode),
            mode_note: effective.and_then(|e| e.note.clone()),
            open: widget.open,
            geometry: widget.geometry,
            settings: widget.settings.clone(),
            click_through: widget.click_through,
            monitor: widget.monitor.clone(),
            smooth_animations: widget.smooth_animations,
            name: widget.name.clone(),
        }
    }

    fn view_of(&self, id: &str) -> Result<WidgetView, String> {
        self.file
            .get(id)
            .map(|w| self.view(w))
            .ok_or_else(|| unknown(id))
    }

    fn feed_demand(&self, reads_feed: fn(&str) -> bool) -> bool {
        self.visible()
            && self
                .effective
                .keys()
                .filter_map(|id| self.file.get(id))
                .any(|widget| reads_feed(&widget.kind))
    }
}

fn unknown(id: &str) -> String {
    format!("unknown widget '{id}'")
}

fn validate_kind(kind: &str) -> Result<(), String> {
    let ok = !kind.is_empty()
        && kind.len() <= MAX_KIND_LEN
        && kind
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(format!("invalid widget type '{kind}'"))
    }
}

fn validate_settings(settings: &Value) -> Result<(), String> {
    let size = serde_json::to_vec(settings).map(|v| v.len()).unwrap_or(0);
    if size > MAX_SETTINGS_BYTES {
        return Err(format!(
            "widget settings are too large ({size} bytes, max {MAX_SETTINGS_BYTES})"
        ));
    }
    Ok(())
}

/// Short, label-safe, unique-per-process ids (`[0-9a-z]`).
struct IdGenerator {
    counter: AtomicU32,
}

impl IdGenerator {
    fn next(&self, taken: impl Fn(&str) -> bool) -> String {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or_default();
        loop {
            let n = self.counter.fetch_add(1, Ordering::Relaxed);
            let id = format!("{}{}", to_base36(millis), to_base36(u128::from(n)));
            if !taken(&id) {
                return id;
            }
        }
    }
}

fn to_base36(mut value: u128) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(DIGITS[(value % 36) as usize]);
        value /= 36;
        if value == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

pub struct WidgetManager {
    state: Mutex<ManagerState>,
    store: ConfigStore,
    host: Arc<dyn WidgetWindowHost>,
    feed: Arc<dyn SnapshotFeed>,
    /// Whether a widget of this kind shows the feed.
    reads_feed: fn(&str) -> bool,
    ids: IdGenerator,
    save_requested: Notify,
}

impl WidgetManager {
    pub fn new(
        store: ConfigStore,
        host: Arc<dyn WidgetWindowHost>,
        feed: Arc<dyn SnapshotFeed>,
    ) -> Self {
        let file = store.load();
        Self {
            state: Mutex::new(ManagerState {
                file,
                effective: HashMap::new(),
                hidden_by_user: false,
                hidden_with_main: false,
                dirty: false,
            }),
            store,
            host,
            feed,
            reads_feed: |_| true,
            ids: IdGenerator {
                counter: AtomicU32::new(0),
            },
            save_requested: Notify::new(),
        }
    }

    /// Runs the feed only while a widget whose kind `reads_feed` accepts is open.
    pub fn feed_only_for(mut self, reads_feed: fn(&str) -> bool) -> Self {
        self.reads_feed = reads_feed;
        self
    }

    fn lock(&self) -> MutexGuard<'_, ManagerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes `widgets.json`. A failure is logged and returned so the caller can tell the
    /// user the change will not survive a restart.
    fn save(&self, state: &mut ManagerState) -> Result<(), String> {
        match self.store.save(&state.file) {
            Ok(()) => {
                state.dirty = false;
                Ok(())
            }
            Err(err) => {
                let path = self.store.path().display();
                host_log!("widget: saving {path} failed: {err}");
                Err(format!("could not save the widget settings ({err})"))
            }
        }
    }

    /// Re-evaluates broadcast demand and tells the main window.
    fn changed(&self) {
        let demand = self.lock().feed_demand(self.reads_feed);
        self.feed.set_active(demand);
        self.host.announce_changed();
    }

    /// Creates the window, applies the requested layer, then shows it.
    fn open_window(&self, widget: &WidgetConfig, visible: bool) -> Result<EffectiveMode, String> {
        self.host.open(widget)?;
        let effective = self.apply_layer(&widget.id, WidgetMode::Window, widget.mode);
        if visible {
            self.host.set_visible(&widget.id, true);
        }
        Ok(effective)
    }

    fn apply_layer(&self, id: &str, from: WidgetMode, requested: WidgetMode) -> EffectiveMode {
        let resolved = resolve_mode(requested, &LayerAvailability::of(self.host.as_ref()));
        if resolved.mode == from {
            return resolved;
        }
        match self.host.set_layer(id, from, resolved.mode) {
            Ok(()) => resolved,
            Err(reason) => EffectiveMode {
                mode: WidgetMode::Window,
                note: Some(reason),
            },
        }
    }

    /// Opens every widget that was open at last exit.
    pub fn restore(&self) {
        let (to_open, visible) = {
            let state = self.lock();
            let open: Vec<WidgetConfig> = state
                .file
                .widgets
                .iter()
                .filter(|w| w.open)
                .cloned()
                .collect();
            (open, state.visible())
        };
        for widget in to_open {
            match self.open_window(&widget, visible) {
                Ok(effective) => {
                    self.lock().effective.insert(widget.id.clone(), effective);
                }
                Err(err) => {
                    host_log!("widget: restoring widget '{}' failed: {err}", widget.id);
                }
            }
        }
        self.changed();
    }

    pub fn overview(&self) -> WidgetsOverview {
        let layers = LayerAvailability::of(self.host.as_ref());
        let state = self.lock();
        WidgetsOverview {
            keep_open_when_main_closed: state.file.keep_open_when_main_closed,
            hidden: state.hidden_by_user,
            widgets: state.file.widgets.iter().map(|w| state.view(w)).collect(),
            modes: WidgetMode::ALL
                .iter()
                .map(|&mode| match layers.get(mode) {
                    Some(layer) => ModeInfo {
                        mode,
                        available: layer.available,
                        reason: layer.reason.clone(),
                        note: layer.note.clone(),
                    },
                    None => ModeInfo {
                        mode,
                        available: true,
                        reason: None,
                        note: None,
                    },
                })
                .collect(),
        }
    }

    pub fn view(&self, id: &str) -> Result<WidgetView, String> {
        self.lock().view_of(id)
    }

    pub fn feed_replay(&self) -> Vec<WidgetFeed> {
        self.feed.replay()
    }

    pub fn add(&self, new: NewWidget) -> Result<WidgetView, String> {
        validate_kind(&new.kind)?;
        validate_settings(&new.settings)?;
        let (widget, visible, saved) = {
            let mut state = self.lock();
            let id = self.ids.next(|id| state.file.get(id).is_some());
            let widget = WidgetConfig {
                id,
                kind: new.kind,
                mode: new.mode,
                open: true,
                geometry: WidgetGeometry::sized(new.width, new.height, new.min_size),
                min_size: new.min_size,
                settings: new.settings,
                click_through: false,
                monitor: None,
                smooth_animations: true,
                name: None,
            };
            state.file.widgets.push(widget.clone());
            let saved = self.save(&mut state);
            (widget, state.visible(), saved)
        };
        let opened = self.open_window(&widget, visible);
        let view = {
            let mut state = self.lock();
            match opened {
                Ok(effective) => {
                    state.effective.insert(widget.id.clone(), effective);
                }
                Err(err) => {
                    // Keep the config (the user can retry "Open"), but record it closed.
                    if let Some(w) = state.file.get_mut(&widget.id) {
                        w.open = false;
                    }
                    let _ = self.save(&mut state);
                    drop(state);
                    self.changed();
                    return Err(format!("could not open the widget window: {err}"));
                }
            }
            state.view_of(&widget.id)?
        };
        self.changed();
        saved.map(|()| view)
    }

    /// Removes the widget and closes its window. When `widgets.json` cannot be written the
    /// widget and its window stay, so what is on screen matches what a restart brings back.
    pub fn remove(&self, id: &str) -> Result<(), String> {
        let current = {
            let mut state = self.lock();
            let index = state
                .file
                .widgets
                .iter()
                .position(|w| w.id == id)
                .ok_or_else(|| unknown(id))?;
            let widget = state.file.widgets.remove(index);
            if let Err(err) = self.save(&mut state) {
                state.file.widgets.insert(index, widget);
                host_log!("widget: remove of '{id}' refused: {err}");
                return Err(err);
            }
            host_log!("widget: '{id}' removed from the saved settings");
            state.effective.remove(id)
        };
        match current {
            Some(effective) => {
                host_log!("widget: close of window 'widget-{id}' requested");
                self.host.destroy(id, effective.mode);
            }
            None => host_log!("widget: '{id}' had no open window to close"),
        }
        self.changed();
        Ok(())
    }

    pub fn set_open(&self, id: &str, open: bool) -> Result<WidgetView, String> {
        let (widget, current, visible, saved) = {
            let mut state = self.lock();
            let widget = state.file.get_mut(id).ok_or_else(|| unknown(id))?;
            widget.open = open;
            let widget = widget.clone();
            let saved = self.save(&mut state);
            (
                widget,
                state.effective.get(id).cloned(),
                state.visible(),
                saved,
            )
        };
        match (open, current) {
            (true, None) => {
                let effective = self.open_window(&widget, visible);
                let mut state = self.lock();
                match effective {
                    Ok(effective) => {
                        state.effective.insert(id.to_string(), effective);
                    }
                    Err(err) => {
                        if let Some(w) = state.file.get_mut(id) {
                            w.open = false;
                        }
                        let _ = self.save(&mut state);
                        drop(state);
                        self.changed();
                        return Err(format!("could not open the widget window: {err}"));
                    }
                }
            }
            (false, Some(effective)) => {
                self.lock().effective.remove(id);
                self.host.destroy(id, effective.mode);
            }
            _ => {}
        }
        self.changed();
        saved?;
        self.view(id)
    }

    /// Switches layering at runtime without re-creating the window.
    pub fn set_mode(&self, id: &str, mode: WidgetMode) -> Result<WidgetView, String> {
        let (current, saved) = {
            let mut state = self.lock();
            let widget = state.file.get_mut(id).ok_or_else(|| unknown(id))?;
            widget.mode = mode;
            let saved = self.save(&mut state);
            (state.effective.get(id).cloned(), saved)
        };
        if let Some(current) = current {
            let effective = self.apply_layer(id, current.mode, mode);
            self.lock().effective.insert(id.to_string(), effective);
        }
        let view = self.view(id)?;
        self.host.push_config(&view);
        self.changed();
        saved.map(|()| view)
    }

    /// Replaces the widget's type-specific settings (e.g. the tile list)
    /// and pushes them to its window.
    pub fn set_settings(&self, id: &str, settings: Value) -> Result<WidgetView, String> {
        validate_settings(&settings)?;
        let (view, saved) = {
            let mut state = self.lock();
            state.file.get_mut(id).ok_or_else(|| unknown(id))?.settings = settings;
            let saved = self.save(&mut state);
            (state.view_of(id)?, saved)
        };
        self.host.push_config(&view);
        self.changed();
        saved.map(|()| view)
    }

    /// Turns click-through on or off for one widget and pushes it to its window.
    pub fn set_click_through(&self, id: &str, enabled: bool) -> Result<WidgetView, String> {
        let (view, saved) = {
            let mut state = self.lock();
            let widget = state.file.get_mut(id).ok_or_else(|| unknown(id))?;
            if widget.click_through == enabled {
                return state.view_of(id);
            }
            widget.click_through = enabled;
            let saved = self.save(&mut state);
            (state.view_of(id)?, saved)
        };
        self.host.push_config(&view);
        self.changed();
        saved.map(|()| view)
    }

    /// Turns eased animation on or off for one widget and pushes it to its window.
    pub fn set_smooth_animations(&self, id: &str, enabled: bool) -> Result<WidgetView, String> {
        let (view, saved) = {
            let mut state = self.lock();
            let widget = state.file.get_mut(id).ok_or_else(|| unknown(id))?;
            if widget.smooth_animations == enabled {
                return state.view_of(id);
            }
            widget.smooth_animations = enabled;
            let saved = self.save(&mut state);
            (state.view_of(id)?, saved)
        };
        self.host.push_config(&view);
        self.changed();
        saved.map(|()| view)
    }

    /// Chooses the display a docked widget spans (`None` for the primary display) and pushes
    /// it to its window, which docks there again when it is docked.
    pub fn set_monitor(&self, id: &str, monitor: Option<String>) -> Result<WidgetView, String> {
        let (view, saved) = {
            let mut state = self.lock();
            let widget = state.file.get_mut(id).ok_or_else(|| unknown(id))?;
            if widget.monitor == monitor {
                return state.view_of(id);
            }
            widget.monitor = monitor;
            let saved = self.save(&mut state);
            (state.view_of(id)?, saved)
        };
        self.host.push_config(&view);
        self.changed();
        saved.map(|()| view)
    }

    /// Names the widget. The name is trimmed and capped at [`WIDGET_NAME_MAX_CHARS`]; a
    /// blank name clears it back to the default label.
    pub fn set_name(&self, id: &str, name: Option<String>) -> Result<WidgetView, String> {
        let name = name
            .map(|n| {
                n.trim()
                    .chars()
                    .take(WIDGET_NAME_MAX_CHARS)
                    .collect::<String>()
            })
            .map(|n| n.trim_end().to_string())
            .filter(|n| !n.is_empty());
        let (view, saved) = {
            let mut state = self.lock();
            let widget = state.file.get_mut(id).ok_or_else(|| unknown(id))?;
            if widget.name == name {
                return state.view_of(id);
            }
            widget.name = name;
            let saved = self.save(&mut state);
            (state.view_of(id)?, saved)
        };
        self.host.push_config(&view);
        self.changed();
        saved.map(|()| view)
    }

    /// Makes every click-through widget interactive again; the way back for windows that no
    /// longer take a right-click. Returns how many widgets changed.
    pub fn clear_click_through(&self) -> usize {
        let views = {
            let mut state = self.lock();
            let mut ids = Vec::new();
            for widget in state.file.widgets.iter_mut().filter(|w| w.click_through) {
                widget.click_through = false;
                ids.push(widget.id.clone());
            }
            if ids.is_empty() {
                return 0;
            }
            let _ = self.save(&mut state);
            ids.iter()
                .filter_map(|id| state.view_of(id).ok())
                .collect::<Vec<_>>()
        };
        for view in &views {
            self.host.push_config(view);
        }
        self.changed();
        views.len()
    }

    /// Whether any widget, open or closed, is click-through.
    pub fn any_click_through(&self) -> bool {
        self.lock().file.widgets.iter().any(|w| w.click_through)
    }

    /// Updates a widget's own minimum size after creation (e.g. the UI
    /// recomputed it because the widget's configured tile count grew past
    /// the assumption its `minSize` was created from).
    /// Persists the new floor (so a later `open()` uses it too), re-clamps
    /// the widget's current geometry against it, and - only when the widget
    /// is currently open - pushes it live via
    /// [`super::window_host::WidgetWindowHost::set_min_size`]. `settings` stays
    /// untouched and opaque; only the plain numeric floor changes.
    pub fn set_min_size(&self, id: &str, min_size: WidgetMinSize) -> Result<WidgetView, String> {
        let (view, is_open, saved) = {
            let mut state = self.lock();
            let widget = state.file.get_mut(id).ok_or_else(|| unknown(id))?;
            widget.min_size = Some(min_size);
            widget.geometry = widget.geometry.clamped(Some(min_size));
            let saved = self.save(&mut state);
            let is_open = state.effective.contains_key(id);
            (state.view_of(id)?, is_open, saved)
        };
        if is_open {
            self.host.set_min_size(id, min_size);
        }
        saved.map(|()| view)
    }

    pub fn set_keep_open(&self, enabled: bool) {
        {
            let mut state = self.lock();
            state.file.keep_open_when_main_closed = enabled;
            let _ = self.save(&mut state);
        }
        self.changed();
    }

    /// The host could not complete a layer change after reporting success (it ran
    /// asynchronously): the window is in plain `Window` layering, so report that mode.
    pub fn layer_failed(&self, id: &str, reason: &str) {
        {
            let mut state = self.lock();
            let Some(effective) = state.effective.get_mut(id) else {
                return;
            };
            effective.mode = WidgetMode::Window;
            effective.note = Some(reason.to_owned());
        }
        if let Ok(view) = self.view(id) {
            self.host.push_config(&view);
        }
        self.changed();
    }

    /// The user closed a widget window itself: remember it as closed (its
    /// config stays and can be reopened from the Widgets page).
    pub fn on_user_closed(&self, id: &str) {
        {
            let mut state = self.lock();
            state.effective.remove(id);
            match state.file.get_mut(id) {
                Some(widget) => widget.open = false,
                None => return,
            }
            let _ = self.save(&mut state);
        }
        self.changed();
    }

    pub fn record_position(&self, id: &str, x: f64, y: f64) {
        self.record(id, |g| {
            g.x = Some(x);
            g.y = Some(y);
        });
    }

    pub fn record_size(&self, id: &str, width: f64, height: f64) {
        self.record(id, |g| {
            g.width = width;
            g.height = height;
        });
    }

    /// Geometry changes stream in during drags, so they are saved debounced
    /// (see [`Self::save_requested`]) rather than per event.
    fn record(&self, id: &str, update: impl FnOnce(&mut WidgetGeometry)) {
        let mut state = self.lock();
        let Some(widget) = state.file.get_mut(id) else {
            return;
        };
        let before = widget.geometry;
        update(&mut widget.geometry);
        widget.geometry = widget.geometry.clamped(widget.min_size);
        if widget.geometry != before {
            state.dirty = true;
            self.save_requested.notify_one();
        }
    }

    /// Signalled when geometry is dirty; the setup task waits on it, pauses
    /// briefly, then calls [`Self::flush`].
    pub fn save_requested(&self) -> &Notify {
        &self.save_requested
    }

    /// Writes pending geometry changes (also called on quit).
    pub fn flush(&self) {
        let mut state = self.lock();
        if state.dirty {
            let _ = self.save(&mut state);
        }
    }

    fn apply_visibility(&self) {
        let (ids, visible) = {
            let state = self.lock();
            let ids: Vec<String> = state.effective.keys().cloned().collect();
            (ids, state.visible())
        };
        for id in ids {
            self.host.set_visible(&id, visible);
        }
        self.changed();
    }

    /// The main window went to the tray. Widgets follow it only when "keep
    /// widgets open" is off.
    pub fn main_hidden(&self) {
        {
            let mut state = self.lock();
            if state.file.keep_open_when_main_closed || state.hidden_with_main {
                return;
            }
            state.hidden_with_main = true;
        }
        self.apply_visibility();
    }

    pub fn main_shown(&self) {
        {
            let mut state = self.lock();
            if !state.hidden_with_main {
                return;
            }
            state.hidden_with_main = false;
        }
        self.apply_visibility();
    }

    /// Tray "Hide widgets" / "Show widgets". Returns `true` when now hidden.
    pub fn toggle_hidden(&self) -> bool {
        let hidden = {
            let mut state = self.lock();
            state.hidden_by_user = !state.hidden_by_user;
            state.hidden_by_user
        };
        self.apply_visibility();
        hidden
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use serde_json::json;

    use super::super::config::tests::{sample_widget, scratch_dir};
    use super::*;

    #[derive(Default)]
    struct FakeHost {
        desktop_available: bool,
        always_on_top_blocked: bool,
        dock_available: bool,
        /// When set, `desktop_availability` reports available-with-note
        /// (Wayland-style, see `desktop_linux.rs` `WAYLAND_NOTE`) instead of
        /// plain available/unavailable.
        desktop_note: Option<&'static str>,
        fail_attach: bool,
        fail_open: bool,
        log: Mutex<Vec<String>>,
    }

    impl FakeHost {
        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }

        fn push(&self, entry: String) {
            self.log.lock().unwrap().push(entry);
        }
    }

    impl WidgetWindowHost for FakeHost {
        fn always_on_top_availability(&self) -> ModeAvailability {
            if self.always_on_top_blocked {
                ModeAvailability::unavailable("no stacking here")
            } else {
                ModeAvailability::available()
            }
        }

        fn dock_availability(&self) -> ModeAvailability {
            if self.dock_available {
                ModeAvailability::available()
            } else {
                ModeAvailability::unavailable("no docking here")
            }
        }

        fn desktop_availability(&self) -> ModeAvailability {
            if let Some(note) = self.desktop_note {
                ModeAvailability::available_with_note(note)
            } else if self.desktop_available {
                ModeAvailability::available()
            } else {
                ModeAvailability::unavailable("not here")
            }
        }

        fn open(&self, widget: &WidgetConfig) -> Result<(), String> {
            if self.fail_open {
                return Err("boom".into());
            }
            self.push(format!("open:{}", widget.id));
            Ok(())
        }

        fn destroy(&self, id: &str, current: WidgetMode) {
            self.push(format!("destroy:{id}:{current:?}"));
        }

        fn set_visible(&self, id: &str, visible: bool) {
            self.push(format!("visible:{id}:{visible}"));
        }

        fn set_layer(&self, id: &str, from: WidgetMode, to: WidgetMode) -> Result<(), String> {
            if to == WidgetMode::OnDesktop && self.fail_attach {
                return Err("attach failed".into());
            }
            self.push(format!("layer:{id}:{from:?}->{to:?}"));
            Ok(())
        }

        fn push_config(&self, view: &WidgetView) {
            self.push(format!("config:{}", view.id));
        }

        fn set_min_size(&self, id: &str, min_size: WidgetMinSize) {
            self.push(format!(
                "min-size:{id}:{}x{}",
                min_size.width, min_size.height
            ));
        }

        fn announce_changed(&self) {}
    }

    #[derive(Default)]
    struct FakeFeed {
        active: AtomicBool,
    }

    impl SnapshotFeed for FakeFeed {
        fn set_active(&self, active: bool) {
            self.active.store(active, Ordering::Relaxed);
        }

        fn replay(&self) -> Vec<WidgetFeed> {
            Vec::new()
        }
    }

    struct Harness {
        manager: WidgetManager,
        host: Arc<FakeHost>,
        feed: Arc<FakeFeed>,
        store: ConfigStore,
    }

    fn harness(name: &str, host: FakeHost, file: Option<WidgetsFile>) -> Harness {
        let store = ConfigStore::in_dir(&scratch_dir(name));
        if let Some(file) = file {
            store.save(&file).unwrap();
        }
        let host = Arc::new(host);
        let feed = Arc::new(FakeFeed::default());
        let manager = WidgetManager::new(store.clone(), host.clone(), feed.clone());
        Harness {
            manager,
            host,
            feed,
            store,
        }
    }

    fn new_widget(mode: WidgetMode) -> NewWidget {
        NewWidget {
            kind: "summary".into(),
            mode,
            width: 300.0,
            height: 120.0,
            min_size: None,
            settings: json!({}),
        }
    }

    #[test]
    fn restore_opens_only_widgets_that_were_open() {
        let file = WidgetsFile {
            widgets: vec![
                sample_widget("a", WidgetMode::AlwaysOnTop),
                WidgetConfig {
                    open: false,
                    ..sample_widget("b", WidgetMode::Window)
                },
            ],
            ..WidgetsFile::default()
        };
        let h = harness("restore", FakeHost::default(), Some(file));
        h.manager.restore();
        assert_eq!(
            h.host.log(),
            vec!["open:a", "layer:a:Window->AlwaysOnTop", "visible:a:true"]
        );
        assert!(h.feed.active.load(Ordering::Relaxed));
        let overview = h.manager.overview();
        assert_eq!(
            overview.widgets[0].effective_mode,
            Some(WidgetMode::AlwaysOnTop)
        );
        assert_eq!(overview.widgets[1].effective_mode, None);
    }

    #[test]
    fn added_widgets_persist_and_survive_a_restart() {
        let h = harness("persist", FakeHost::default(), None);
        let view = h.manager.add(new_widget(WidgetMode::AlwaysOnTop)).unwrap();
        h.manager.record_position(&view.id, 42.0, 24.0);
        h.manager.flush();

        let reloaded = h.store.load();
        let saved = reloaded.get(&view.id).unwrap();
        assert_eq!(saved.mode, WidgetMode::AlwaysOnTop);
        assert_eq!(
            (saved.geometry.x, saved.geometry.y),
            (Some(42.0), Some(24.0))
        );

        let restarted = WidgetManager::new(
            h.store.clone(),
            Arc::new(FakeHost::default()),
            Arc::new(FakeFeed::default()),
        );
        restarted.restore();
        assert_eq!(
            restarted.view(&view.id).unwrap().effective_mode,
            Some(WidgetMode::AlwaysOnTop)
        );
    }

    #[test]
    fn a_widgets_own_minimum_is_persisted_and_resists_shrinking_below_it() {
        let h = harness("min-size", FakeHost::default(), None);
        let request = NewWidget {
            min_size: Some(WidgetMinSize {
                width: 780.0,
                height: 110.0,
            }),
            ..new_widget(WidgetMode::Window)
        };
        let view = h.manager.add(request).unwrap();

        let saved = h.store.load();
        assert_eq!(
            saved.get(&view.id).unwrap().min_size,
            Some(WidgetMinSize {
                width: 780.0,
                height: 110.0
            })
        );

        // A resize below the kind's own minimum is clamped back up, not down
        // to the flat `MIN_WIDTH`/`MIN_HEIGHT`. Checked against the manager's
        // own in-memory view (not a `store.load()` round trip) - `load()`
        // re-applies `min_size` independently, which would mask a broken
        // clamp inside `record()` itself.
        h.manager.record_size(&view.id, 100.0, 50.0);
        let geometry = h.manager.view(&view.id).unwrap().geometry;
        assert_eq!(geometry.width, 780.0);
        assert_eq!(geometry.height, 110.0);

        h.manager.flush();
        let resized = h.store.load();
        let geometry = resized.get(&view.id).unwrap().geometry;
        assert_eq!(geometry.width, 780.0);
        assert_eq!(geometry.height, 110.0);
    }

    #[test]
    fn set_min_size_persists_and_reclamps_geometry_currently_below_it() {
        let h = harness("set-min-size", FakeHost::default(), None);
        let view = h.manager.add(new_widget(WidgetMode::Window)).unwrap();
        assert_eq!(view.geometry.width, 300.0);

        let updated = h
            .manager
            .set_min_size(
                &view.id,
                WidgetMinSize {
                    width: 780.0,
                    height: 110.0,
                },
            )
            .unwrap();
        // The current geometry's width (300) was below the new floor (780) -
        // re-clamped up immediately, not just recorded for next time. Height
        // (120) was already above the new floor (110) and is left alone -
        // `clamped` only ever raises a dimension, never lowers it.
        assert_eq!(updated.geometry.width, 780.0);
        assert_eq!(updated.geometry.height, 120.0);

        // Persisted without needing `flush()` - unlike drag geometry, this is
        // not debounced.
        let saved = h.store.load();
        let saved_widget = saved.get(&view.id).unwrap();
        assert_eq!(
            saved_widget.min_size,
            Some(WidgetMinSize {
                width: 780.0,
                height: 110.0
            })
        );
        assert_eq!(saved_widget.geometry.width, 780.0);
    }

    #[test]
    fn set_min_size_pushes_live_to_an_open_window_but_not_a_closed_one() {
        let h = harness("set-min-size-live", FakeHost::default(), None);
        let view = h.manager.add(new_widget(WidgetMode::Window)).unwrap();

        h.manager
            .set_min_size(
                &view.id,
                WidgetMinSize {
                    width: 400.0,
                    height: 90.0,
                },
            )
            .unwrap();
        assert!(h
            .host
            .log()
            .contains(&format!("min-size:{}:400x90", view.id)));

        h.manager.set_open(&view.id, false).unwrap();
        let before = h.host.log().len();
        h.manager
            .set_min_size(
                &view.id,
                WidgetMinSize {
                    width: 500.0,
                    height: 90.0,
                },
            )
            .unwrap();
        // Persisted (a later reopen picks it up), but no live push - the
        // window is not open.
        assert_eq!(h.host.log().len(), before);
        assert_eq!(
            h.store.load().get(&view.id).unwrap().min_size,
            Some(WidgetMinSize {
                width: 500.0,
                height: 90.0
            })
        );
    }

    #[test]
    fn set_min_size_on_an_unknown_widget_is_refused() {
        let h = harness("set-min-size-unknown", FakeHost::default(), None);
        assert!(h
            .manager
            .set_min_size(
                "missing",
                WidgetMinSize {
                    width: 100.0,
                    height: 100.0
                }
            )
            .is_err());
    }

    #[test]
    fn click_through_persists_reaches_the_window_and_is_cleared_in_one_step() {
        let h = harness("click-through", FakeHost::default(), None);
        let a = h.manager.add(new_widget(WidgetMode::Window)).unwrap();
        let b = h.manager.add(new_widget(WidgetMode::AlwaysOnTop)).unwrap();
        assert!(!a.click_through);
        assert!(!h.manager.any_click_through());

        let pushes = |id: &str| {
            h.host
                .log()
                .iter()
                .filter(|e| **e == format!("config:{id}"))
                .count()
        };
        assert!(
            h.manager
                .set_click_through(&a.id, true)
                .unwrap()
                .click_through
        );
        assert_eq!(pushes(&a.id), 1);
        // Setting the same value again neither saves nor pushes.
        h.manager.set_click_through(&a.id, true).unwrap();
        assert_eq!(pushes(&a.id), 1);
        h.manager.set_click_through(&b.id, true).unwrap();
        assert!(h.manager.any_click_through());
        assert!(h.store.load().get(&a.id).unwrap().click_through);

        let restarted = WidgetManager::new(
            h.store.clone(),
            Arc::new(FakeHost::default()),
            Arc::new(FakeFeed::default()),
        );
        restarted.restore();
        assert!(restarted.view(&a.id).unwrap().click_through);

        assert_eq!(h.manager.clear_click_through(), 2);
        assert_eq!(pushes(&a.id), 2);
        assert!(!h.manager.any_click_through());
        assert!(h.store.load().widgets.iter().all(|w| !w.click_through));
        assert_eq!(h.manager.clear_click_through(), 0);
        assert!(h.manager.set_click_through("missing", true).is_err());
    }

    #[test]
    fn smooth_animations_persist_and_reach_the_window() {
        let h = harness("smooth-animations", FakeHost::default(), None);
        let a = h.manager.add(new_widget(WidgetMode::Window)).unwrap();
        assert!(a.smooth_animations);

        let pushes = || {
            h.host
                .log()
                .iter()
                .filter(|e| **e == format!("config:{}", a.id))
                .count()
        };
        assert!(
            h.manager
                .set_smooth_animations(&a.id, true)
                .unwrap()
                .smooth_animations
        );
        assert_eq!(pushes(), 0);
        assert!(
            !h.manager
                .set_smooth_animations(&a.id, false)
                .unwrap()
                .smooth_animations
        );
        assert_eq!(pushes(), 1);
        assert!(!h.store.load().get(&a.id).unwrap().smooth_animations);

        let restarted = WidgetManager::new(
            h.store.clone(),
            Arc::new(FakeHost::default()),
            Arc::new(FakeFeed::default()),
        );
        restarted.restore();
        assert!(!restarted.view(&a.id).unwrap().smooth_animations);
        assert!(h.manager.set_smooth_animations("missing", true).is_err());
    }

    #[test]
    fn geometry_is_only_saved_on_flush() {
        let h = harness("debounce", FakeHost::default(), None);
        let view = h.manager.add(new_widget(WidgetMode::Window)).unwrap();
        h.manager.record_size(&view.id, 500.0, 200.0);
        assert_eq!(h.store.load().get(&view.id).unwrap().geometry.width, 300.0);
        h.manager.flush();
        assert_eq!(h.store.load().get(&view.id).unwrap().geometry.width, 500.0);
    }

    #[test]
    fn on_desktop_falls_back_to_window_when_unavailable() {
        let h = harness("desktop-unavailable", FakeHost::default(), None);
        let view = h.manager.add(new_widget(WidgetMode::OnDesktop)).unwrap();
        assert_eq!(view.mode, WidgetMode::OnDesktop);
        assert_eq!(view.effective_mode, Some(WidgetMode::Window));
        assert_eq!(view.mode_note.as_deref(), Some("not here"));
        assert!(!h.host.log().iter().any(|e| e.starts_with("layer:")));
    }

    #[test]
    fn overview_carries_the_wayland_style_note_for_an_available_mode() {
        let host = FakeHost {
            desktop_note: Some("On desktop behaves like a normal window on Wayland"),
            ..FakeHost::default()
        };
        let h = harness("desktop-note", host, None);
        let overview = h.manager.overview();
        let on_desktop = overview
            .modes
            .iter()
            .find(|m| m.mode == WidgetMode::OnDesktop)
            .unwrap();
        assert!(
            on_desktop.available,
            "a note must not mark the mode unavailable"
        );
        assert!(on_desktop.reason.is_none(), "a note is not an error reason");
        assert_eq!(
            on_desktop.note.as_deref(),
            Some("On desktop behaves like a normal window on Wayland")
        );
    }

    #[test]
    fn dock_falls_back_to_window_when_unavailable() {
        let h = harness("dock-unavailable", FakeHost::default(), None);
        let view = h.manager.add(new_widget(WidgetMode::Dock)).unwrap();
        assert_eq!(view.mode, WidgetMode::Dock);
        assert_eq!(view.effective_mode, Some(WidgetMode::Window));
        assert_eq!(view.mode_note.as_deref(), Some("no docking here"));
        let overview = h.manager.overview();
        let dock = overview
            .modes
            .iter()
            .find(|m| m.mode == WidgetMode::Dock)
            .unwrap();
        assert!(!dock.available);
        assert_eq!(dock.reason.as_deref(), Some("no docking here"));
    }

    #[test]
    fn a_docked_widget_moves_to_another_display_through_its_config() {
        let host = FakeHost {
            dock_available: true,
            ..FakeHost::default()
        };
        let h = harness("dock-monitor", host, None);
        let view = h.manager.add(new_widget(WidgetMode::Dock)).unwrap();
        assert_eq!(view.effective_mode, Some(WidgetMode::Dock));
        assert_eq!(view.monitor, None);
        let layer = format!("layer:{}:Window->Dock", view.id);
        assert!(h.host.log().contains(&layer));

        let pushes = || {
            h.host
                .log()
                .iter()
                .filter(|e| **e == format!("config:{}", view.id))
                .count()
        };
        let moved = h
            .manager
            .set_monitor(&view.id, Some("HDMI-1".to_string()))
            .unwrap();
        assert_eq!(moved.monitor.as_deref(), Some("HDMI-1"));
        assert_eq!(pushes(), 1);
        h.manager
            .set_monitor(&view.id, Some("HDMI-1".to_string()))
            .unwrap();
        assert_eq!(pushes(), 1, "the same display neither saves nor pushes");
        assert_eq!(
            h.store.load().get(&view.id).unwrap().monitor.as_deref(),
            Some("HDMI-1")
        );
        assert!(h.manager.set_monitor("missing", None).is_err());
    }

    #[test]
    fn set_name_trims_clears_caps_and_skips_unchanged_names() {
        let h = harness("set-name", FakeHost::default(), None);
        let view = h.manager.add(new_widget(WidgetMode::Window)).unwrap();
        assert_eq!(view.name, None);
        let pushes = || {
            h.host
                .log()
                .iter()
                .filter(|e| **e == format!("config:{}", view.id))
                .count()
        };
        let before = pushes();

        let named = h
            .manager
            .set_name(&view.id, Some("  Rack  ".to_string()))
            .unwrap();
        assert_eq!(named.name.as_deref(), Some("Rack"));
        assert_eq!(pushes(), before + 1);
        h.manager
            .set_name(&view.id, Some("Rack".to_string()))
            .unwrap();
        assert_eq!(
            pushes(),
            before + 1,
            "the same name neither saves nor pushes"
        );
        assert_eq!(
            h.store.load().get(&view.id).unwrap().name.as_deref(),
            Some("Rack")
        );

        let long = h
            .manager
            .set_name(&view.id, Some("x".repeat(WIDGET_NAME_MAX_CHARS + 10)))
            .unwrap();
        assert_eq!(
            long.name.map(|n| n.chars().count()),
            Some(WIDGET_NAME_MAX_CHARS)
        );

        let cleared = h
            .manager
            .set_name(&view.id, Some("   ".to_string()))
            .unwrap();
        assert_eq!(cleared.name, None);
        assert_eq!(h.store.load().get(&view.id).unwrap().name, None);
        assert!(h.manager.set_name("missing", None).is_err());
    }

    #[test]
    fn always_on_top_falls_back_to_window_when_unavailable() {
        let host = FakeHost {
            always_on_top_blocked: true,
            ..FakeHost::default()
        };
        let h = harness("top-unavailable", host, None);
        let view = h.manager.add(new_widget(WidgetMode::AlwaysOnTop)).unwrap();
        assert_eq!(view.effective_mode, Some(WidgetMode::Window));
        assert_eq!(view.mode_note.as_deref(), Some("no stacking here"));
        let overview = h.manager.overview();
        let top = overview
            .modes
            .iter()
            .find(|m| m.mode == WidgetMode::AlwaysOnTop)
            .unwrap();
        assert!(!top.available);
        assert_eq!(top.reason.as_deref(), Some("no stacking here"));
    }

    #[test]
    fn failed_attach_falls_back_to_window_with_the_reason() {
        let host = FakeHost {
            desktop_available: true,
            fail_attach: true,
            ..FakeHost::default()
        };
        let h = harness("attach-fails", host, None);
        let view = h.manager.add(new_widget(WidgetMode::OnDesktop)).unwrap();
        assert_eq!(view.effective_mode, Some(WidgetMode::Window));
        assert_eq!(view.mode_note.as_deref(), Some("attach failed"));
    }

    #[test]
    fn mode_changes_re_layer_the_existing_window() {
        let h = harness("switch", FakeHost::default(), None);
        let view = h.manager.add(new_widget(WidgetMode::Window)).unwrap();
        let switched = h
            .manager
            .set_mode(&view.id, WidgetMode::AlwaysOnTop)
            .unwrap();
        assert_eq!(switched.effective_mode, Some(WidgetMode::AlwaysOnTop));
        let log = h.host.log();
        assert_eq!(log.iter().filter(|e| e.starts_with("open:")).count(), 1);
        assert!(log.contains(&format!("layer:{}:Window->AlwaysOnTop", view.id)));
        assert!(log.contains(&format!("config:{}", view.id)));
    }

    #[test]
    fn user_close_keeps_config_and_stops_the_feed() {
        let h = harness("user-close", FakeHost::default(), None);
        let view = h.manager.add(new_widget(WidgetMode::Window)).unwrap();
        assert!(h.feed.active.load(Ordering::Relaxed));
        h.manager.on_user_closed(&view.id);
        let saved = h.store.load();
        assert!(!saved.get(&view.id).unwrap().open);
        assert!(!h.feed.active.load(Ordering::Relaxed));

        let reopened = h.manager.set_open(&view.id, true).unwrap();
        assert!(reopened.open);
        assert_eq!(reopened.effective_mode, Some(WidgetMode::Window));
    }

    #[test]
    fn the_feed_runs_only_while_an_open_widget_reads_it() {
        let mut h = harness("feed-readers", FakeHost::default(), None);
        h.manager = h.manager.feed_only_for(|kind| kind != "quiet");
        let quiet = |mode| NewWidget {
            kind: "quiet".to_string(),
            ..new_widget(mode)
        };
        h.manager.add(quiet(WidgetMode::Window)).unwrap();
        assert!(!h.feed.active.load(Ordering::Relaxed));
        let reader = h.manager.add(new_widget(WidgetMode::Window)).unwrap();
        assert!(h.feed.active.load(Ordering::Relaxed));
        let active = || h.feed.active.load(Ordering::Relaxed);
        h.manager.on_user_closed(&reader.id);
        assert!(!active(), "closed by the user");
        h.manager.set_open(&reader.id, true).unwrap();
        assert!(active(), "reopened beside a quiet widget");
        h.manager.toggle_hidden();
        assert!(!active(), "hidden");
        h.manager.toggle_hidden();
        assert!(active(), "shown again");
        h.manager.set_open(&reader.id, false).unwrap();
        assert!(!active(), "closed from the Widgets page");
        h.manager.set_open(&reader.id, true).unwrap();
        h.manager.remove(&reader.id).unwrap();
        assert!(!active(), "removed");
    }

    #[test]
    fn remove_destroys_the_window_and_drops_the_config() {
        let h = harness("remove", FakeHost::default(), None);
        let view = h.manager.add(new_widget(WidgetMode::Window)).unwrap();
        h.manager.remove(&view.id).unwrap();
        assert!(h.store.load().widgets.is_empty());
        assert!(h
            .host
            .log()
            .contains(&format!("destroy:{}:Window", view.id)));
        assert!(h.manager.remove(&view.id).is_err());
    }

    #[test]
    fn remove_fails_and_keeps_the_widget_when_the_config_cannot_be_written() {
        let h = harness("remove-unwritable", FakeHost::default(), None);
        let view = h.manager.add(new_widget(WidgetMode::Window)).unwrap();
        // A directory where the temp file goes makes every later write fail.
        std::fs::create_dir(h.store.path().with_extension("json.tmp")).unwrap();

        let err = h.manager.remove(&view.id).unwrap_err();
        assert!(err.contains("could not save"), "unexpected error: {err}");
        assert!(h.manager.view(&view.id).is_ok());
        assert!(!h
            .host
            .log()
            .contains(&format!("destroy:{}:Window", view.id)));
        assert!(h.store.load().get(&view.id).is_some());
    }

    #[test]
    fn failed_open_records_the_widget_closed() {
        let host = FakeHost {
            fail_open: true,
            ..FakeHost::default()
        };
        let h = harness("open-fails", host, None);
        assert!(h.manager.add(new_widget(WidgetMode::Window)).is_err());
        let saved = h.store.load();
        assert_eq!(saved.widgets.len(), 1);
        assert!(!saved.widgets[0].open);
        assert!(!h.feed.active.load(Ordering::Relaxed));
    }

    #[test]
    fn widgets_follow_the_main_window_only_when_keep_open_is_off() {
        let h = harness("keep-open", FakeHost::default(), None);
        let view = h.manager.add(new_widget(WidgetMode::Window)).unwrap();
        let hide = format!("visible:{}:false", view.id);

        h.manager.main_hidden();
        assert!(!h.host.log().contains(&hide), "keep-open is on by default");

        h.manager.set_keep_open(false);
        assert!(!h.store.load().keep_open_when_main_closed);
        h.manager.main_hidden();
        assert!(h.host.log().contains(&hide));
        assert!(!h.feed.active.load(Ordering::Relaxed));

        h.manager.main_shown();
        assert!(h.feed.active.load(Ordering::Relaxed));
    }

    #[test]
    fn tray_toggle_hides_and_shows_all_widgets() {
        let h = harness("tray-toggle", FakeHost::default(), None);
        let view = h.manager.add(new_widget(WidgetMode::Window)).unwrap();
        assert!(h.manager.toggle_hidden());
        assert!(h.host.log().contains(&format!("visible:{}:false", view.id)));
        assert!(!h.feed.active.load(Ordering::Relaxed));
        assert!(!h.manager.toggle_hidden());
        assert!(h.feed.active.load(Ordering::Relaxed));
    }

    #[test]
    fn invalid_kinds_and_oversized_settings_are_refused() {
        let h = harness("validation", FakeHost::default(), None);
        for kind in ["", "Summary", "../x", &"a".repeat(MAX_KIND_LEN + 1)] {
            let widget = NewWidget {
                kind: kind.to_string(),
                ..new_widget(WidgetMode::Window)
            };
            assert!(h.manager.add(widget).is_err(), "kind {kind:?} accepted");
        }
        let big = NewWidget {
            settings: json!({ "x": "y".repeat(MAX_SETTINGS_BYTES) }),
            ..new_widget(WidgetMode::Window)
        };
        assert!(h.manager.add(big).is_err());
    }

    #[test]
    fn generated_ids_are_unique_and_label_safe() {
        let ids = IdGenerator {
            counter: AtomicU32::new(0),
        };
        let a = ids.next(|_| false);
        let b = ids.next(|_| false);
        assert_ne!(a, b);
        assert!(a.bytes().all(|c| c.is_ascii_alphanumeric()));
        let first = a.clone();
        let c = ids.next(|id| id == first);
        assert_ne!(c, first);
    }
}
