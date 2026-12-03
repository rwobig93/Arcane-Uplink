use std::ops::Range;

use iced::{Point, Rectangle, Size};
use uplink_proto::query::{TimeRange, UnixMs};

/// Index of the sample nearest to `x` among `xs[range]`; ties pick the earlier sample.
pub fn nearest_index(xs: &[UnixMs], range: Range<usize>, x: UnixMs) -> Option<usize> {
    let slice = xs.get(range.clone())?;
    if slice.is_empty() {
        return None;
    }
    let i = slice.partition_point(|&v| v < x);
    let best = match (i.checked_sub(1), (i < slice.len()).then_some(i)) {
        (Some(before), Some(after)) => {
            if x - slice[before] <= slice[after] - x {
                before
            } else {
                after
            }
        }
        (Some(before), None) => before,
        (None, Some(after)) => after,
        (None, None) => return None,
    };
    Some(range.start + best)
}

/// Indices of samples strictly inside `window`.
pub fn in_window(xs: &[UnixMs], window: TimeRange) -> Range<usize> {
    let lo = xs.partition_point(|&x| x < window.start_unix_ms);
    let hi = xs.partition_point(|&x| x < window.end_unix_ms);
    lo..hi.max(lo)
}

/// Places a tooltip box beside the cursor, flipping to the other side and clamping so it
/// stays inside `area`.
pub fn tooltip_origin(cursor: Point, size: Size, area: Rectangle) -> Point {
    const OFFSET: f32 = 14.0;
    let mut x = cursor.x + OFFSET;
    if x + size.width > area.x + area.width {
        x = cursor.x - OFFSET - size.width;
    }
    let mut y = cursor.y + OFFSET;
    if y + size.height > area.y + area.height {
        y = cursor.y - OFFSET - size.height;
    }
    Point::new(
        x.clamp(area.x, (area.x + area.width - size.width).max(area.x)),
        y.clamp(area.y, (area.y + area.height - size.height).max(area.y)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_picks_closest_sample() {
        let xs = [0, 10, 20, 30, 40];
        assert_eq!(nearest_index(&xs, 0..5, 14), Some(1));
        assert_eq!(nearest_index(&xs, 0..5, 16), Some(2));
        assert_eq!(
            nearest_index(&xs, 0..5, 15),
            Some(1),
            "ties pick the earlier sample"
        );
        assert_eq!(nearest_index(&xs, 0..5, -100), Some(0));
        assert_eq!(nearest_index(&xs, 0..5, 999), Some(4));
        assert_eq!(nearest_index(&xs, 0..5, 30), Some(3));
    }

    #[test]
    fn nearest_respects_range() {
        let xs = [0, 10, 20, 30, 40];
        assert_eq!(nearest_index(&xs, 2..4, 0), Some(2));
        assert_eq!(nearest_index(&xs, 2..4, 100), Some(3));
        assert_eq!(nearest_index(&xs, 2..2, 20), None);
        assert_eq!(nearest_index(&[], 0..0, 20), None);
    }

    #[test]
    fn window_indices_exclude_neighbours() {
        let xs = [0, 10, 20, 30, 40];
        assert_eq!(in_window(&xs, TimeRange::new(5, 35)), 1..4);
        assert_eq!(in_window(&xs, TimeRange::new(41, 50)), 5..5);
    }

    #[test]
    fn tooltip_flips_at_edges() {
        let area = Rectangle::new(Point::ORIGIN, Size::new(200.0, 100.0));
        let size = Size::new(80.0, 40.0);
        assert_eq!(
            tooltip_origin(Point::new(10.0, 10.0), size, area),
            Point::new(24.0, 24.0)
        );
        let flipped = tooltip_origin(Point::new(190.0, 90.0), size, area);
        assert_eq!(flipped, Point::new(96.0, 36.0));
    }
}
