//! Standard "nothing to show" placeholder for panels, tables and charts.

use iced::widget::{column, container, text};
use iced::{Alignment, Element, Length};

use crate::theme::Palette;

pub struct EmptyState<'a, M> {
    icon: Option<Element<'a, M>>,
    title: String,
    description: Option<String>,
    action: Option<Element<'a, M>>,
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

    pub fn action(mut self, action: impl Into<Element<'a, M>>) -> Self {
        self.action = Some(action.into());
        self
    }

    pub fn view(self, p: Palette) -> Element<'a, M> {
        let mut body = column![].spacing(8).align_x(Alignment::Center);
        if let Some(icon) = self.icon {
            body = body.push(icon);
        }
        body = body.push(text(self.title).size(16).color(p.text));
        if let Some(description) = self.description {
            body = body.push(text(description).size(13).color(p.text_secondary));
        }
        if let Some(action) = self.action {
            body = body.push(action);
        }
        container(body).padding(24).center_x(Length::Fill).into()
    }
}
