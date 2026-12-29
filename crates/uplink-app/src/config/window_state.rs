//! Remembered main window geometry and where to put the window on the next launch.

use iced::{Point, Size};
use serde::{Deserialize, Serialize};
use uplink_host::widgets::desktop::DisplayInfo;

use super::keys;
use super::model::UiConfig;
use crate::scale::AppScale;

/// Height of the strip along the top edge that has to stay reachable on a display.
const TITLE_STRIP: f32 = 40.0;
/// Narrowest part of the title strip that must lie on a display.
const TITLE_STRIP_MIN_WIDTH: f32 = 100.0;
/// Windows parks a minimised window at this coordinate; anything at or beyond it is not a position.
const PARKED_COORDINATE: f32 = -30_000.0;

/// The main window's normal bounds in points, the system scale factor they were measured at, and
/// whether the window was maximised when last seen. The interface scale does not enter them.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometry {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub scale: f32,
    pub maximized: bool,
}

/// What the window reported when its geometry settled.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowSample {
    /// `None` where the platform cannot read a window position (Wayland).
    pub position: Option<Point>,
    /// In points, like `position`.
    pub size: Size,
    pub scale: f32,
    pub maximized: bool,
}

impl WindowGeometry {
    fn is_usable(&self) -> bool {
        [self.x, self.y, self.width, self.height, self.scale]
            .iter()
            .all(|v| v.is_finite())
            && self.width >= 1.0
            && self.height >= 1.0
            && self.scale > 0.0
    }

    /// The geometry to store after `sample`, or `None` when the sample is not a real window
    /// position (minimised, zero sized). A maximised sample keeps the previous normal bounds so
    /// that un-maximising restores them.
    pub fn record(previous: Option<&Self>, sample: &WindowSample) -> Option<Self> {
        let size_ok = sample.size.width >= 1.0 && sample.size.height >= 1.0;
        let scale_ok = sample.scale.is_finite() && sample.scale > 0.0;
        if !size_ok || !scale_ok {
            return None;
        }
        if let Some(p) = sample.position {
            if !p.x.is_finite()
                || !p.y.is_finite()
                || p.x <= PARKED_COORDINATE
                || p.y <= PARKED_COORDINATE
            {
                return None;
            }
        }
        let previous = previous.filter(|g| g.is_usable());
        if sample.maximized {
            if let Some(previous) = previous {
                return Some(Self {
                    maximized: true,
                    ..*previous
                });
            }
        }
        let fallback = previous.map_or((0.0, 0.0), |g| (g.x, g.y));
        let position = sample.position.map_or(fallback, |p| (p.x, p.y));
        Some(Self {
            x: position.0,
            y: position.1,
            width: sample.size.width,
            height: sample.size.height,
            scale: sample.scale,
            maximized: sample.maximized,
        })
    }
}

impl UiConfig {
    pub fn main_window(&self) -> Option<WindowGeometry> {
        self.ui_state::<WindowGeometry>(keys::MAIN_WINDOW)
    }
}

/// Where the window goes at creation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Anchor {
    /// Left to the OS or compositor.
    Default,
    Centered,
    At(Point),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub size: Size,
    pub anchor: Anchor,
    pub maximized: bool,
}

pub struct WindowPlacement;

impl WindowPlacement {
    /// Placement for the next launch. Display bounds are physical pixels, geometry is in points, so
    /// the saved scale converts between them. An unusable saved rect counts as none. `default`,
    /// `min` and the returned size are content units at the interface scale `app`.
    pub fn resolve(
        saved: Option<&WindowGeometry>,
        displays: &[DisplayInfo],
        default: Size,
        min: Size,
        app: AppScale,
    ) -> Placement {
        let (default, min) = (app.to_points(default), app.to_points(min));
        let saved = saved.filter(|g| g.is_usable());
        let scale = saved.map_or(1.0, |g| g.scale);
        let wanted = saved.map_or(default, |g| Size::new(g.width, g.height));
        let maximized = saved.is_some_and(|g| g.maximized);

        let Some(largest) = displays
            .iter()
            .max_by_key(|d| u64::from(d.bounds.width) * u64::from(d.bounds.height))
        else {
            return Placement {
                size: app.to_content(fit(wanted, scale, None, min)),
                anchor: if saved.is_some() {
                    Anchor::Default
                } else {
                    Anchor::Centered
                },
                maximized,
            };
        };

        let size = fit(wanted, scale, Some(largest), min);
        if let Some(g) = saved {
            if title_strip_reachable(g, size, displays) {
                return Placement {
                    size: app.to_content(size),
                    anchor: Anchor::At(Point::new(g.x, g.y)),
                    maximized,
                };
            }
        }
        let primary = displays
            .iter()
            .find(|d| d.primary)
            .or(displays.first())
            .unwrap_or(largest);
        Placement {
            size: app.to_content(fit(wanted, scale, Some(primary), min)),
            anchor: Anchor::Centered,
            maximized,
        }
    }
}

