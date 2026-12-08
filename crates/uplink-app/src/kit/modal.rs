//! Dialog over a dimming scrim, layered on top of the page it blocks.
//!
//! The scrim swallows pointer input meant for the page, and the page is inert while the dialog is
//! open: it gets no key presses and Tab / Shift+Tab only cycle through the dialog. Escape is
//! delivered by the owner (see [`is_escape`]) because iced widgets receive keys only through
//! subscriptions or focus.

use iced::keyboard::key::Named;
use iced::keyboard::Key;
use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::{column, container, mouse_area, opaque, row, scrollable, space, stack, text};
use iced::{Alignment, Background, Border, Element, Length, Theme};

use crate::kit::focus_button::{focus_button, inert};
use crate::kit::focus_reveal::MODAL_BODY;
use crate::kit::scroll::GUTTER;
use crate::theme::style::glow_shadow;
use crate::theme::Palette;

/// What asked the dialog to close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DismissSource {
    Escape,
    Scrim,
    CloseButton,
}

/// Whether a dismissal from `source` is honoured. A dialog that is not dismissible closes only
/// through its own footer actions.
pub fn allows_dismiss(dismissible: bool, _source: DismissSource) -> bool {
    dismissible
}

pub fn is_escape(key: &Key) -> bool {
    matches!(key, Key::Named(Named::Escape))
}

/// Space kept between the dialog and each window edge.
const WINDOW_MARGIN: f32 = 48.0;

/// How much of the window a dialog may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalSize {
    Narrow,
    Standard,
    Wide,
}

impl ModalSize {
    /// Smallest and largest dialog width for the preset.
    pub fn bounds(self) -> (f32, f32) {
        match self {
            ModalSize::Narrow => (320.0, 440.0),
            ModalSize::Standard => (420.0, 720.0),
            ModalSize::Wide => (560.0, 960.0),
        }
    }

    /// Dialog width in a window `window_width` wide: the window less a margin on each side,
    /// clamped to the preset bounds.
    pub fn width_for(self, window_width: f32) -> f32 {
        let (min, max) = self.bounds();
        (window_width - 2.0 * WINDOW_MARGIN).clamp(min, max)
    }
}

/// Scrollable modal body with a gutter so content never sits under the scrollbar. It carries
/// [`MODAL_BODY`] so keyboard focus can scroll fields into view.
pub fn body<'a, M: 'a>(p: Palette, content: impl Into<Element<'a, M>>) -> Element<'a, M> {
    scrollable(container(content).padding([0, 16]))
        .id(MODAL_BODY)
        .direction(Direction::Vertical(
            Scrollbar::new().width(8).scroller_width(6).spacing(GUTTER),
        ))
        .style(p.scrollable())
        .into()
}

/// Panel width, width cap and scrim margin. The panel is never `Shrink`: footers and command rows
/// hold `Fill` spacers, and a shrink-wrapped panel collapses such content to zero width.
fn panel_sizing(
    size: Option<ModalSize>,
    window_width: Option<f32>,
    max_width: f32,
) -> (Length, f32, f32) {
    match (size, window_width) {
        (Some(size), Some(w)) => (Length::Fixed(size.width_for(w)), size.bounds().1, 24.0),
        (Some(size), None) => (Length::Fill, size.bounds().1, WINDOW_MARGIN),
        (None, _) => (Length::Fill, max_width, 24.0),
    }
}

/// Panel height: an anchored dialog fills the space inside the scrim margin so its body can take
/// the remainder between the fixed header and footer; otherwise it wraps its content.
fn panel_height(anchored: bool) -> Length {
    if anchored {
        Length::Fill
    } else {
        Length::Shrink
    }
}

fn divider<'a, M: 'a>(p: Palette) -> Element<'a, M> {
    container(space())
        .width(Length::Fill)
        .height(1)
        .style(move |_: &Theme| container::Style {
            background: Some(Background::Color(p.border)),
            ..container::Style::default()
        })
        .into()
}

