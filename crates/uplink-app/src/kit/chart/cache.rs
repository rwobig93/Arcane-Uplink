use std::cell::RefCell;
use std::fmt;

use iced::widget::canvas::{Cache, Frame, Geometry};
use iced::{Rectangle, Renderer, Size};

/// A [`Cache`] that clears itself whenever the key describing its contents changes.
///
/// Components pass everything their geometry depends on (data revision, eased values while
/// moving, colours) as the key, so settled charts reuse tessellated geometry with no manual
/// invalidation and moving ones redraw exactly when the picture changes.
pub struct KeyedCache<K> {
    cache: Cache,
    key: RefCell<Option<K>>,
}

impl<K> Default for KeyedCache<K> {
    fn default() -> Self {
        Self {
            cache: Cache::new(),
            key: RefCell::new(None),
        }
    }
}

impl<K> fmt::Debug for KeyedCache<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyedCache").finish_non_exhaustive()
    }
}

impl<K: PartialEq> KeyedCache<K> {
    pub fn draw(
        &self,
        renderer: &Renderer,
        size: Size,
        key: K,
        draw: impl FnOnce(&mut Frame),
    ) -> Geometry {
        self.draw_in(renderer, Rectangle::with_size(size), key, draw)
    }

    /// [`Self::draw`] for one part of a canvas. The software renderer repaints the whole of
    /// `bounds` when the key changes, so small parts keep a small change cheap.
    pub fn draw_in(
        &self,
        renderer: &Renderer,
        bounds: Rectangle,
        key: K,
        draw: impl FnOnce(&mut Frame),
    ) -> Geometry {
        let mut last = self.key.borrow_mut();
        if last.as_ref() != Some(&key) {
            self.cache.clear();
            *last = Some(key);
        }
        self.cache.draw_with_bounds(renderer, bounds, draw)
    }

    pub fn clear(&self) {
        self.cache.clear();
        self.key.borrow_mut().take();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use iced::advanced::graphics::geometry::Renderer as _;
    use iced::advanced::renderer::{Headless, Renderer as _};
    use iced::{Color, Point};

    use super::*;
    use crate::kit::modal::test_layout::Layouter;

    #[test]
    fn a_part_is_painted_only_within_its_bounds_and_only_when_it_changes() {
        let mut renderer = Layouter::new().0;
        let cache = KeyedCache::<u32>::default();
        let paints = Cell::new(0);
        let draw = |renderer: &Renderer, bounds: Rectangle, key| {
            cache.draw_in(renderer, bounds, key, |frame| {
                paints.set(paints.get() + 1);
                assert_eq!(frame.size(), bounds.size());
                frame.fill_rectangle(Point::ORIGIN, Size::new(40.0, 40.0), Color::WHITE);
            })
        };
        let bounds = Rectangle::new(Point::new(10.0, 10.0), Size::new(20.0, 10.0));

        draw(&renderer, bounds, 1);
        draw(&renderer, bounds, 1);
        assert_eq!(paints.get(), 1);
        draw(&renderer, bounds, 2);
        assert_eq!(paints.get(), 2, "a new key");
        let moved = bounds + iced::Vector::new(0.0, 10.0);
        let geometry = draw(&renderer, moved, 2);
        assert_eq!(paints.get(), 3, "new bounds");

        renderer.reset(Rectangle::with_size(Size::new(40.0, 40.0)));
        renderer.draw_geometry(geometry);
        let pixels = renderer.screenshot(iced::Size::new(40, 40), 1.0, Color::BLACK);
        let red_at = |x: usize, y: usize| pixels[(y * 40 + x) * 4];
        assert_eq!(red_at(15, 25), 255, "inside");
        for (x, y) in [(5, 25), (35, 25), (15, 15), (15, 35)] {
            assert_eq!(red_at(x, y), 0, "outside at {x},{y}");
        }
    }
}
