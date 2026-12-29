use super::*;

const MIN: Size = Size::new(960.0, 640.0);

fn scale(percent: u16) -> AppScale {
    AppScale::nearest(f64::from(percent))
}

fn percents(screen: Size) -> Vec<u16> {
    AppScale::offered(Some(screen), MIN)
        .into_iter()
        .map(AppScale::percent)
        .collect()
}

fn rect(x: i32, y: i32, width: u32, height: u32) -> DisplayRect {
    DisplayRect {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn only_scales_whose_minimum_window_fits_the_screen_are_offered() {
    // Work areas: the screen less a 40 px taskbar, in points.
    assert_eq!(percents(Size::new(1366.0, 728.0)), [90, 100, 110]);
    assert_eq!(percents(Size::new(1920.0, 1040.0)), CHOICES);
    // 1920 x 1080 at system scale 1.5.
    assert_eq!(percents(Size::new(1280.0, 672.0)), [90, 100]);
    assert_eq!(percents(Size::new(800.0, 560.0)), [90]);
    assert_eq!(AppScale::offered(None, MIN).len(), CHOICES.len());
}

#[test]
fn a_saved_scale_that_no_longer_fits_falls_back_to_the_next_smaller_one() {
    let small = Some(Size::new(1366.0, 728.0));
    assert_eq!(AppScale::fitted(150, small, MIN).percent(), 110);
    assert_eq!(AppScale::fitted(100, small, MIN).percent(), 100);
    assert_eq!(AppScale::fitted(150, None, MIN).percent(), 150);
    let tiny = Some(Size::new(640.0, 480.0));
    assert_eq!(AppScale::fitted(125, tiny, MIN).percent(), 90);
}

#[test]
fn the_system_scale_places_a_window_and_both_scales_size_it() {
    // A 1920 wide display at 100% with a 2560 x 1440 one at 150% to its right.
    let displays = [
        (1.0, rect(0, 0, 1920, 1080)),
        (1.5, rect(1920, 0, 2560, 1440)),
    ];
    let content = Size::new(360.0, 180.0);
    for (percent, sizes) in [
        (100, [(360, 180), (540, 270)]),
        (150, [(540, 270), (810, 405)]),
    ] {
        for ((system, display), (width, height)) in displays.into_iter().zip(sizes) {
            let scales = Scales::new(system, scale(percent));
            let area = scales.area_points(display);
            let at = Point::new(area.x + 100.0, 100.0);
            assert_eq!(
                scales.physical_rect(at, content),
                rect(
                    display.x + (100.0 * system) as i32,
                    (100.0 * system) as i32,
                    width,
                    height
                ),
                "{percent}% at {system}"
            );
        }
    }
}

#[test]
fn a_moved_event_and_a_size_convert_by_the_interface_scale_alone() {
    let app = scale(150);
    // Physical (2100, 150) on a display at 150%: the event divides by 1.5 * 1.5.
    let event = Point::new(2100.0 / 2.25, 150.0 / 2.25);
    let points = app.moved_to(event);
    assert!((points.x - 1400.0).abs() < 0.01 && (points.y - 100.0).abs() < 0.01);
    let size = Size::new(360.0, 180.0);
    assert_eq!(app.to_points(size), Size::new(540.0, 270.0));
    assert_eq!(app.to_content(app.to_points(size)), size);
}

#[test]
fn centring_accounts_for_the_size_the_window_will_have() {
    let monitor = Size::new(1920.0, 1080.0);
    let window = Size::new(1000.0, 600.0);
    assert_eq!(
        scale(100).centred()(window, monitor),
        Point::new(460.0, 240.0)
    );
    assert_eq!(
        scale(150).centred()(window, monitor),
        Point::new(210.0, 90.0)
    );
}

#[test]
fn growing_is_pulled_back_only_from_edges_the_window_was_inside() {
    let area = Rectangle::new(Point::new(1280.0, 0.0), Size::new(1706.0, 920.0));
    let size = Size::new(360.0, 180.0);
    let grown = scale(150).to_points(size);
    let corner = Point::new(2626.0, 740.0);
    assert_eq!(
        keep_inside(corner, size, grown, area),
        Point::new(2446.0, 650.0)
    );
    // Room enough: nothing moves.
    let free = Point::new(1500.0, 100.0);
    assert_eq!(keep_inside(free, size, grown, area), free);
    // Left hanging over the right edge by the user: that axis stays.
    assert_eq!(
        keep_inside(Point::new(2900.0, 740.0), size, grown, area),
        Point::new(2900.0, 650.0)
    );
}

#[test]
fn the_main_window_stays_put_unless_a_larger_minimum_pushes_it_out() {
    let area = Rectangle::new(Point::ORIGIN, Size::new(1920.0, 1040.0));
    let min = scale(150).to_points(MIN);
    let large = Size::new(1600.0, 1000.0);
    let at = Point::new(300.0, 30.0);
    assert_eq!(refit(at, large, large, min, area), (at, large));
    let small = Size::new(1000.0, 700.0);
    assert_eq!(
        refit(Point::new(700.0, 200.0), small, small, min, area),
        (Point::new(480.0, 80.0), Size::new(1440.0, 960.0))
    );
}
