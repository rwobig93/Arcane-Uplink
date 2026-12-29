use super::*;

fn display(id: &str, primary: bool, x: i32, width: u32) -> DisplayInfo {
    DisplayInfo {
        id: id.to_string(),
        primary,
        bounds: DisplayRect {
            x,
            y: 0,
            width,
            height: 1080,
        },
    }
}

#[test]
fn a_widget_on_the_second_display_docks_there() {
    let displays = [
        display(r"\\.\DISPLAY1", true, 0, 1920),
        display(r"\\.\DISPLAY2", false, 1920, 1920),
    ];
    let on_second = DisplayRect {
        x: 2400,
        y: 100,
        width: 600,
        height: 200,
    };
    assert_eq!(
        display_to_pin(None, &displays, on_second).as_deref(),
        Some(r"\\.\DISPLAY2")
    );
    assert_eq!(display_to_pin(Some("HDMI-1"), &displays, on_second), None);
    assert_eq!(display_to_pin(None, &[], on_second), None);
}

#[test]
fn a_restored_dock_without_a_monitor_pins_the_display_under_its_saved_geometry() {
    let displays = [
        display(r"\\.\DISPLAY1", true, 0, 1920),
        display(r"\\.\DISPLAY2", false, 1920, 1920),
    ];
    let saved = geometry(Some(2400.0), Some(100.0));
    let window = Scales::new(1.0, AppScale::default()).physical_rect(
        Point::new(saved.x.unwrap() as f32, saved.y.unwrap() as f32),
        Size::new(saved.width as f32, saved.height as f32),
    );
    assert_eq!(
        display_to_pin(None, &displays, window).as_deref(),
        Some(r"\\.\DISPLAY2")
    );
    assert_eq!(
        display_to_pin(Some(r"\\.\DISPLAY1"), &displays, window),
        None,
        "a saved display is kept"
    );
}

fn geometry(x: Option<f64>, y: Option<f64>) -> WidgetGeometry {
    WidgetGeometry {
        x,
        y,
        width: 940.0,
        height: 48.0,
    }
}

const SCREEN: ScreenRect = ScreenRect {
    x: 0.0,
    y: 0.0,
    width: 1920.0,
    height: 1080.0,
};

#[test]
fn modes_map_to_levels() {
    assert_eq!(
        level_for(WidgetMode::Window, DesktopStacking::Normal),
        Level::Normal
    );
    assert_eq!(
        level_for(WidgetMode::AlwaysOnTop, DesktopStacking::AlwaysOnBottom),
        Level::AlwaysOnTop
    );
    assert_eq!(
        level_for(WidgetMode::Dock, DesktopStacking::AlwaysOnBottom),
        Level::AlwaysOnTop
    );
    assert_eq!(
        level_for(WidgetMode::OnDesktop, DesktopStacking::AlwaysOnBottom),
        Level::AlwaysOnBottom
    );
    assert_eq!(
        level_for(WidgetMode::OnDesktop, DesktopStacking::Normal),
        Level::Normal
    );
}

#[test]
fn saved_positions_are_restored_only_while_on_a_screen() {
    let on = geometry(Some(100.0), Some(50.0));
    assert!(matches!(
        restore_position(&on, Some(&[SCREEN])),
        window::Position::Specific(p) if p == Point::new(100.0, 50.0)
    ));
    assert!(matches!(
        restore_position(&geometry(Some(5000.0), Some(50.0)), Some(&[SCREEN])),
        window::Position::Default
    ));
    assert!(matches!(
        restore_position(&geometry(None, None), Some(&[SCREEN])),
        window::Position::Default
    ));
    assert!(matches!(
        restore_position(&geometry(Some(5000.0), Some(50.0)), None),
        window::Position::Specific(_)
    ));
}

#[test]
fn unknown_kinds_keep_their_stored_minimum() {
    let config = WidgetConfig {
        id: "a".into(),
        kind: "from-the-future".into(),
        mode: WidgetMode::Window,
        open: true,
        geometry: geometry(None, None),
        min_size: Some(WidgetMinSize {
            width: 300.0,
            height: 90.0,
        }),
        settings: Value::Null,
        click_through: false,
        monitor: None,
        smooth_animations: true,
        name: None,
    };
    assert_eq!(min_size_for(&config), Size::new(300.0, 90.0));
    let full = WidgetConfig {
        kind: "full".into(),
        settings: serde_json::json!({ "tiles": ["memory", "cpu-load"] }),
        ..config
    };
    assert_eq!(min_size_for(&full), Size::new(300.0, 90.0));
    let unsized_full = WidgetConfig {
        min_size: None,
        ..full
    };
    assert_eq!(min_size_for(&unsized_full), Size::new(96.0, 48.0));
}

