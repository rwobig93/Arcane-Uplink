//! Window operations behind [`WidgetWindowHost`], so [`super::WidgetManager`]
//! logic is unit-testable without a windowing toolkit, plus the pure
//! placement rules the window implementation uses.

use super::config::{WidgetConfig, WidgetGeometry, WidgetMinSize, WidgetMode};
use super::desktop::ModeAvailability;
use super::manager::WidgetView;

/// Everything the manager needs from the windowing system. Implementations
/// must not call back into the manager synchronously.
pub trait WidgetWindowHost: Send + Sync {
    fn desktop_availability(&self) -> ModeAvailability;
    fn always_on_top_availability(&self) -> ModeAvailability {
        ModeAvailability::available()
    }
    /// Whether "dock" can be used; unavailable unless the host says otherwise.
    fn dock_availability(&self) -> ModeAvailability {
        ModeAvailability::unavailable(super::desktop::DOCK_NOT_SUPPORTED)
    }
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
    /// window; a no-op when the window is not open. Unlike the minimum used
    /// at creation, this never grows an existing window on its own - it only
    /// constrains future resizes (see `WidgetManager::set_min_size`, which is
    /// the only caller and is what actually decides whether the window is
    /// open).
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

/// A monitor's work area in physical pixels. Kept distinct from [`ScreenRect`]
/// (logical, used only at restore time) so a drag clamp can never
/// accidentally compare logical and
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
