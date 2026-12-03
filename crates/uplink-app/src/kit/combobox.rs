//! Searchable select built on iced's `combo_box`.
//!
//! iced's widget already provides the overlay menu, Up/Down navigation that wraps at both ends,
//! Enter to pick the highlighted option and Escape to leave the field, all through a real
//! focusable text input, so it is wrapped rather than rebuilt. Tab and Shift+Tab move focus to
//! the neighbouring fields like any other input. This module adds owned state,
//! theme styling and a plain-substring match used for the empty-result hint.

use std::fmt::Display;

use iced::advanced::layout::{self, Layout};
use iced::advanced::text::Renderer as TextRenderer;
use iced::advanced::widget::{tree, Operation, Tree};
use iced::advanced::{mouse, overlay, renderer, Clipboard, Shell, Widget};
use iced::widget::{column, combo_box, text as text_widget, text_input};
use iced::{keyboard, Element, Event, Length, Rectangle, Size, Vector};

use crate::kit::focus_button::focus_button;
use crate::theme::{ButtonKind, Palette};

fn is_tab_press(event: &Event) -> bool {
    matches!(
        event,
        Event::Keyboard(keyboard::Event::KeyPressed {
            key: keyboard::Key::Named(keyboard::key::Named::Tab),
            ..
        })
    )
}

/// Makes the text input inside an iced `combo_box` a Tab stop.
///
/// iced 0.14's `ComboBox` does not forward `operate` to its text input, so `focus_next` and
/// `focus_previous` walk past it and keyboard users cannot reach the field. This wrapper reports
/// the inner input's focus state to the operation and delegates everything else untouched.
struct TabStop<'a, M> {
    content: Element<'a, M>,
}

