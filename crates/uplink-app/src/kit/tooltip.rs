//! Themed hover tooltip with a show delay.

use std::time::Duration;

use iced::Element;

use super::hover_label::HoverLabel;
use crate::theme::Palette;

pub use super::hover_label::Position;

/// Pause before the bubble appears, so passing the cursor over a control stays quiet.
pub const DEFAULT_DELAY: Duration = Duration::from_millis(450);

/// Widest the bubble grows before the label wraps.
pub const MAX_WIDTH: f32 = 300.0;

/// Space between the hovered widget and the bubble.
pub const GAP: f32 = 12.0;

pub struct Tooltip<'a, M> {
    content: Element<'a, M>,
    label: String,
    position: Position,
    delay: Duration,
}

impl<'a, M: 'a> Tooltip<'a, M> {
    pub fn new(content: impl Into<Element<'a, M>>, label: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            label: label.into(),
            position: Position::Right,
            delay: DEFAULT_DELAY,
        }
    }

    pub fn position(mut self, position: Position) -> Self {
        self.position = position;
        self
    }

    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    pub fn view(self, p: Palette) -> Element<'a, M> {
        HoverLabel::new(self.content, self.label, p)
            .position(self.position)
            .delay(self.delay)
            .into()
    }
}

#[cfg(test)]
mod tests {
    use iced::widget::text;

    use super::*;

    #[test]
    fn defaults_to_the_right_with_a_capped_width() {
        let tip = Tooltip::<()>::new(text("x"), "label");
        assert_eq!(tip.position, Position::Right);
        assert_eq!(MAX_WIDTH, 300.0);
        assert_eq!(GAP, 12.0);
    }
}
