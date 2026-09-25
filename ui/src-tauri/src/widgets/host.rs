//! Window operations behind [`WidgetWindowHost`], so [`super::WidgetManager`]
//! logic is unit-testable without a Tauri runtime. [`TauriWindowHost`] is the
//! real implementation over `WebviewWindowBuilder`.

use std::sync::Arc;

use tauri::{
    AppHandle, Emitter, EventTarget, LogicalPosition, LogicalSize, Manager, PhysicalPosition,
    WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};

use super::config::{WidgetConfig, WidgetGeometry, WidgetMinSize, WidgetMode};
use super::desktop::{DesktopLayer, ModeAvailability};
use super::manager::WidgetView;
use super::scope::{label_for, MAIN_LABEL};
use super::{WidgetManager, EVENT_WIDGETS_CHANGED, EVENT_WIDGET_CONFIG};
use crate::hostlog::host_log;

/// Everything the manager needs from the windowing system. Implementations
/// must not call back into the manager synchronously.
pub trait WidgetWindowHost: Send + Sync {
    fn desktop_availability(&self) -> ModeAvailability;
    /// Creates the window hidden, in plain `Window` layering. The manager
    /// then applies the mode and visibility.
    fn open(&self, widget: &WidgetConfig) -> Result<(), String>;
    /// Programmatic close: must not be reported back as a user close.
    fn destroy(&self, id: &str, current: WidgetMode);
    fn set_visible(&self, id: &str, visible: bool);
    /// Moves the window from layer `from` to `to`. On `Err` the window must
    /// be left in plain `Window` layering.
    fn set_layer(&self, id: &str, from: WidgetMode, to: WidgetMode) -> Result<(), String>;
    /// Sends the widget its (changed) config.
    fn push_config(&self, view: &WidgetView);
    /// Pushes a newly-recomputed per-widget minimum live to an already-open
    /// window (`Window::set_min_size`); a no-op when the window is not open.
    /// Unlike `open`'s `min_inner_size`, this never grows an existing window
    /// on its own - it only constrains future resizes (see
    /// `WidgetManager::set_min_size`, which is the only caller and is what
    /// actually decides whether the window is open).
    fn set_min_size(&self, id: &str, min_size: WidgetMinSize);
    /// Tells the main window the widget list changed.
    fn announce_changed(&self);
}

/// A monitor's work area in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Grab area that must stay on some screen for a restored widget to keep
/// its saved position (otherwise the OS places it).
const MIN_VISIBLE_PX: f64 = 40.0;

/// `true` when enough of the widget's top-left corner is on a screen to be
/// grabbed - guards against restoring onto a monitor that is gone.
pub fn position_on_screen(geometry: &WidgetGeometry, screens: &[ScreenRect]) -> bool {
    let (Some(x), Some(y)) = (geometry.x, geometry.y) else {
        return false;
    };
    let grab_w = geometry.width.min(MIN_VISIBLE_PX);
    let grab_h = geometry.height.min(MIN_VISIBLE_PX);
    screens
        .iter()
        .any(|s| x + grab_w > s.x && x < s.x + s.width && y + grab_h > s.y && y < s.y + s.height)
}

/// A monitor's work area in physical pixels, as reported by
/// `Monitor::work_area()`. Kept distinct from [`ScreenRect`] (logical,
/// derived from `Monitor::size()`/`position()` and used only at restore
/// time) so a drag clamp can never accidentally compare logical and
/// physical numbers - see [`clamp_to_monitor`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkArea {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Squared distance (physical pixels) from point `(x, y)` to `area` - `0`
/// when the point is inside it. Squared (not the real distance) because we
/// only ever compare distances to rank monitors, and that avoids a sqrt.
fn distance_sq(x: i32, y: i32, area: &WorkArea) -> i64 {
    let right = area.x + area.width as i32;
    let bottom = area.y + area.height as i32;
    let dx = if x < area.x {
        area.x - x
    } else if x > right {
        x - right
    } else {
        0
    };
    let dy = if y < area.y {
        area.y - y
    } else if y > bottom {
        y - bottom
    } else {
        0
    };
    i64::from(dx) * i64::from(dx) + i64::from(dy) * i64::from(dy)
}

