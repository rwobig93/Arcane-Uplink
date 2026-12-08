//! Kit component: invisible resize zones along the edge of a frameless window.

use iced::widget::{column, mouse_area, row, space, stack};
use iced::window::Direction;
use iced::{mouse, Element, Length, Point, Size};

/// Default thickness of the edge zones in logical pixels.
pub const GRIP: f32 = 6.0;

/// Size of each corner zone. Square corners use `2 * grip` by `grip`; rounded corners grow the
/// zone past the arc's midpoint (`radius * (1 - 1/sqrt 2)` in from each edge) by one grip, so a
/// diagonal grip stays reachable inside the clipped window shape.
pub fn corner_zone(grip: f32, radius: f32) -> Size {
    let square = Size::new(grip * 2.0, grip);
    if radius <= 0.0 {
        return square;
    }
    let reach = grip + radius * (1.0 - std::f32::consts::FRAC_1_SQRT_2);
    Size::new(square.width.max(reach), square.height.max(reach))
}

/// Maps a point inside a window of `size` to the resize direction of the zone under it.
///
/// Mirrors the layout [`ResizeEdges::view`] draws: the [`corner_zone`]s win over the edges, the
/// top and bottom bands are `grip` tall and the side zones span the rows between them.
pub fn hit_zone(point: Point, size: Size, grip: f32, radius: f32) -> Option<Direction> {
    if point.x < 0.0 || point.y < 0.0 || point.x >= size.width || point.y >= size.height {
        return None;
    }
    let corner = corner_zone(grip, radius);
    let left = point.x < corner.width;
    let right = point.x >= size.width - corner.width;
    let top = point.y < corner.height;
    let bottom = point.y >= size.height - corner.height;
    match (left, right, top, bottom) {
        (true, _, true, _) => return Some(Direction::NorthWest),
        (_, true, true, _) => return Some(Direction::NorthEast),
        (true, _, _, true) => return Some(Direction::SouthWest),
        (_, true, _, true) => return Some(Direction::SouthEast),
        _ => {}
    }
    if point.y < grip {
        return Some(Direction::North);
    }
    if point.y >= size.height - grip {
        return Some(Direction::South);
    }
    if point.x < grip {
        Some(Direction::West)
    } else if point.x >= size.width - grip {
        Some(Direction::East)
    } else {
        None
    }
}

/// Cursor shown over the zone for `direction`.
pub fn interaction(direction: Direction) -> mouse::Interaction {
    match direction {
        Direction::North | Direction::South => mouse::Interaction::ResizingVertically,
        Direction::East | Direction::West => mouse::Interaction::ResizingHorizontally,
        Direction::NorthWest | Direction::SouthEast => mouse::Interaction::ResizingDiagonallyDown,
        Direction::NorthEast | Direction::SouthWest => mouse::Interaction::ResizingDiagonallyUp,
    }
}

/// Overlay of eight resize zones; put it on top of the window content in a `stack`.
pub struct ResizeEdges<M> {
    on_resize: Box<dyn Fn(Direction) -> M>,
    grip: f32,
    radius: f32,
    enabled: bool,
}

