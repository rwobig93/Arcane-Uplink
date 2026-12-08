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
use iced::{Alignment, Background, Border, Element, Length, Size, Theme};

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
        (Some(size), Some(w)) => (
            Length::Fixed(size.width_for(w)),
            size.bounds().1,
            SIZED_MARGIN,
        ),
        (Some(size), None) => (Length::Fill, size.bounds().1, WINDOW_MARGIN),
        (None, _) => (Length::Fill, max_width, SIZED_MARGIN),
    }
}

/// Panel padding on each side.
const PANEL_PADDING: f32 = 22.0;
/// Gap between the header, body and footer.
const SECTION_SPACING: f32 = 14.0;
/// Scrim margin around a panel whose window width is known (see [`panel_sizing`]).
const SIZED_MARGIN: f32 = 24.0;
/// Title row height: the 18 px title and the close button.
const HEADER_HEIGHT: f32 = 32.0;
/// Button row height of a footer.
const FOOTER_HEIGHT: f32 = 40.0;
/// A capped body never gets smaller than this, so it stays usable in very short windows.
const MIN_BODY_HEIGHT: f32 = 120.0;

/// Tallest a dialog body may be in a window `window_height` tall so the header and footer stay
/// inside the window. Only the body scrolls beyond it.
pub fn body_max_height(window_height: f32, has_header: bool, has_footer: bool) -> f32 {
    let header = if has_header { HEADER_HEIGHT } else { 0.0 };
    let footer = if has_footer { FOOTER_HEIGHT } else { 0.0 };
    let gaps = f32::from(u8::from(has_header) + u8::from(has_footer));
    let chrome =
        2.0 * SIZED_MARGIN + 2.0 * PANEL_PADDING + header + footer + gaps * SECTION_SPACING;
    (window_height - chrome).max(MIN_BODY_HEIGHT)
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
    window_height: Option<f32>,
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
            window_height: None,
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

    /// Window size, when known: resolves the [`Self::size`] preset exactly and, for a dialog that
    /// is not [`Self::anchored`], caps the body (see [`body_max_height`]) so a tall body scrolls
    /// instead of pushing the footer out of the window. `None` keeps the uncapped layout.
    pub fn window_size(mut self, size: Option<Size>) -> Self {
        self.window_width = size.map(|s| s.width);
        self.window_height = size.map(|s| s.height);
        self
    }

    /// Message to dispatch when `source` asks to close, honouring [`Self::dismissible`].
    pub fn dismiss_message(&self, source: DismissSource) -> Option<M> {
        allows_dismiss(self.dismissible, source).then(|| self.on_close.clone())
    }

    pub fn view(self, p: Palette) -> Element<'a, M> {
        let scrim_close = self.dismiss_message(DismissSource::Scrim);
        let mut dialog = column![].spacing(SECTION_SPACING);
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
            let has_header = self.title.is_some() || self.dismissible;
            let body_cap = self
                .window_height
                .map(|h| body_max_height(h, has_header, self.footer.is_some()));
            dialog = match body_cap {
                Some(cap) => dialog.push(container(self.body).max_height(cap)),
                None => dialog.push(self.body),
            };
            if let Some(footer) = self.footer {
                dialog = dialog.push(footer);
            }
        }

        let (panel_width, max_width, margin) =
            panel_sizing(self.size, self.window_width, self.max_width);
        let panel = container(dialog)
            .padding(PANEL_PADDING)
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
    fn body_max_height_shrinks_with_the_window_and_keeps_a_floor() {
        let tall = body_max_height(1000.0, true, true);
        let short = body_max_height(600.0, true, true);
        assert_eq!(tall - short, 400.0);
        assert!(body_max_height(600.0, true, false) > short);
        assert!(body_max_height(600.0, false, true) > short);
        assert_eq!(body_max_height(100.0, true, true), MIN_BODY_HEIGHT);
        assert_eq!(body_max_height(0.0, false, false), MIN_BODY_HEIGHT);
        // 600 - 48 - 44 - 32 - 40 - 28
        assert_eq!(short, 408.0);
    }

    #[test]
    fn modal_builds_with_and_without_a_window_size() {
        for size in [
            None,
            Some(Size::new(1000.0, 300.0)),
            Some(Size::new(1000.0, 1200.0)),
        ] {
            let dialog = Modal::new(space(), body(Palette::default(), space()), Close)
                .title("Edit")
                .size(ModalSize::Standard)
                .window_size(size)
                .footer(space())
                .view(Palette::default());
            assert!(!dialog.as_widget().children().is_empty());
        }
    }

    #[test]
    fn window_size_sets_both_dimensions_and_none_clears_them() {
        let m = modal(true).window_size(Some(Size::new(800.0, 500.0)));
        assert_eq!(
            (m.window_width, m.window_height),
            (Some(800.0), Some(500.0))
        );
        let m = m.window_size(None);
        assert_eq!((m.window_width, m.window_height), (None, None));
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