#[test]
fn a_minimum_stored_by_an_older_build_is_lowered_to_the_kind_minimum() {
    let mut window = strip();
    window.min_size = Size::new(940.0, 48.0);
    assert_eq!(window.wanted_min_size(), Some(Size::new(96.0, 48.0)));
    window.min_size = Size::new(96.0, 48.0);
    assert_eq!(window.wanted_min_size(), None);
}

#[test]
fn a_strip_without_tiles_collapses_to_its_minimum_width() {
    let window = strip();
    assert_eq!(window.collapsed_width(), 96.0);
}

#[test]
fn an_estimated_work_area_snaps_to_the_monitor_the_window_is_on() {
    let estimated = WorkArea {
        rect: Rectangle::new(Point::ORIGIN, Size::new(1920.0, 1040.0)),
        origin_known: false,
    };
    assert_eq!(estimated.left(2500.0), 1920.0);
    assert_eq!(estimated.left(300.0), 0.0);
    let known = WorkArea {
        rect: Rectangle::new(Point::new(-1280.0, 0.0), Size::new(1280.0, 1000.0)),
        origin_known: true,
    };
    assert_eq!(known.left(-500.0), -1280.0);
}

fn strip_config() -> WidgetConfig {
    WidgetConfig {
        id: "a".into(),
        kind: "full".into(),
        mode: WidgetMode::Window,
        open: true,
        geometry: geometry(Some(100.0), Some(50.0)),
        min_size: None,
        settings: Value::Null,
        click_through: false,
        monitor: None,
        smooth_animations: true,
        name: None,
    }
}

fn strip() -> WidgetWindow {
    WidgetWindow::new(
        &strip_config(),
        window::Id::unique(),
        WidgetMode::Window,
        true,
        Size::new(940.0, 48.0),
        Size::new(96.0, 48.0),
    )
}

fn known_area() -> WorkArea {
    WorkArea {
        rect: Rectangle::new(Point::new(0.0, 0.0), Size::new(1920.0, 1040.0)),
        origin_known: true,
    }
}

#[test]
fn expanding_without_a_readable_position_does_nothing() {
    let mut window = strip();
    let _ = window.expand(None, Some(known_area()));
    assert!(!window.expanded());
    let _ = window.expand(Some(Point::new(100.0, 50.0)), Some(known_area()));
    assert!(window.expanded());
}

#[test]
fn the_expanded_rectangle_stays_inside_a_known_area() {
    let area = WorkArea {
        rect: Rectangle::new(Point::new(-1280.0, 0.0), Size::new(1280.0, 1000.0)),
        origin_known: true,
    };
    let target = area.expanded(Point::new(-300.0, 990.0), 48.0, 204.0);
    assert_eq!(target.x, -1280.0);
    assert_eq!(target.width, 1280.0);
    assert_eq!(target.y, 952.0);
    let off_top = area.expanded(Point::new(-300.0, -40.0), 48.0, 204.0);
    assert_eq!(off_top.y, 0.0);
    // A minimum wider than the area cannot fit; it starts at the area's left edge.
    let wide = area.expanded(Point::new(-300.0, 10.0), 48.0, 1500.0);
    assert_eq!((wide.x, wide.width), (-1280.0, 1500.0));
}

#[test]
fn an_estimated_area_keeps_the_guessed_left_edge() {
    let estimated = WorkArea {
        rect: Rectangle::new(Point::ORIGIN, Size::new(1920.0, 1040.0)),
        origin_known: false,
    };
    let target = estimated.expanded(Point::new(2500.0, 30.0), 48.0, 204.0);
    assert_eq!((target.x, target.y, target.width), (1920.0, 30.0, 1920.0));
}

#[test]
fn a_strip_pulled_off_the_left_edge_is_pinned_back() {
    let area = known_area();
    let target = area
        .pin_to_width(Point::new(-400.0, 20.0), Size::new(1920.0, 48.0), 204.0)
        .unwrap();
    assert_eq!(
        target,
        Rectangle::new(Point::new(0.0, 20.0), Size::new(1920.0, 48.0))
    );
    let right = area
        .pin_to_width(Point::new(300.0, 20.0), Size::new(1920.0, 48.0), 204.0)
        .unwrap();
    assert_eq!(right.x, 0.0);
}