/// Clamps a dragged window so its top-left corner (`x`, `y`, physical pixels)
/// stays fully inside the monitor work area nearest that point (`0` distance
/// when the point is already inside one - see [`distance_sq`]).
///
/// Nearest, not "the one containing the point": mid-drag, the corner is
/// routinely a little past every monitor's edge (that is the defect this
/// clamp fixes), and on a real multi-monitor desktop the nearest area is
/// always the intended one - the monitor the user is dragging toward, never
/// forced back onto the primary just because the corner briefly left every
/// monitor's exact bounds. This also means a monitor with negative
/// coordinates (left of or above the primary) is picked correctly once the
/// point is nearer to it than to the primary.
///
/// Two more deliberate choices:
/// - A window wider or taller than its monitor's work area is pinned to the
///   area's top-left corner rather than clamped past its far edge (which
///   would need `min > max` and panic on `i32::clamp`).
/// - `areas` empty (every monitor gone, or the query failed) has no monitor
///   to measure a distance to at all - the position is returned unchanged
///   rather than snapped to `(0, 0)`.
pub fn clamp_to_monitor(x: i32, y: i32, size: (u32, u32), areas: &[WorkArea]) -> (i32, i32) {
    let Some(area) = areas.iter().min_by_key(|a| distance_sq(x, y, a)) else {
        return (x, y);
    };
    let (width, height) = size;
    let max_x = area.x + area.width as i32 - width as i32;
    let max_y = area.y + area.height as i32 - height as i32;
    let clamped_x = if max_x >= area.x {
        x.clamp(area.x, max_x)
    } else {
        area.x
    };
    let clamped_y = if max_y >= area.y {
        y.clamp(area.y, max_y)
    } else {
        area.y
    };
    (clamped_x, clamped_y)
}

/// Every available monitor's work area, in physical pixels. Gathering this
/// (impure - it calls into the runtime) is kept separate from
/// [`clamp_to_monitor`] (pure) the same way `screens()` is kept separate
/// from `position_on_screen`, so the clamp decision stays unit-testable.
fn monitor_work_areas(app: &AppHandle) -> Vec<WorkArea> {
    app.available_monitors()
        .unwrap_or_default()
        .iter()
        .map(|m| {
            let area = m.work_area();
            WorkArea {
                x: area.position.x,
                y: area.position.y,
                width: area.size.width,
                height: area.size.height,
            }
        })
        .collect()
}

pub struct TauriWindowHost {
    app: AppHandle,
    desktop: Arc<dyn DesktopLayer>,
}

impl TauriWindowHost {
    pub fn new(app: AppHandle, desktop: Arc<dyn DesktopLayer>) -> Self {
        Self { app, desktop }
    }

    fn window(&self, id: &str) -> Option<WebviewWindow> {
        self.app.get_webview_window(&label_for(id))
    }

    fn screens(&self) -> Vec<ScreenRect> {
        self.app
            .available_monitors()
            .unwrap_or_default()
            .iter()
            .map(|m| {
                let scale = m.scale_factor();
                let pos: LogicalPosition<f64> = m.position().to_logical(scale);
                let size: LogicalSize<f64> = m.size().to_logical(scale);
                ScreenRect {
                    x: pos.x,
                    y: pos.y,
                    width: size.width,
                    height: size.height,
                }
            })
            .collect()
    }

