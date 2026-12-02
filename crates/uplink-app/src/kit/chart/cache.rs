use std::cell::RefCell;
use std::fmt;

use iced::widget::canvas::{Cache, Frame, Geometry};
use iced::{Renderer, Size};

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
        let mut last = self.key.borrow_mut();
        if last.as_ref() != Some(&key) {
            self.cache.clear();
            *last = Some(key);
        }
        self.cache.draw(renderer, size, draw)
    }

    pub fn clear(&self) {
        self.cache.clear();
        self.key.borrow_mut().take();
    }
}
