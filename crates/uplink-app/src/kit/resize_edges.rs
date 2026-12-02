//! Kit component: invisible resize zones along the edge of a frameless window.

use iced::widget::{column, mouse_area, row, space};
use iced::window::Direction;
use iced::{mouse, Element, Length, Point, Size};

/// Default thickness of the edge zones in logical pixels.
pub const GRIP: f32 = 6.0;

/// Maps a point inside a window of `size` to the resize direction of the zone under it.
///
/// Mirrors the layout [`ResizeEdges::view`] draws: corners are `2 * grip` wide and `grip` tall,
/// side zones span the rows between the top and bottom bands.
pub fn hit_zone(point: Point, size: Size, grip: f32) -> Option<Direction> {
    if point.x < 0.0 || point.y < 0.0 || point.x >= size.width || point.y >= size.height {
        return None;
    }
    let left = point.x < grip * 2.0;
    let right = point.x >= size.width - grip * 2.0;
    if point.y < grip {
        return Some(match (left, right) {
            (true, _) => Direction::NorthWest,
            (_, true) => Direction::NorthEast,
            _ => Direction::North,
        });
    }
    if point.y >= size.height - grip {
        return Some(match (left, right) {
            (true, _) => Direction::SouthWest,
            (_, true) => Direction::SouthEast,
            _ => Direction::South,
        });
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
    enabled: bool,
}

impl<M: Clone + 'static> ResizeEdges<M> {
    pub fn new(on_resize: impl Fn(Direction) -> M + 'static) -> Self {
        Self {
            on_resize: Box::new(on_resize),
            grip: GRIP,
            enabled: true,
        }
    }

    pub fn grip(mut self, grip: f32) -> Self {
        self.grip = grip;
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
        let zone = |w: Length, h: Length, direction: Direction| {
            mouse_area(space().width(w).height(h))
                .on_press((self.on_resize)(direction))
                .interaction(interaction(direction))
        };
        let corner = |direction| zone(Length::Fixed(grip * 2.0), Length::Fixed(grip), direction);
        let band = |left, mid, right| {
            row![
                corner(left),
                zone(Length::Fill, Length::Fixed(grip), mid),
                corner(right),
            ]
        };
        let middle = row![
            zone(Length::Fixed(grip), Length::Fill, Direction::West),
            space().width(Length::Fill),
            zone(Length::Fixed(grip), Length::Fill, Direction::East),
        ]
        .height(Length::Fill);
        column![
            band(Direction::NorthWest, Direction::North, Direction::NorthEast),
            middle,
            band(Direction::SouthWest, Direction::South, Direction::SouthEast),
        ]
        .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: Size = Size::new(400.0, 300.0);

    fn zone(x: f32, y: f32) -> Option<String> {
        hit_zone(Point::new(x, y), SIZE, GRIP).map(|d| format!("{d:?}"))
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