#[test]
fn a_strip_already_in_place_is_left_alone() {
    let area = known_area();
    assert_eq!(
        area.pin_to_width(Point::new(0.0, 500.0), Size::new(1920.0, 48.0), 204.0),
        None
    );
    // Rounding between logical and physical pixels is not a reason to move.
    assert_eq!(
        area.pin_to_width(Point::new(0.67, 500.0), Size::new(1919.4, 48.0), 204.0),
        None
    );
    let estimated = WorkArea {
        origin_known: false,
        ..area
    };
    assert_eq!(
        estimated.pin_to_width(Point::new(-400.0, 20.0), Size::new(1920.0, 48.0), 204.0),
        None
    );
}

#[test]
fn a_pinned_strip_keeps_its_top_inside_the_area() {
    let area = known_area();
    let below = area
        .pin_to_width(Point::new(0.0, 1030.0), Size::new(1920.0, 48.0), 204.0)
        .unwrap();
    assert_eq!(below.y, 992.0);
    let above = area
        .pin_to_width(Point::new(-50.0, -30.0), Size::new(1920.0, 48.0), 204.0)
        .unwrap();
    assert_eq!((above.x, above.y), (0.0, 0.0));
}

#[test]
fn a_strip_moved_to_another_display_takes_its_width() {
    let wider = WorkArea {
        rect: Rectangle::new(Point::new(1920.0, 0.0), Size::new(2560.0, 1400.0)),
        origin_known: true,
    };
    let target = wider
        .pin_to_width(Point::new(2100.0, 40.0), Size::new(1920.0, 48.0), 204.0)
        .unwrap();
    assert_eq!(
        target,
        Rectangle::new(Point::new(1920.0, 40.0), Size::new(2560.0, 48.0))
    );
    let narrower = known_area();
    let back = narrower
        .pin_to_width(Point::new(200.0, 40.0), Size::new(2560.0, 48.0), 204.0)
        .unwrap();
    assert_eq!((back.x, back.width), (0.0, 1920.0));
}

#[test]
fn display_bounds_give_each_display_its_own_area() {
    let displays = [
        display("DP-1", true, 0, 1920),
        display("HDMI-1", false, 1920, 2560),
    ];
    let on_second = DisplayRect {
        x: 2000,
        y: 30,
        width: 1920,
        height: 48,
    };
    let area = WorkArea::of_display(&displays, on_second, 1.0).unwrap();
    assert_eq!(
        area.rect,
        Rectangle::new(Point::new(1920.0, 0.0), Size::new(2560.0, 1080.0))
    );
    let target = area
        .pin_to_width(Point::new(2000.0, 30.0), Size::new(1920.0, 48.0), 204.0)
        .unwrap();
    assert_eq!((target.x, target.width), (1920.0, 2560.0));

    let on_first = DisplayRect {
        x: -300,
        y: 30,
        width: 1920,
        height: 48,
    };
    let first = WorkArea::of_display(&displays, on_first, 1.0).unwrap();
    let target = first
        .pin_to_width(Point::new(-300.0, 30.0), Size::new(1920.0, 48.0), 204.0)
        .unwrap();
    assert_eq!((target.x, target.width), (0.0, 1920.0));

    // Display bounds are physical; the area is logical at the window's scale.
    let scaled = WorkArea::of_display(&displays, on_second, 2.0).unwrap();
    assert_eq!(
        scaled.rect,
        Rectangle::new(Point::new(960.0, 0.0), Size::new(1280.0, 540.0))
    );
    assert_eq!(WorkArea::of_display(&[], on_second, 1.0), None);
}

#[test]
fn only_full_width_or_fitted_strips_are_pinned() {
    let area = known_area();
    assert!(area.holds_fit_width(Size::new(1919.5, 48.0), None));
    assert!(!area.holds_fit_width(Size::new(940.0, 48.0), None));
    assert!(area.holds_fit_width(Size::new(1280.0, 48.0), Some(1280.0)));
    assert!(!area.holds_fit_width(Size::new(1000.0, 48.0), Some(1280.0)));
}

#[test]
fn a_fitted_strip_follows_displays_until_it_is_resized() {
    let pin = WidthPin::default();
    let narrow = known_area();
    let wide = WorkArea {
        rect: Rectangle::new(Point::new(1920.0, 0.0), Size::new(2560.0, 1400.0)),
        origin_known: true,
    };
    // Already across the narrow display: nothing to do, but it counts as fitted.
    assert_eq!(
        pin.settle(
            &narrow,
            Point::new(0.0, 10.0),
            Size::new(1920.0, 48.0),
            204.0
        ),
        None
    );
    assert_eq!(pin.fitted(), Some(1920.0));
    // Moved onto the wider display, where it alone would not count as full width.
    let target = pin
        .settle(
            &wide,
            Point::new(2300.0, 10.0),
            Size::new(1920.0, 48.0),
            204.0,
        )
        .unwrap();
    assert_eq!((target.x, target.width), (1920.0, 2560.0));
    assert_eq!(pin.fitted(), Some(2560.0));
    // Resized narrower by the user: no longer pinned.
    assert_eq!(
        pin.settle(
            &wide,
            Point::new(1920.0, 10.0),
            Size::new(1500.0, 48.0),
            204.0
        ),
        None
    );
    assert_eq!(pin.fitted(), None);
    assert_eq!(
        pin.settle(
            &wide,
            Point::new(4000.0, 10.0),
            Size::new(1500.0, 48.0),
            204.0
        ),
        None
    );
}

