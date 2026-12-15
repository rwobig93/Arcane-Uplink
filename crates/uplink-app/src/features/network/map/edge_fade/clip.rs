//! Clips outlines to a rectangle by hand. Frame clipping is not honoured for vector geometry by
//! the software renderer, so a cell of the fade has to contain only geometry that lies inside it.

use iced::{Point, Rectangle};

/// The bounding box of `points` as `(min, max)`.
fn extent(points: &[Point]) -> (Point, Point) {
    let mut min = Point::new(f32::INFINITY, f32::INFINITY);
    let mut max = Point::new(f32::NEG_INFINITY, f32::NEG_INFINITY);
    for p in points {
        min = Point::new(min.x.min(p.x), min.y.min(p.y));
        max = Point::new(max.x.max(p.x), max.y.max(p.y));
    }
    (min, max)
}

enum Overlap {
    None,
    Inside,
    Partial,
}

fn overlap(points: &[Point], rect: Rectangle) -> Overlap {
    let (min, max) = extent(points);
    let (right, bottom) = (rect.x + rect.width, rect.y + rect.height);
    if max.x < rect.x || min.x > right || max.y < rect.y || min.y > bottom {
        Overlap::None
    } else if min.x >= rect.x && max.x <= right && min.y >= rect.y && max.y <= bottom {
        Overlap::Inside
    } else {
        Overlap::Partial
    }
}

/// The part of the closed polygon `ring` inside `rect` (Sutherland-Hodgman), empty when none
/// of it is. Edges that run along the rectangle border enclose no area, so an even-odd fill
/// of the result matches the clipped fill.
pub fn polygon(ring: &[Point], rect: Rectangle) -> Vec<Point> {
    match overlap(ring, rect) {
        Overlap::None => return Vec::new(),
        Overlap::Inside => return ring.to_vec(),
        Overlap::Partial => {}
    }
    let (right, bottom) = (rect.x + rect.width, rect.y + rect.height);
    let mut points = ring.to_vec();
    points = clip_side(&points, |p| p.x >= rect.x, |a, b| cross_x(a, b, rect.x));
    points = clip_side(&points, |p| p.x <= right, |a, b| cross_x(a, b, right));
    points = clip_side(&points, |p| p.y >= rect.y, |a, b| cross_y(a, b, rect.y));
    points = clip_side(&points, |p| p.y <= bottom, |a, b| cross_y(a, b, bottom));
    points
}

fn clip_side(
    points: &[Point],
    inside: impl Fn(Point) -> bool,
    cross: impl Fn(Point, Point) -> Point,
) -> Vec<Point> {
    let mut out = Vec::with_capacity(points.len());
    let Some(&last) = points.last() else {
        return out;
    };
    let mut previous = last;
    for &current in points {
        match (inside(previous), inside(current)) {
            (true, true) => out.push(current),
            (true, false) => out.push(cross(previous, current)),
            (false, true) => {
                out.push(cross(previous, current));
                out.push(current);
            }
            (false, false) => {}
        }
        previous = current;
    }
    out
}

fn cross_x(a: Point, b: Point, x: f32) -> Point {
    let t = (x - a.x) / (b.x - a.x);
    Point::new(x, a.y + (b.y - a.y) * t)
}

fn cross_y(a: Point, b: Point, y: f32) -> Point {
    let t = (y - a.y) / (b.y - a.y);
    Point::new(a.x + (b.x - a.x) * t, y)
}

/// The parts of the closed outline `ring` inside `rect`, as open runs: where the outline leaves
/// the rectangle a run ends, and none follows the rectangle border.
pub fn outline(ring: &[Point], rect: Rectangle) -> Vec<Vec<Point>> {
    match overlap(ring, rect) {
        Overlap::None => return Vec::new(),
        Overlap::Inside => {
            let mut run = ring.to_vec();
            if let Some(&first) = ring.first() {
                run.push(first);
            }
            return vec![run];
        }
        Overlap::Partial => {}
    }
    let mut runs: Vec<Vec<Point>> = Vec::new();
    let mut open = false;
    for (index, &from) in ring.iter().enumerate() {
        let to = ring[(index + 1) % ring.len()];
        let Some((a, b, whole_end)) = segment(from, to, rect) else {
            open = false;
            continue;
        };
        match runs.last_mut() {
            Some(run) if open => run.push(b),
            _ => runs.push(vec![a, b]),
        }
        open = whole_end;
    }
    runs
}

