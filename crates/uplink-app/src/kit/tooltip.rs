//! Themed hover tooltip with a show delay.

use std::time::Duration;

use iced::widget::{container, text, tooltip};
use iced::Element;

use crate::theme::Palette;

pub use iced::widget::tooltip::Position;

/// Pause before the bubble appears, so passing the cursor over a control stays quiet.
pub const DEFAULT_DELAY: Duration = Duration::from_millis(450);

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
            position: Position::Bottom,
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
        let bubble = container(text(self.label).size(12).color(p.text))
            .padding([4, 8])
            .style(p.tooltip());
        tooltip(self.content, bubble, self.position)
            .gap(6)
            .delay(self.delay)
            .snap_within_viewport(true)
            .into()
    }
}
