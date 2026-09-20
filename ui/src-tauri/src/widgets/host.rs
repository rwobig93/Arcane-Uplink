//! Window operations behind [`WidgetWindowHost`], so [`super::WidgetManager`]
//! logic is unit-testable without a Tauri runtime. [`TauriWindowHost`] is the
//! real implementation over `WebviewWindowBuilder`.

use std::sync::Arc;

use tauri::{
    AppHandle, Emitter, EventTarget, LogicalPosition, LogicalSize, Manager, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder, WindowEvent,
};

use super::config::{WidgetConfig, WidgetGeometry, WidgetMode};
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
                    // Windows); never persist it.
                    if observed.is_minimized().unwrap_or(false) {
                        return;
                    }
                    let scale = observed.scale_factor().unwrap_or(1.0);
                    let logical: LogicalPosition<f64> = position.to_logical(scale);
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
            .min_inner_size(WidgetGeometry::MIN_WIDTH, WidgetGeometry::MIN_HEIGHT);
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
            &WidgetGeometry::sized(300.0, 100.0),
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
}