/// `from..to` cut to `rect` (Liang-Barsky) with whether the cut kept the end point.
fn segment(from: Point, to: Point, rect: Rectangle) -> Option<(Point, Point, bool)> {
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let (mut t0, mut t1) = (0.0_f32, 1.0_f32);
    let sides = [
        (-dx, from.x - rect.x),
        (dx, rect.x + rect.width - from.x),
        (-dy, from.y - rect.y),
        (dy, rect.y + rect.height - from.y),
    ];
    for (direction, room) in sides {
        if direction == 0.0 {
            if room < 0.0 {
                return None;
            }
            continue;
        }
        let t = room / direction;
        if direction < 0.0 {
            t0 = t0.max(t);
        } else {
            t1 = t1.min(t);
        }
        if t0 > t1 {
            return None;
        }
    }
    let at = |t: f32| Point::new(from.x + dx * t, from.y + dy * t);
    Some((at(t0), at(t1), t1 >= 1.0))
}

#[cfg(test)]
mod tests {
    use iced::Size;

    use super::*;

    const RECT: Rectangle = Rectangle::new(Point::new(10.0, 10.0), Size::new(20.0, 20.0));

    fn square(left: f32, top: f32, right: f32, bottom: f32) -> Vec<Point> {
        vec![
            Point::new(left, top),
            Point::new(right, top),
            Point::new(right, bottom),
            Point::new(left, bottom),
        ]
    }

    fn area(points: &[Point]) -> f32 {
        let mut twice = 0.0;
        for (i, a) in points.iter().enumerate() {
            let b = points[(i + 1) % points.len()];
            twice += a.x * b.y - b.x * a.y;
        }
        twice.abs() / 2.0
    }

    #[test]
    fn a_polygon_inside_is_kept_and_one_outside_is_dropped() {
        let inside = square(12.0, 12.0, 20.0, 20.0);
        assert_eq!(polygon(&inside, RECT), inside);
        assert!(polygon(&square(40.0, 40.0, 50.0, 50.0), RECT).is_empty());
    }

    #[test]
    fn a_polygon_overlapping_a_corner_is_cut_to_the_rectangle() {
        let clipped = polygon(&square(0.0, 0.0, 20.0, 20.0), RECT);
        assert!((area(&clipped) - 100.0).abs() < 1e-3, "{clipped:?}");
        assert!(clipped
            .iter()
            .all(|p| p.x >= 10.0 && p.y >= 10.0 && p.x <= 30.0 && p.y <= 30.0));
    }

    #[test]
    fn a_polygon_covering_the_rectangle_clips_to_all_of_it() {
        let clipped = polygon(&square(0.0, 0.0, 100.0, 100.0), RECT);
        assert!((area(&clipped) - 400.0).abs() < 1e-3);
    }

    #[test]
    fn a_concave_polygon_keeps_only_its_area_inside() {
        let c_shape = vec![
            Point::new(0.0, 0.0),
            Point::new(40.0, 0.0),
            Point::new(40.0, 10.0),
            Point::new(10.0, 10.0),
            Point::new(10.0, 30.0),
            Point::new(40.0, 30.0),
            Point::new(40.0, 40.0),
            Point::new(0.0, 40.0),
        ];
        let clipped = polygon(&c_shape, RECT);
        assert!(!clipped.is_empty());
        assert!(
            area(&clipped) < 1e-3,
            "the rectangle lies inside the C's opening: {}",
            area(&clipped)
        );
    }

    #[test]
    fn an_outline_inside_is_one_closed_run() {
        let runs = outline(&square(12.0, 12.0, 20.0, 20.0), RECT);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].len(), 5);
        assert_eq!(runs[0].first(), runs[0].last());
    }

    #[test]
    fn an_outline_leaving_the_rectangle_is_cut_into_runs_that_stay_inside() {
        let runs = outline(&square(20.0, 0.0, 50.0, 20.0), RECT);
        assert_eq!(runs.len(), 1, "{runs:?}");
        let run = &runs[0];
        assert!(run
            .iter()
            .all(|p| p.x >= 10.0 - 1e-3 && p.x <= 30.0 + 1e-3 && p.y >= 10.0 - 1e-3));
        assert!(run.iter().any(|p| (p.x - 30.0).abs() < 1e-3));
        assert!(run.iter().any(|p| (p.y - 10.0).abs() < 1e-3));

        let two = outline(&square(0.0, 12.0, 40.0, 14.0), RECT);
        assert_eq!(two.len(), 2, "enters twice: {two:?}");
    }

    #[test]
    fn an_outline_outside_has_no_runs() {
        assert!(outline(&square(40.0, 40.0, 50.0, 50.0), RECT).is_empty());
    }
}