impl<M> Widget<M, iced::Theme, iced::Renderer> for TabStop<'_, M> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::stateless()
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
        if let Some(input) = tree.children[0].children.first_mut() {
            let state = input
                .state
                .downcast_mut::<text_input::State<<iced::Renderer as TextRenderer>::Paragraph>>();
            operation.focusable(None, layout.bounds(), state);
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        // The combo box would spend Tab on stepping through its menu and keep focus; leaving
        // it unhandled lets the app move focus on (Up and Down still step through the menu).
        if is_tab_press(event) {
            return;
        }
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, M, iced::Theme, iced::Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, M: 'a> From<TabStop<'a, M>> for Element<'a, M> {
    fn from(stop: TabStop<'a, M>) -> Self {
        Element::new(stop)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ComboboxMessage<T> {
    Input(String),
    Selected(T),
    Closed,
    /// Offer typed text as a value (only meaningful with custom values allowed).
    Custom(String),
    /// Enter pressed outside the option menu.
    Submit,
}

pub struct ComboboxState<T> {
    options: combo_box::State<T>,
    selected: Option<T>,
    query: String,
    allow_custom: bool,
}

impl<T: Display + Clone + PartialEq> ComboboxState<T> {
    pub fn new(options: Vec<T>) -> Self {
        Self::with_selection(options, None)
    }

    pub fn with_selection(options: Vec<T>, selected: Option<T>) -> Self {
        Self {
            options: combo_box::State::with_selection(options, selected.as_ref()),
            selected,
            query: String::new(),
            allow_custom: false,
        }
    }

    /// Lets typed text that matches no option be committed as a value with Enter or the
    /// "Use" button; the owner turns it into a value through [`Self::custom_value`].
    pub fn allow_custom_value(mut self, allow: bool) -> Self {
        self.allow_custom = allow;
        self
    }

    pub fn allows_custom_value(&self) -> bool {
        self.allow_custom
    }

    /// The text to commit for `message`, when it asks for a custom value and one is allowed.
    /// `Submit` only qualifies while the typed text matches no option, so Enter on a listed
    /// option still picks that option.
    pub fn custom_value(&self, message: &ComboboxMessage<T>) -> Option<String> {
        if !self.allow_custom {
            return None;
        }
        let text = match message {
            ComboboxMessage::Custom(text) => text.trim(),
            ComboboxMessage::Submit if self.matching(&self.query).is_empty() => self.query.trim(),
            _ => return None,
        };
        (!text.is_empty()).then(|| text.to_owned())
    }

    /// Whether the empty-result hint offers committing the typed text.
    pub fn offers_custom_value(&self) -> bool {
        self.allow_custom && !self.query.trim().is_empty() && self.matching(&self.query).is_empty()
    }

    pub fn selected(&self) -> Option<&T> {
        self.selected.as_ref()
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn options(&self) -> &[T] {
        self.options.options()
    }

    /// Replaces the option list, keeping the selection (even when it is no longer listed).
    pub fn set_options(&mut self, options: Vec<T>) {
        self.options = combo_box::State::with_selection(options, self.selected.as_ref());
    }

    pub fn select(&mut self, value: Option<T>) {
        self.selected = value;
        self.query.clear();
    }

    /// Options whose text contains `query`, ignoring case; an empty query matches everything.
    pub fn matching(&self, query: &str) -> Vec<&T> {
        let needle = query.to_lowercase();
        self.options()
            .iter()
            .filter(|option| option.to_string().to_lowercase().contains(&needle))
            .collect()
    }

    pub fn update(&mut self, message: ComboboxMessage<T>) {
        match message {
            ComboboxMessage::Input(query) => self.query = query,
            ComboboxMessage::Selected(value) => self.select(Some(value)),
            ComboboxMessage::Closed | ComboboxMessage::Custom(_) => self.query.clear(),
            ComboboxMessage::Submit => {}
        }
    }
}

pub struct Combobox<'a, T> {
    state: &'a ComboboxState<T>,
    placeholder: String,
}

impl<'a, T: Display + Clone + PartialEq + 'static> Combobox<'a, T> {
    pub fn new(state: &'a ComboboxState<T>, placeholder: impl Into<String>) -> Self {
        Self {
            state,
            placeholder: placeholder.into(),
        }
    }

    pub fn view(self, p: Palette) -> Element<'a, ComboboxMessage<T>> {
        let input = combo_box(
            &self.state.options,
            &self.placeholder,
            self.state.selected.as_ref(),
            ComboboxMessage::Selected,
        )
        .on_input(ComboboxMessage::Input)
        .on_close(ComboboxMessage::Closed)
        .input_style(p.text_input())
        .menu_style(p.menu());

        let input: Element<'a, ComboboxMessage<T>> = TabStop {
            content: input.into(),
        }
        .into();
        let mut body = column![input].spacing(4);
        if self.state.offers_custom_value() {
            let text = self.state.query.trim().to_owned();
            body = body.push(
                focus_button(p, text_widget(format!("Use \"{text}\" as typed")).size(12))
                    .padding([3, 10])
                    .style(p.button(ButtonKind::Ghost))
                    .on_press(ComboboxMessage::Custom(text)),
            );
        } else if !self.state.query.is_empty() && self.state.matching(&self.state.query).is_empty()
        {
            body = body.push(text_widget("No matches").size(12).color(p.text_muted));
        }
        body.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> ComboboxState<String> {
        ComboboxState::new(
            ["CPU total", "cpu.core0", "Memory used", "Net eth0 rx"]
                .map(String::from)
                .to_vec(),
        )
    }

    #[test]
    fn matching_is_case_insensitive_substring() {
        let s = state();
        assert_eq!(s.matching("CPU").len(), 2);
        assert_eq!(s.matching("ETH0").len(), 1);
        assert_eq!(s.matching("core0")[0], "cpu.core0");
        assert!(s.matching("zzz").is_empty());
        assert_eq!(s.matching("").len(), 4);
    }

    #[test]
    fn selection_clears_the_query() {
        let mut s = state();
        s.update(ComboboxMessage::Input("mem".into()));
        assert_eq!(s.query(), "mem");
        s.update(ComboboxMessage::Selected("Memory used".into()));
        assert_eq!(s.selected().map(String::as_str), Some("Memory used"));
        assert_eq!(s.query(), "");
    }

    #[test]
    fn closing_discards_the_query_but_keeps_the_selection() {
        let mut s = ComboboxState::with_selection(
            vec!["a".to_owned(), "b".to_owned()],
            Some("b".to_owned()),
        );
        s.update(ComboboxMessage::Input("zz".into()));
        s.update(ComboboxMessage::Closed);
        assert_eq!(s.query(), "");
        assert_eq!(s.selected().map(String::as_str), Some("b"));
    }

    #[test]
    fn replacing_options_keeps_the_selection() {
        let mut s = ComboboxState::with_selection(vec!["a".to_owned()], Some("a".to_owned()));
        s.set_options(vec!["b".to_owned(), "c".to_owned()]);
        assert_eq!(s.options().len(), 2);
        assert_eq!(s.selected().map(String::as_str), Some("a"));
    }

    #[test]
    fn custom_values_are_off_by_default() {
        let mut s = state();
        s.update(ComboboxMessage::Input("zzz".into()));
        assert_eq!(s.custom_value(&ComboboxMessage::Submit), None);
        assert_eq!(s.custom_value(&ComboboxMessage::Custom("zzz".into())), None);
        assert!(!s.offers_custom_value());
    }

    #[test]
    fn enter_commits_typed_text_when_nothing_matches() {
        let mut s = state().allow_custom_value(true);
        s.update(ComboboxMessage::Input("  my.series ".into()));
        assert!(s.offers_custom_value());
        assert_eq!(
            s.custom_value(&ComboboxMessage::Submit).as_deref(),
            Some("my.series")
        );
        assert_eq!(
            s.custom_value(&ComboboxMessage::Custom(" other ".into()))
                .as_deref(),
            Some("other")
        );
        s.update(ComboboxMessage::Custom("other".into()));
        assert_eq!(s.query(), "");
    }

    #[test]
    fn enter_with_a_matching_option_leaves_the_pick_to_the_menu() {
        let mut s = state().allow_custom_value(true);
        s.update(ComboboxMessage::Input("mem".into()));
        assert!(!s.offers_custom_value());
        assert_eq!(s.custom_value(&ComboboxMessage::Submit), None);
        s.update(ComboboxMessage::Selected("Memory used".into()));
        assert_eq!(s.selected().map(String::as_str), Some("Memory used"));
    }

    #[test]
    fn blank_text_is_never_committed() {
        let mut s = state().allow_custom_value(true);
        s.update(ComboboxMessage::Input("   ".into()));
        assert_eq!(s.custom_value(&ComboboxMessage::Submit), None);
    }
}