    /// Reports user closes and geometry changes back to the manager. Runs on
    /// the event loop, never inside a manager call.
    fn watch(&self, window: &WebviewWindow, id: &str) {
        let app = self.app.clone();
        let observed = window.clone();
        let id = id.to_string();
        window.on_window_event(move |event| {
            let Some(manager) = app.try_state::<WidgetManager>() else {
                return;
            };
            match event {
                WindowEvent::CloseRequested { .. } => {
                    host_log!("widget: window 'widget-{id}' closed by the user");
                    manager.on_user_closed(&id);
                }
                WindowEvent::Moved(position) => {
                    // Minimised windows report a parking position (-32000 on
                    // Windows); never persist it. Checked before any
                    // clamping, or a parked window would be "corrected" onto
                    // a real screen position and that would get persisted.
                    if observed.is_minimized().unwrap_or(false) {
                        return;
                    }
                    // Comparison happens entirely in physical pixels here
                    // (the raw event position, the window's physical outer
                    // size, and `Monitor::work_area()`), then converted to
                    // logical once at the end for `record_position` - never
                    // mixed mid-comparison (see `clamp_to_monitor`).
                    let outer = observed.outer_size().unwrap_or_default();
                    let areas = monitor_work_areas(&app);
                    let (x, y) = clamp_to_monitor(
                        position.x,
                        position.y,
                        (outer.width, outer.height),
                        &areas,
                    );
                    if (x, y) != (position.x, position.y) {
                        let _ = observed.set_position(PhysicalPosition::new(x, y));
                    }
                    let scale = observed.scale_factor().unwrap_or(1.0);
                    let logical: LogicalPosition<f64> =
                        PhysicalPosition::new(x, y).to_logical(scale);
                    manager.record_position(&id, logical.x, logical.y);
                }
                WindowEvent::Resized(size) => {
                    if size.width == 0
                        || size.height == 0
                        || observed.is_minimized().unwrap_or(false)
                    {
                        return;
                    }
                    let scale = observed.scale_factor().unwrap_or(1.0);
                    let logical: LogicalSize<f64> = size.to_logical(scale);
                    manager.record_size(&id, logical.width, logical.height);
                }
                _ => {}
            }
        });
    }
}

impl WidgetWindowHost for TauriWindowHost {
    fn desktop_availability(&self) -> ModeAvailability {
        self.desktop.availability()
    }

    fn open(&self, widget: &WidgetConfig) -> Result<(), String> {
        if self.window(&widget.id).is_some() {
            return Ok(());
        }
        let label = label_for(&widget.id);
        let geometry = widget.geometry;
        let (min_width, min_height) = WidgetGeometry::effective_min(widget.min_size);
        let url = WebviewUrl::App(format!("widget/{}", widget.id).into());
        let mut builder = WebviewWindowBuilder::new(&self.app, &label, url)
            .title("Arcane Uplink widget")
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .skip_taskbar(true)
            .resizable(true)
            .always_on_top(false)
            .focused(false)
            .visible(false)
            .inner_size(geometry.width, geometry.height)
            .min_inner_size(min_width, min_height);
        if position_on_screen(&geometry, &self.screens()) {
            if let (Some(x), Some(y)) = (geometry.x, geometry.y) {
                builder = builder.position(x, y);
            }
        }
        let window = builder.build().map_err(|err| {
            host_log!("widget: creating window '{label}' failed: {err}");
            err.to_string()
        })?;
        host_log!("widget: window '{label}' created");
        self.watch(&window, &widget.id);
        Ok(())
    }

    fn destroy(&self, id: &str, current: WidgetMode) {
        if let Some(window) = self.window(id) {
            if current == WidgetMode::OnDesktop {
                let _ = self.desktop.detach(&window);
            }
            // `destroy` skips `CloseRequested`, so this is not seen as a user close.
            host_log!("widget: destroying window 'widget-{id}' programmatically");
            let _ = window.destroy();
        }
    }

    fn set_visible(&self, id: &str, visible: bool) {
        if let Some(window) = self.window(id) {
            if visible {
                crate::webview_visibility::WindowVisibility::show(&window);
            } else {
                crate::webview_visibility::WindowVisibility::hide(&window);
            }
        }
    }

    fn set_layer(&self, id: &str, from: WidgetMode, to: WidgetMode) -> Result<(), String> {
        let window = self
            .window(id)
            .ok_or_else(|| format!("widget window '{id}' is not open"))?;
        if from == WidgetMode::OnDesktop && to != WidgetMode::OnDesktop {
            self.desktop.detach(&window)?;
        }
        window
            .set_always_on_top(to == WidgetMode::AlwaysOnTop)
            .map_err(|err| err.to_string())?;
        if to == WidgetMode::OnDesktop && from != WidgetMode::OnDesktop {
            self.desktop.attach(&window)?;
        }
        Ok(())
    }

    fn push_config(&self, view: &WidgetView) {
        let _ = self.app.emit_to(
            EventTarget::webview_window(label_for(&view.id)),
            EVENT_WIDGET_CONFIG,
            view,
        );
    }

    fn set_min_size(&self, id: &str, min_size: WidgetMinSize) {
        if let Some(window) = self.window(id) {
            let _ = window.set_min_size(Some(LogicalSize::new(min_size.width, min_size.height)));
        }
    }

