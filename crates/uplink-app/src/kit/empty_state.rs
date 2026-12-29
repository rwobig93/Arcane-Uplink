//! Standard "nothing to show" placeholder for panels, tables and charts.

use iced::widget::{column, container, text};
use iced::{Alignment, Element, Length};

use crate::kit::form::action_button;
use crate::theme::{ButtonKind, Palette};

enum Action<'a, M> {
    Element(Element<'a, M>),
    Button {
        label: String,
        kind: ButtonKind,
        message: M,
    },
}

/// Longer descriptions wrap at this width.
const DESCRIPTION_WIDTH: f32 = 560.0;

pub struct EmptyState<'a, M> {
    icon: Option<Element<'a, M>>,
    title: String,
    description: Option<String>,
    action: Option<Action<'a, M>>,
}

impl<'a, M: 'a> EmptyState<'a, M> {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            icon: None,
            title: title.into(),
            description: None,
            action: None,
        }
    }

    pub fn icon(mut self, icon: impl Into<Element<'a, M>>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Custom action content. Prefer [`Self::action_button`], which is keyboard focusable.
    pub fn action(mut self, action: impl Into<Element<'a, M>>) -> Self {
        self.action = Some(Action::Element(action.into()));
        self
    }

    /// A standard action button below the text.
    pub fn action_button(mut self, label: impl Into<String>, kind: ButtonKind, message: M) -> Self {
        self.action = Some(Action::Button {
            label: label.into(),
            kind,
            message,
        });
        self
    }
}

impl<'a, M: Clone + 'a> EmptyState<'a, M> {
    pub fn view(self, p: Palette) -> Element<'a, M> {
        let mut body = column![].spacing(8).align_x(Alignment::Center);
        if let Some(icon) = self.icon {
            body = body.push(icon);
        }
        body = body.push(text(self.title).size(16).color(p.text));
        if let Some(description) = self.description {
            let description = text(description)
                .size(13)
                .color(p.text_secondary)
                .width(Length::Fill)
                .align_x(Alignment::Center);
            body = body.push(container(description).max_width(DESCRIPTION_WIDTH));
        }
        match self.action {
            Some(Action::Element(action)) => body = body.push(action),
            Some(Action::Button {
                label,
                kind,
                message,
            }) => body = body.push(action_button(p, label, kind, Some(message))),
            None => {}
        }
        container(body).padding(24).center_x(Length::Fill).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::modal::test_layout::height_of;

    #[test]
    fn a_long_description_wraps_in_a_wide_panel() {
        let height = |description: &str| {
            height_of(
                EmptyState::<()>::new("Title")
                    .description(description)
                    .view(Palette::default()),
                1400.0,
            )
        };
        let long = "To see what uses disk space, install another package. ".repeat(3);
        assert!(height(&long) > height("Short."));
    }
}