/// `size` limited to `display` (physical pixels at `scale`) and raised to `min`.
fn fit(size: Size, scale: f32, display: Option<&DisplayInfo>, min: Size) -> Size {
    let mut size = size;
    if let Some(display) = display {
        size.width = size.width.min(display.bounds.width as f32 / scale);
        size.height = size.height.min(display.bounds.height as f32 / scale);
    }
    Size::new(size.width.max(min.width), size.height.max(min.height))
}

fn title_strip_reachable(geometry: &WindowGeometry, size: Size, displays: &[DisplayInfo]) -> bool {
    let left = geometry.x * geometry.scale;
    let top = geometry.y * geometry.scale;
    let right = left + size.width * geometry.scale;
    let strip_bottom = top + TITLE_STRIP;
    displays.iter().any(|d| {
        let b = &d.bounds;
        let width = right.min((b.x + b.width as i32) as f32) - left.max(b.x as f32);
        let height = strip_bottom.min((b.y + b.height as i32) as f32) - top.max(b.y as f32);
        width >= TITLE_STRIP_MIN_WIDTH.min(right - left) && height >= TITLE_STRIP / 2.0
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_host::widgets::desktop::DisplayRect;

    const DEFAULT: Size = Size::new(1280.0, 800.0);
    const MIN: Size = Size::new(960.0, 640.0);

    fn display(id: &str, primary: bool, x: i32, y: i32, width: u32, height: u32) -> DisplayInfo {
        DisplayInfo {
            id: id.into(),
            primary,
            bounds: DisplayRect {
                x,
                y,
                width,
                height,
            },
        }
    }

    fn primary() -> DisplayInfo {
        display("1", true, 0, 0, 1920, 1080)
    }

    fn side() -> DisplayInfo {
        display("2", false, 1920, 0, 1920, 1080)
    }

    fn geometry(x: f32, y: f32, width: f32, height: f32) -> WindowGeometry {
        WindowGeometry {
            x,
            y,
            width,
            height,
            scale: 1.0,
            maximized: false,
        }
    }

    fn resolve(saved: Option<WindowGeometry>, displays: &[DisplayInfo]) -> Placement {
        WindowPlacement::resolve(saved.as_ref(), displays, DEFAULT, MIN, AppScale::default())
    }

    #[test]
    fn fully_on_screen_is_restored_as_saved() {
        let placed = resolve(Some(geometry(100.0, 80.0, 1000.0, 700.0)), &[primary()]);
        assert_eq!(placed.anchor, Anchor::At(Point::new(100.0, 80.0)));
        assert_eq!(placed.size, Size::new(1000.0, 700.0));
    }

    #[test]
    fn partly_off_screen_with_a_reachable_title_bar_is_kept() {
        let placed = resolve(Some(geometry(-600.0, -10.0, 1200.0, 800.0)), &[primary()]);
        assert_eq!(placed.anchor, Anchor::At(Point::new(-600.0, -10.0)));
    }

    #[test]
    fn completely_off_screen_centres_at_the_saved_size() {
        let placed = resolve(Some(geometry(5000.0, 4000.0, 1000.0, 700.0)), &[primary()]);
        assert_eq!(placed.anchor, Anchor::Centered);
        assert_eq!(placed.size, Size::new(1000.0, 700.0));
    }

    #[test]
    fn title_bar_below_the_bottom_edge_centres() {
        let placed = resolve(Some(geometry(100.0, 1075.0, 1000.0, 700.0)), &[primary()]);
        assert_eq!(placed.anchor, Anchor::Centered);
    }

    #[test]
    fn only_a_sliver_of_the_title_bar_on_screen_centres() {
        let placed = resolve(Some(geometry(1900.0, 100.0, 1000.0, 700.0)), &[primary()]);
        assert_eq!(placed.anchor, Anchor::Centered);
    }

    #[test]
    fn removed_second_monitor_centres_on_the_primary() {
        let saved = geometry(2200.0, 100.0, 1000.0, 700.0);
        assert_eq!(
            resolve(Some(saved), &[primary(), side()]).anchor,
            Anchor::At(Point::new(2200.0, 100.0))
        );
        assert_eq!(resolve(Some(saved), &[primary()]).anchor, Anchor::Centered);
    }

    #[test]
    fn centring_fits_the_primary_not_the_largest_display() {
        let small = display("1", true, 0, 0, 1024, 768);
        let big = display("2", false, 1024, 0, 3840, 2160);
        let placed = resolve(Some(geometry(9000.0, 0.0, 3000.0, 2000.0)), &[small, big]);
        assert_eq!(placed.anchor, Anchor::Centered);
        assert_eq!(placed.size, Size::new(1024.0, 768.0));
    }

    #[test]
    fn empty_display_list_keeps_the_saved_size_and_leaves_the_position_to_the_os() {
        let placed = resolve(Some(geometry(100.0, 80.0, 1000.0, 700.0)), &[]);
        assert_eq!(placed.anchor, Anchor::Default);
        assert_eq!(placed.size, Size::new(1000.0, 700.0));
    }

    #[test]
    fn nothing_saved_centres_the_default_size() {
        let placed = resolve(None, &[primary()]);
        assert_eq!(placed.anchor, Anchor::Centered);
        assert_eq!(placed.size, DEFAULT);
        assert!(!placed.maximized);
        assert_eq!(resolve(None, &[]).anchor, Anchor::Centered);
    }

    #[test]
    fn default_size_shrinks_to_a_small_primary_display() {
        let small = display("1", true, 0, 0, 1100, 700);
        let placed = resolve(None, &[small]);
        assert_eq!(placed.size, Size::new(1100.0, 700.0));
    }

    #[test]
    fn scaled_saved_rect_is_tested_in_physical_pixels() {
        let saved = WindowGeometry {
            scale: 1.5,
            ..geometry(1000.0, 100.0, 1000.0, 700.0)
        };
        // 1000 * 1.5 = 1500 physical: still on the 1920 wide primary.
        assert_eq!(
            resolve(Some(saved), &[primary()]).anchor,
            Anchor::At(Point::new(1000.0, 100.0))
        );
        let off = WindowGeometry { x: 1300.0, ..saved };
        // 1300 * 1.5 = 1950 physical: past the primary's right edge.
        assert_eq!(resolve(Some(off), &[primary()]).anchor, Anchor::Centered);
        // The same logical rect at scale 1.0 would still be on screen.
        let unscaled = WindowGeometry { scale: 1.0, ..off };
        assert!(matches!(
            resolve(Some(unscaled), &[primary()]).anchor,
            Anchor::At(_)
        ));
    }

    #[test]
    fn scaled_saved_size_is_limited_by_physical_display_size() {
        let saved = WindowGeometry {
            scale: 2.0,
            ..geometry(0.0, 0.0, 1500.0, 900.0)
        };
        // 1920x1080 physical at 2.0 holds 960x540 logical, raised to the minimum.
        let placed = resolve(Some(saved), &[primary()]);
        assert_eq!(placed.size, MIN);
    }

    #[test]
    fn larger_than_the_display_is_clamped_down() {
        let placed = resolve(Some(geometry(0.0, 0.0, 5000.0, 4000.0)), &[primary()]);
        assert_eq!(placed.size, Size::new(1920.0, 1080.0));
        assert_eq!(placed.anchor, Anchor::At(Point::new(0.0, 0.0)));
    }

    #[test]
    fn below_the_minimum_is_clamped_up() {
        let placed = resolve(Some(geometry(100.0, 100.0, 300.0, 200.0)), &[primary()]);
        assert_eq!(placed.size, MIN);
    }

    #[test]
    fn maximised_flag_is_carried_with_the_normal_bounds() {
        let saved = WindowGeometry {
            maximized: true,
            ..geometry(100.0, 80.0, 1000.0, 700.0)
        };
        let placed = resolve(Some(saved), &[primary()]);
        assert!(placed.maximized);
        assert_eq!(placed.size, Size::new(1000.0, 700.0));
        assert_eq!(placed.anchor, Anchor::At(Point::new(100.0, 80.0)));
    }

    #[test]
    fn the_interface_scale_changes_the_content_size_but_not_the_place_on_screen() {
        let displays = [primary(), side()];
        // Saved on a display at system scale 1.25, which is not the interface scale.
        let saved = WindowGeometry {
            scale: 1.25,
            ..geometry(1700.0, 60.0, 1100.0, 660.0)
        };
        for percent in [100.0, 150.0] {
            let app = AppScale::nearest(percent);
            let placed = WindowPlacement::resolve(Some(&saved), &displays, DEFAULT, MIN, app);
            assert_eq!(placed.anchor, Anchor::At(Point::new(1700.0, 60.0)));
            let points = app.to_points(placed.size);
            // 150% needs 1440x960 points, but the 1080 physical pixels hold 864 points at
            // system scale 1.25, so the height stops at the minimum.
            let wanted = if percent > 100.0 {
                Size::new(1440.0, 960.0)
            } else {
                Size::new(1100.0, 660.0)
            };
            assert!((points.width - wanted.width).abs() < 0.01, "{points:?}");
            assert!((points.height - wanted.height).abs() < 0.01, "{points:?}");
        }
    }

    #[test]
    fn non_finite_saved_values_count_as_nothing_saved() {
        let placed = resolve(Some(geometry(f32::NAN, 0.0, 1000.0, 700.0)), &[primary()]);
        assert_eq!(placed.anchor, Anchor::Centered);
        assert_eq!(placed.size, DEFAULT);
    }

    fn sample(x: f32, y: f32, width: f32, height: f32, maximized: bool) -> WindowSample {
        WindowSample {
            position: Some(Point::new(x, y)),
            size: Size::new(width, height),
            scale: 1.25,
            maximized,
        }
    }

    #[test]
    fn record_stores_a_normal_sample() {
        let stored = WindowGeometry::record(None, &sample(10.0, 20.0, 1000.0, 700.0, false));
        assert_eq!(
            stored,
            Some(WindowGeometry {
                x: 10.0,
                y: 20.0,
                width: 1000.0,
                height: 700.0,
                scale: 1.25,
                maximized: false,
            })
        );
    }

    #[test]
    fn record_rejects_the_minimised_sentinel_and_empty_sizes() {
        assert_eq!(
            WindowGeometry::record(None, &sample(-32000.0, -32000.0, 160.0, 28.0, false)),
            None
        );
        assert_eq!(
            WindowGeometry::record(None, &sample(0.0, 0.0, 0.0, 0.0, false)),
            None
        );
        let mut bad_scale = sample(0.0, 0.0, 1000.0, 700.0, false);
        bad_scale.scale = 0.0;
        assert_eq!(WindowGeometry::record(None, &bad_scale), None);
    }

    #[test]
    fn record_keeps_the_normal_bounds_while_maximised() {
        let normal = geometry(100.0, 80.0, 1000.0, 700.0);
        let stored =
            WindowGeometry::record(Some(&normal), &sample(-8.0, -8.0, 1936.0, 1096.0, true))
                .unwrap();
        assert!(stored.maximized);
        assert_eq!(
            (stored.x, stored.y, stored.width, stored.height),
            (100.0, 80.0, 1000.0, 700.0)
        );
        let restored =
            WindowGeometry::record(Some(&stored), &sample(100.0, 80.0, 1000.0, 700.0, false))
                .unwrap();
        assert!(!restored.maximized);
    }

    #[test]
    fn record_without_a_position_keeps_the_previous_one() {
        let normal = geometry(100.0, 80.0, 1000.0, 700.0);
        let mut resized = sample(0.0, 0.0, 1100.0, 750.0, false);
        resized.position = None;
        let stored = WindowGeometry::record(Some(&normal), &resized).unwrap();
        assert_eq!((stored.x, stored.y), (100.0, 80.0));
        assert_eq!((stored.width, stored.height), (1100.0, 750.0));
    }

    #[test]
    fn geometry_round_trips_through_ui_state_and_default_removes_it() {
        let mut config = UiConfig::default();
        let saved = geometry(100.0, 80.0, 1000.0, 700.0);
        config.set_ui_state_or(keys::MAIN_WINDOW, Some(saved), None);
        let json = serde_json::to_string(&config).unwrap();
        let loaded: UiConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.main_window(), Some(saved));
        config.set_ui_state_or(keys::MAIN_WINDOW, None::<WindowGeometry>, None);
        assert!(config.ui_state.is_empty());
        assert_eq!(config.main_window(), None);
    }

    #[test]
    fn corrupt_stored_geometry_reads_as_none() {
        let mut config = UiConfig::default();
        config
            .ui_state
            .insert(keys::MAIN_WINDOW.into(), serde_json::json!({"x": "left"}));
        assert_eq!(config.main_window(), None);
        let placed = resolve(config.main_window(), &[primary()]);
        assert_eq!(placed.anchor, Anchor::Centered);
        assert_eq!(placed.size, DEFAULT);
    }
}