    fn announce_changed(&self) {
        let _ = self.app.emit_to(
            EventTarget::webview_window(MAIN_LABEL),
            EVENT_WIDGETS_CHANGED,
            (),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: ScreenRect = ScreenRect {
        x: 0.0,
        y: 0.0,
        width: 1920.0,
        height: 1080.0,
    };

    fn at(x: f64, y: f64) -> WidgetGeometry {
        WidgetGeometry {
            x: Some(x),
            y: Some(y),
            width: 300.0,
            height: 100.0,
        }
    }

    #[test]
    fn saved_positions_on_a_screen_are_kept() {
        assert!(position_on_screen(&at(100.0, 100.0), &[SCREEN]));
        // Mostly off the right edge, but the grab area is still visible.
        assert!(position_on_screen(&at(1900.0, 500.0), &[SCREEN]));
    }

    #[test]
    fn positions_on_a_missing_monitor_are_dropped() {
        assert!(!position_on_screen(&at(2500.0, 100.0), &[SCREEN]));
        assert!(!position_on_screen(&at(-400.0, 100.0), &[SCREEN]));
        assert!(!position_on_screen(&at(100.0, 100.0), &[]));
        assert!(!position_on_screen(
            &WidgetGeometry::sized(300.0, 100.0, None),
            &[SCREEN]
        ));
    }

    #[test]
    fn negative_coordinates_on_a_left_monitor_are_kept() {
        let left = ScreenRect {
            x: -1280.0,
            y: 0.0,
            width: 1280.0,
            height: 1024.0,
        };
        assert!(position_on_screen(&at(-600.0, 200.0), &[left, SCREEN]));
    }

    const WORK_AREA: WorkArea = WorkArea {
        x: 0,
        y: 0,
        width: 1920,
        height: 1040,
    };

    #[test]
    fn clamp_to_monitor_corrects_each_edge_and_leaves_an_inside_position_alone() {
        let size = (300, 100);
        // Already inside - the identity case matters: a clamp that always
        // moves the window is also a bug.
        assert_eq!(clamp_to_monitor(500, 300, size, &[WORK_AREA]), (500, 300));
        // Past each of the four edges.
        assert_eq!(clamp_to_monitor(-50, 300, size, &[WORK_AREA]), (0, 300));
        assert_eq!(clamp_to_monitor(500, -50, size, &[WORK_AREA]), (500, 0));
        assert_eq!(clamp_to_monitor(1900, 300, size, &[WORK_AREA]), (1620, 300));
        assert_eq!(clamp_to_monitor(500, 1030, size, &[WORK_AREA]), (500, 940));
    }

    #[test]
    fn clamp_to_monitor_uses_the_secondary_monitors_area_not_the_primarys() {
        let primary = WorkArea {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        // A secondary display to the left, at negative coordinates - a real
        // multi-monitor arrangement, not a corrupt value.
        let secondary = WorkArea {
            x: -1280,
            y: 0,
            width: 1280,
            height: 1024,
        };
        // Already inside the secondary: it must be picked and left alone,
        // never pulled across onto the primary.
        assert_eq!(
            clamp_to_monitor(-600, 200, (300, 100), &[primary, secondary]),
            (-600, 200)
        );
        // Dragged a little past the secondary's own left edge: still
        // clamps against the secondary (nearest), not the primary.
        assert_eq!(
            clamp_to_monitor(-1300, 200, (300, 100), &[primary, secondary]),
            (-1280, 200)
        );
    }

    #[test]
    fn clamp_to_monitor_with_no_monitors_returns_the_position_unchanged() {
        // No monitor to measure a distance to at all (every monitor gone,
        // or the query failed) - the documented fallback is the raw
        // position, never a fabricated `(0, 0)`.
        assert_eq!(clamp_to_monitor(5000, 5000, (300, 100), &[]), (5000, 5000));
    }

    #[test]
    fn clamp_to_monitor_pins_an_oversized_window_to_the_corner() {
        let small = WorkArea {
            x: 0,
            y: 0,
            width: 200,
            height: 200,
        };
        // The window (300x100) is wider than the work area - pin to the
        // top-left corner rather than clamp past the far edge.
        assert_eq!(clamp_to_monitor(50, 50, (300, 100), &[small]), (0, 50));
    }
}