impl<M: Clone + 'static> ResizeEdges<M> {
    pub fn new(on_resize: impl Fn(Direction) -> M + 'static) -> Self {
        Self {
            on_resize: Box::new(on_resize),
            grip: GRIP,
            radius: 0.0,
            enabled: true,
        }
    }

    pub fn grip(mut self, grip: f32) -> Self {
        self.grip = grip;
        self
    }

    /// Logical radius the window's corners are clipped to; widens the corner zones to match.
    pub fn corner_radius(mut self, radius: f32) -> Self {
        self.radius = radius;
        self
    }

    /// A maximised window cannot be resized by its edges; disabled edges render nothing.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn view<'a>(self) -> Element<'a, M> {
        if !self.enabled {
            return space().width(0).height(0).into();
        }
        let grip = self.grip;
        let size = corner_zone(grip, self.radius);
        let zone = |w: Length, h: Length, direction: Direction| {
            mouse_area(space().width(w).height(h))
                .on_press((self.on_resize)(direction))
                .interaction(interaction(direction))
        };
        let corner = |direction, height: f32| {
            zone(Length::Fixed(size.width), Length::Fixed(height), direction)
        };
        let band = |left, mid, right| {
            row![
                corner(left, grip),
                zone(Length::Fill, Length::Fixed(grip), mid),
                corner(right, grip),
            ]
        };
        let middle = row![
            zone(Length::Fixed(grip), Length::Fill, Direction::West),
            space().width(Length::Fill),
            zone(Length::Fixed(grip), Length::Fill, Direction::East),
        ]
        .height(Length::Fill);
        let edges = column![
            band(Direction::NorthWest, Direction::North, Direction::NorthEast),
            middle,
            band(Direction::SouthWest, Direction::South, Direction::SouthEast),
        ];
        if size.height <= grip {
            return edges.into();
        }
        // Corners taller than the bands sit in their own layer above the side zones.
        let pair = |left, right| {
            row![
                corner(left, size.height),
                space().width(Length::Fill),
                corner(right, size.height),
            ]
        };
        let corners = column![
            pair(Direction::NorthWest, Direction::NorthEast),
            space().height(Length::Fill),
            pair(Direction::SouthWest, Direction::SouthEast),
        ];
        stack![edges, corners].into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: Size = Size::new(400.0, 300.0);

    fn zone(x: f32, y: f32) -> Option<String> {
        hit_zone(Point::new(x, y), SIZE, GRIP, 0.0).map(|d| format!("{d:?}"))
    }

    #[test]
    fn maps_all_eight_zones() {
        assert_eq!(zone(2.0, 2.0), Some("NorthWest".to_owned()));
        assert_eq!(zone(200.0, 2.0), Some("North".to_owned()));
        assert_eq!(zone(398.0, 2.0), Some("NorthEast".to_owned()));
        assert_eq!(zone(2.0, 150.0), Some("West".to_owned()));
        assert_eq!(zone(398.0, 150.0), Some("East".to_owned()));
        assert_eq!(zone(2.0, 298.0), Some("SouthWest".to_owned()));
        assert_eq!(zone(200.0, 298.0), Some("South".to_owned()));
        assert_eq!(zone(398.0, 298.0), Some("SouthEast".to_owned()));
    }

    #[test]
    fn interior_and_outside_hit_nothing() {
        assert_eq!(zone(200.0, 150.0), None);
        assert_eq!(zone(7.0, 150.0), None);
        assert_eq!(zone(-1.0, 5.0), None);
        assert_eq!(zone(400.0, 5.0), None);
    }

    #[test]
    fn corner_band_boundaries() {
        assert_eq!(zone(3.0, 7.0), Some("West".to_owned()));
        assert_eq!(zone(11.0, 3.0), Some("NorthWest".to_owned()));
        assert_eq!(zone(13.0, 3.0), Some("North".to_owned()));
    }

    #[test]
    fn rounded_corners_widen_the_corner_zones_past_the_arc() {
        assert_eq!(corner_zone(GRIP, 0.0), Size::new(12.0, 6.0));
        let small = corner_zone(GRIP, 4.0);
        assert_eq!(small.width, 12.0);
        assert!((small.height - 7.17).abs() < 0.01, "{small:?}");
        let large = corner_zone(GRIP, 24.0);
        assert!((large.width - 13.03).abs() < 0.01, "{large:?}");
        assert_eq!(large.width, large.height);
    }

    #[test]
    fn rounded_corner_zones_cover_points_inside_the_arc() {
        let rounded =
            |x: f32, y: f32| hit_zone(Point::new(x, y), SIZE, GRIP, 24.0).map(|d| format!("{d:?}"));
        // Just inside the arc's midpoint (7, 7): no zone at all with square corners.
        assert_eq!(zone(9.0, 9.0), None);
        assert_eq!(rounded(9.0, 9.0), Some("NorthWest".to_owned()));
        assert_eq!(rounded(3.0, 12.0), Some("NorthWest".to_owned()));
        assert_eq!(rounded(390.0, 290.0), Some("SouthEast".to_owned()));
        assert_eq!(rounded(14.0, 3.0), Some("North".to_owned()));
        assert_eq!(rounded(3.0, 14.0), Some("West".to_owned()));
        assert_eq!(rounded(14.0, 14.0), None);
    }

    #[test]
    fn cursors_match_axes() {
        assert_eq!(
            interaction(Direction::North),
            mouse::Interaction::ResizingVertically
        );
        assert_eq!(
            interaction(Direction::West),
            mouse::Interaction::ResizingHorizontally
        );
        assert_eq!(
            interaction(Direction::NorthEast),
            mouse::Interaction::ResizingDiagonallyUp
        );
    }
}