#[test]
fn expanding_marks_the_strip_fitted_and_going_back_clears_it() {
    let mut window = strip();
    let _ = window.expand(Some(Point::new(100.0, 50.0)), Some(known_area()));
    assert_eq!(window.pin.fitted(), Some(1920.0));
    let _ = window.toggle_expand();
    assert_eq!(window.pin.fitted(), None);
}

#[test]
fn a_later_move_supersedes_a_pending_pin() {
    let pin = WidthPin::default();
    let first = pin.next_turn();
    assert!(pin.is_latest(first));
    let second = pin.next_turn();
    assert!(!pin.is_latest(first));
    assert!(pin.is_latest(second));
}

#[test]
fn the_second_press_of_a_double_click_starts_no_drag() {
    let mut window = strip();
    let start = Instant::now();
    assert_eq!(window.drag(start).units(), 1);
    assert_eq!(window.drag(start + Duration::from_millis(100)).units(), 0);
    assert_eq!(window.drag(start + Duration::from_millis(900)).units(), 1);
}

#[test]
fn a_widget_that_is_not_smooth_snaps_its_values_even_when_the_app_allows_motion() {
    use crate::motion::Easing;
    use crate::motion::{Animate, Animated};

    let now = Instant::now();
    let base = MotionClock::new(now, false);
    let mut window = strip();
    assert!(!window.clock(&base).reduced());

    window.set_smooth(false);
    let clock = window.clock(&base);
    assert!(clock.reduced());
    let mut value = Animated::new(0.0, Duration::from_millis(300), Easing::Linear);
    value.set(1.0, &clock);
    assert_eq!(value.value(&clock), 1.0);
    assert!(!value.is_animating(&clock));

    window.set_smooth(true);
    assert!(window.clock(&MotionClock::new(now, true)).reduced());
}

#[test]
fn a_widget_stays_at_its_saved_place_through_a_scale_change_and_back() {
    let mut window = strip();
    window.resized(Size::new(360.0, 48.0));
    // Flush with the bottom right of a second display at system scale 1.5, in points.
    let area = WorkArea {
        rect: Rectangle::new(Point::new(1280.0, 0.0), Size::new(1706.0, 920.0)),
        origin_known: true,
    };
    let saved = Point::new(2626.0, 872.0);
    assert!(window.moved(saved));
    assert_eq!(window.keep_within(Some(saved), &area), None);

    let _ = window.rescale(AppScale::nearest(150.0));
    let pulled = Point::new(2446.0, 848.0);
    assert_eq!(window.keep_within(Some(saved), &area), Some(pulled));
    assert!(
        !window.moved(pulled),
        "the app moved it, so nothing is saved"
    );
    assert_eq!(window.size, Size::new(360.0, 48.0));

    let _ = window.rescale(AppScale::default());
    assert_eq!(window.keep_within(Some(saved), &area), Some(saved));
    assert!(window.moved(saved));
    assert!(window.moved(Point::new(1400.0, 100.0)), "a drag is saved");
}

#[test]
fn a_widget_is_created_with_its_minimum_size_at_the_interface_scale() {
    let settings = creation_settings(
        &strip_config(),
        Level::Normal,
        true,
        Size::new(96.0, 48.0),
        SecondaryTransparency::default(),
        AppScale::nearest(150.0),
    );
    assert_eq!(settings.min_size, Some(Size::new(144.0, 72.0)));
    // iced applies the scale to the size itself.
    assert_eq!(settings.size, Size::new(940.0, 48.0));
}

#[test]
fn widget_windows_take_the_secondary_transparency_and_never_blur() {
    let config = strip_config();
    for transparent in [true, false] {
        let settings = creation_settings(
            &config,
            Level::Normal,
            true,
            Size::new(100.0, 48.0),
            SecondaryTransparency::new(true, transparent),
            AppScale::default(),
        );
        assert_eq!(settings.transparent, transparent);
        assert!(!settings.blur);
    }
}