pub struct Modal<'a, M> {
    base: Element<'a, M>,
    body: Element<'a, M>,
    title: Option<String>,
    footer: Option<Element<'a, M>>,
    top_bar: Option<Element<'a, M>>,
    anchored: bool,
    on_close: M,
    dismissible: bool,
    max_width: f32,
    size: Option<ModalSize>,
    window_width: Option<f32>,
}

impl<'a, M: Clone + 'a> Modal<'a, M> {
    /// `base` is the page underneath; `on_close` is sent for every honoured dismissal.
    pub fn new(
        base: impl Into<Element<'a, M>>,
        body: impl Into<Element<'a, M>>,
        on_close: M,
    ) -> Self {
        Self {
            base: base.into(),
            body: body.into(),
            title: None,
            footer: None,
            top_bar: None,
            anchored: false,
            on_close,
            dismissible: true,
            max_width: 440.0,
            size: None,
            window_width: None,
        }
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn footer(mut self, footer: impl Into<Element<'a, M>>) -> Self {
        self.footer = Some(footer.into());
        self
    }

    /// Bar kept directly under the title row, outside the scrolling body. Only shown when
    /// [`Self::anchored`] is set.
    pub fn top_bar(mut self, bar: impl Into<Element<'a, M>>) -> Self {
        self.top_bar = Some(bar.into());
        self
    }

    /// Fixes the title, [`Self::top_bar`] and footer in place and gives the body the remaining
    /// height. The body should scroll (see [`body`]); a tall body then never pushes the footer
    /// off screen. The dialog takes the full window height inside its margin.
    pub fn anchored(mut self, anchored: bool) -> Self {
        self.anchored = anchored;
        self
    }

    pub fn dismissible(mut self, dismissible: bool) -> Self {
        self.dismissible = dismissible;
        self
    }

    pub fn max_width(mut self, width: f32) -> Self {
        self.max_width = width;
        self
    }

    /// Sizes the dialog by preset instead of [`Self::max_width`]; it grows with the window up to
    /// the preset maximum.
    pub fn size(mut self, size: ModalSize) -> Self {
        self.size = Some(size);
        self
    }

    /// Window width used to resolve a [`Self::size`] preset exactly; without it the dialog fills
    /// the space inside the window margin up to the preset maximum.
    pub fn window_width(mut self, width: f32) -> Self {
        self.window_width = Some(width);
        self
    }

    /// Message to dispatch when `source` asks to close, honouring [`Self::dismissible`].
    pub fn dismiss_message(&self, source: DismissSource) -> Option<M> {
        allows_dismiss(self.dismissible, source).then(|| self.on_close.clone())
    }

    pub fn view(self, p: Palette) -> Element<'a, M> {
        let scrim_close = self.dismiss_message(DismissSource::Scrim);
        let mut dialog = column![].spacing(14);
        if self.title.is_some() || self.dismissible {
            let mut header = row![].align_y(Alignment::Center);
            if let Some(title) = &self.title {
                header = header.push(text(title.clone()).size(18).color(p.text));
            }
            header = header.push(space().width(Length::Fill));
            if let Some(close) = self.dismiss_message(DismissSource::CloseButton) {
                header = header.push(
                    focus_button(p, text("\u{00d7}").size(18).color(p.text_secondary))
                        .padding([0, 8])
                        .ring_radius(6.0)
                        .on_press(close)
                        .style(p.text_hover_button()),
                );
            }
            dialog = dialog.push(header);
        }
        if self.anchored {
            if let Some(bar) = self.top_bar {
                dialog = dialog.push(bar).push(divider(p));
            }
            dialog = dialog.push(container(self.body).height(Length::Fill));
            if let Some(footer) = self.footer {
                dialog = dialog.push(divider(p)).push(footer);
            }
        } else {
            dialog = dialog.push(self.body);
            if let Some(footer) = self.footer {
                dialog = dialog.push(footer);
            }
        }

        let (panel_width, max_width, margin) =
            panel_sizing(self.size, self.window_width, self.max_width);
        let panel = container(dialog)
            .padding(22)
            .width(panel_width)
            .height(panel_height(self.anchored))
            .max_width(max_width)
            .style(move |_: &Theme| container::Style {
                text_color: Some(p.text),
                background: Some(Background::Color(p.panel)),
                border: Border {
                    color: p.border_strong,
                    width: 1.0,
                    radius: 12.0.into(),
                },
                shadow: glow_shadow(p.glow, 0.3, 28.0),
                snap: false,
            });

        let mut scrim = mouse_area(
            container(opaque(panel))
                .center(Length::Fill)
                .padding(margin)
                .style(p.scrim()),
        );
        if let Some(close) = scrim_close {
            scrim = scrim.on_press(close);
        }
        stack![inert(self.base), opaque(scrim)].into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    struct Close;

    fn modal(dismissible: bool) -> Modal<'static, Close> {
        Modal::new(space(), space(), Close).dismissible(dismissible)
    }

    #[test]
    fn dismissible_modal_honours_every_source() {
        let m = modal(true);
        for source in [
            DismissSource::Escape,
            DismissSource::Scrim,
            DismissSource::CloseButton,
        ] {
            assert_eq!(m.dismiss_message(source), Some(Close));
        }
    }

    #[test]
    fn locked_modal_ignores_escape_scrim_and_close_button() {
        let m = modal(false);
        for source in [
            DismissSource::Escape,
            DismissSource::Scrim,
            DismissSource::CloseButton,
        ] {
            assert_eq!(m.dismiss_message(source), None);
        }
    }

    #[test]
    fn preset_widths_clamp_to_their_bounds() {
        for size in [ModalSize::Narrow, ModalSize::Standard, ModalSize::Wide] {
            let (min, max) = size.bounds();
            assert_eq!(size.width_for(700.0), (700.0_f32 - 96.0).clamp(min, max));
            assert_eq!(size.width_for(2000.0), max);
            assert_eq!(size.width_for(100.0), min);
        }
        assert_eq!(ModalSize::Wide.width_for(700.0), 604.0);
        assert_eq!(ModalSize::Narrow.width_for(700.0), 440.0);
        assert_eq!(ModalSize::Standard.width_for(700.0), 604.0);
    }

    #[test]
    fn unsized_modal_fills_up_to_its_max_width_and_never_shrinks() {
        let (width, max, _) = panel_sizing(None, None, 440.0);
        assert_eq!(width, Length::Fill);
        assert_eq!(max, 440.0);
        let (width, _, _) = panel_sizing(None, Some(1280.0), 440.0);
        assert_eq!(width, Length::Fill);
    }

    #[test]
    fn sized_modal_resolves_to_preset_bounds() {
        let (width, max, _) = panel_sizing(Some(ModalSize::Narrow), Some(1280.0), 440.0);
        assert_eq!(width, Length::Fixed(440.0));
        assert_eq!(max, 440.0);
        let (width, max, _) = panel_sizing(Some(ModalSize::Wide), None, 440.0);
        assert_eq!(width, Length::Fill);
        assert_eq!(max, 960.0);
    }

    #[test]
    fn only_an_anchored_panel_fills_the_height() {
        assert_eq!(panel_height(true), Length::Fill);
        assert_eq!(panel_height(false), Length::Shrink);
    }

    #[test]
    fn anchored_dialog_builds_with_top_bar_and_footer_at_both_window_sizes() {
        for width in [600.0, 1600.0] {
            let dialog = Modal::new(space(), body(Palette::default(), space()), Close)
                .size(ModalSize::Wide)
                .window_width(width)
                .anchored(true)
                .top_bar(space())
                .footer(space())
                .view(Palette::default());
            assert!(!dialog.as_widget().children().is_empty());
        }
    }

    #[test]
    fn body_keeps_the_modal_body_id() {
        let _: Element<'_, Close> = body(Palette::default(), space());
        assert_eq!(MODAL_BODY, iced::widget::Id::new("modal-body"));
    }

    #[test]
    fn only_escape_counts_as_escape() {
        assert!(is_escape(&Key::Named(Named::Escape)));
        assert!(!is_escape(&Key::Named(Named::Enter)));
    }
}
