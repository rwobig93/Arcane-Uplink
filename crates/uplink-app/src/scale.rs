//! The interface scale and the conversions between the units window geometry comes in.
//!
//! * content units: what views lay out in, and iced's window and monitor sizes. Physical pixels
//!   divided by the system scale times the interface scale.
//! * points: window positions, and every stored or compared rectangle. Physical pixels divided by
//!   the system scale alone, so the interface scale never moves them.
//!
//! iced_winit 0.14 applies the interface scale to sizes it is given or reports, to `set_min_size`
//! and to the position of `Moved` events, but not to `window::position`, `window::move_to`,
//! `window::scale_factor` or the position and minimum size a window is created with.

use iced::{Point, Rectangle, Size};
use uplink_host::widgets::desktop::DisplayRect;

/// The percentages Settings offers.
pub const CHOICES: [u16; 5] = [90, 100, 110, 125, 150];
pub const DEFAULT_PERCENT: u16 = 100;

/// How far (points) a window may stick out of an area and still count as inside it; converting
/// to physical pixels and back rounds by up to one.
const ROUNDING: f32 = 1.0;

/// The app's own scale factor, on top of the system's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AppScale(u16);

impl Default for AppScale {
    fn default() -> Self {
        Self(DEFAULT_PERCENT)
    }
}

impl AppScale {
    /// The offered scale nearest to `percent`.
    pub fn nearest(percent: f64) -> Self {
        let nearest = CHOICES
            .into_iter()
            .min_by(|a, b| {
                let off = |c: &u16| (f64::from(*c) - percent).abs();
                off(a).total_cmp(&off(b))
            })
            .unwrap_or(DEFAULT_PERCENT);
        Self(nearest)
    }

    /// The scales whose `min` window (content units) fits `screen` (points), all of them while
    /// the screen is unknown. The smallest stays offered on a screen too small for any.
    pub fn offered(screen: Option<Size>, min: Size) -> Vec<Self> {
        CHOICES
            .into_iter()
            .map(Self)
            .filter(|scale| {
                let needed = scale.to_points(min);
                scale.0 == CHOICES[0]
                    || screen.is_none_or(|screen| {
                        needed.width <= screen.width + ROUNDING
                            && needed.height <= screen.height + ROUNDING
                    })
            })
            .collect()
    }

    /// The scale to use for the saved `percent`: the largest offered one that is not above it.
    pub fn fitted(percent: u16, screen: Option<Size>, min: Size) -> Self {
        let wanted = Self::nearest(f64::from(percent));
        Self::offered(screen, min)
            .into_iter()
            .rfind(|scale| scale.0 <= wanted.0)
            .unwrap_or(Self(CHOICES[0]))
    }

    pub fn percent(self) -> u16 {
        self.0
    }

    pub fn factor(self) -> f32 {
        f32::from(self.0) / 100.0
    }

    /// A content size in points.
    pub fn to_points(self, size: Size) -> Size {
        Size::new(size.width * self.factor(), size.height * self.factor())
    }

    /// A size in points in content units.
    pub fn to_content(self, size: Size) -> Size {
        Size::new(size.width / self.factor(), size.height / self.factor())
    }

    /// A position given in content units (a `Moved` event, the pointer in a window) in points.
    pub fn moved_to(self, position: Point) -> Point {
        Point::new(position.x * self.factor(), position.y * self.factor())
    }

    /// The smallest scale's size of `content` in points: a window this large inside an area was
    /// put inside it, whichever scale it was placed at.
    pub fn smallest(content: Size) -> Size {
        Self(CHOICES[0]).to_points(content)
    }

    /// A creation position that centres the window on its monitor. `Position::Centered` centres
    /// the unscaled size.
    pub fn centred(self) -> fn(Size, Size) -> Point {
        fn at<const PERCENT: u16>(window: Size, monitor: Size) -> Point {
            let window = AppScale(PERCENT).to_points(window);
            Point::new(
                (monitor.width - window.width) / 2.0,
                (monitor.height - window.height) / 2.0,
            )
        }
        match self.0 {
            90 => at::<90>,
            110 => at::<110>,
            125 => at::<125>,
            150 => at::<150>,
            _ => at::<100>,
        }
    }
}

/// Where a window of `size` at `position` goes so that growing does not push it out of `area`
/// (all points). Each axis is pulled back only when a window of `reference` size at that position
/// was inside the area, so one the user left hanging over an edge stays there.
pub fn keep_inside(position: Point, reference: Size, size: Size, area: Rectangle) -> Point {
    let axis = |at: f32, reference: f32, len: f32, start: f32, room: f32| {
        let inside = at >= start - ROUNDING && at + reference <= start + room + ROUNDING;
        if inside && at + len > start + room + ROUNDING {
            (start + room - len).max(start)
        } else {
            at
        }
    };
    Point::new(
        axis(position.x, reference.width, size.width, area.x, area.width),
        axis(
            position.y,
            reference.height,
            size.height,
            area.y,
            area.height,
        ),
    )
}

/// Position and size (points) of a window the interface scale changed under: it keeps its pixels
/// (`now`) unless the larger minimum grew it past `before`, then it stays inside `area`.
pub fn refit(
    position: Point,
    before: Size,
    now: Size,
    min: Size,
    area: Rectangle,
) -> (Point, Size) {
    let size = Size::new(now.width.max(min.width), now.height.max(min.height));
    let grew = size.width > before.width + ROUNDING || size.height > before.height + ROUNDING;
    let position = if grew {
        keep_inside(position, before, size, area)
    } else {
        position
    };
    (position, size)
}

/// The two scales between a window and the screen, kept apart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scales {
    system: f32,
    app: AppScale,
}

impl Scales {
    /// `system` is what `window::scale_factor` reports.
    pub fn new(system: f32, app: AppScale) -> Self {
        let system = if system.is_finite() && system > 0.0 {
            system
        } else {
            1.0
        };
        Self { system, app }
    }

    pub fn system(self) -> f32 {
        self.system
    }

    /// A window at `position` (points) of `size` (content units) in physical pixels.
    pub fn physical_rect(self, position: Point, size: Size) -> DisplayRect {
        let size = self.app.to_points(size);
        DisplayRect {
            x: (position.x * self.system).round() as i32,
            y: (position.y * self.system).round() as i32,
            width: (size.width * self.system).round() as u32,
            height: (size.height * self.system).round() as u32,
        }
    }

    /// A physical rectangle in points.
    pub fn area_points(self, area: DisplayRect) -> Rectangle {
        Rectangle::new(
            Point::new(area.x as f32 / self.system, area.y as f32 / self.system),
            Size::new(
                area.width as f32 / self.system,
                area.height as f32 / self.system,
            ),
        )
    }
}

#[cfg(test)]
mod tests;
