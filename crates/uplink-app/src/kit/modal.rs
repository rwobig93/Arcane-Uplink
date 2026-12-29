//! Dialog over a dimming scrim, layered on top of the page it blocks.
//!
//! The scrim swallows pointer input meant for the page, and the page is inert while the dialog is
//! open: it gets no key presses. Tab / Shift+Tab only cycle through the dialog, including past
//! controls outside the page that hosts it. Escape is delivered by the owner (see
//! [`escape_pressed`]) because iced widgets receive keys only through subscriptions or focus.

use iced::advanced::text::{Paragraph as _, Renderer as TextRenderer, Text};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{layout, mouse, renderer};
use iced::event::{Event, Status};
use iced::keyboard::key::Named;
use iced::keyboard::{self, Key};
use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::text::{LineHeight, Wrapping};
use iced::widget::{column, container, mouse_area, opaque, row, scrollable, space, stack, text};
use iced::{
    alignment, Alignment, Background, Border, Color, Element, Length, Pixels, Rectangle, Size,
    Theme,
};

use crate::format::text::truncate_chars;
use crate::kit::focus_button::{focus_button, inert, inert_when, modal_panel};
use crate::kit::focus_reveal::MODAL_BODY;
use crate::kit::scroll::GUTTER;
use crate::kit::tooltip::{Position, Tooltip};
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

/// Whether `event` is an Escape press meant for the open dialog. One that closed a dropdown menu
/// is captured and is not; one that a text field in the dialog used to lose focus still is.
pub fn escape_pressed(event: &Event, status: Status) -> bool {
    status == Status::Ignored
        && matches!(
            event,
            Event::Keyboard(keyboard::Event::KeyPressed { key, .. }) if is_escape(key)
        )
}

/// The base of a dialog the shell draws: it only spans the window the shell layers it over.
pub fn blank<'a, M: 'a>() -> Element<'a, M> {
    space().width(Length::Fill).height(Length::Fill).into()
}

/// The dialogs a screen hands to the shell, bottom to top; each blocks the ones under it. Every
/// layer keeps its place whether it is open or not, so opening one over another leaves the
/// scroll offsets and keyboard focus of the lower one alone.
pub fn layers<'a, M: 'a, const N: usize>(
    dialogs: [Option<Element<'a, M>>; N],
) -> Option<Element<'a, M>> {
    let top = dialogs.iter().rposition(Option::is_some)?;
    let layers = dialogs
        .into_iter()
        .enumerate()
        .map(|(index, dialog)| inert_when(index < top, dialog.unwrap_or_else(blank)));
    Some(stack(layers).into())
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
const TITLE_SIZE: f32 = 18.0;
/// A longer title is cut with an ellipsis so it cannot push the footer out of the window.
const TITLE_LINES: f32 = 2.0;
/// Titles beyond this many characters can be cut in the narrowest dialog, so they get a tooltip.
const TITLE_TOOLTIP_CHARS: usize = 40;
/// Longest run without a space that fits one line of the tooltip bubble, which wraps by word only.
const TOOLTIP_RUN: usize = 28;
/// Title row height: two lines of the title, rounded up.
const HEADER_HEIGHT: f32 = 47.0;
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

/// The dialog title: fills the header beside the close button, wraps inside unbroken names and
/// ends in an ellipsis after [`TITLE_LINES`] lines. Measured at layout time because only then are
/// the available width and the renderer's font known.
struct Title {
    title: String,
    color: Color,
}

type Paragraph = <iced::Renderer as TextRenderer>::Paragraph;

impl Title {
    fn paragraph(content: &str, width: f32, renderer: &iced::Renderer) -> Paragraph {
        Paragraph::with_text(Text {
            content,
            bounds: Size::new(width, f32::INFINITY),
            size: Pixels(TITLE_SIZE),
            line_height: LineHeight::default(),
            font: renderer.default_font(),
            align_x: iced::advanced::text::Alignment::Default,
            align_y: alignment::Vertical::Top,
            shaping: iced::advanced::text::Shaping::Auto,
            wrapping: Wrapping::WordOrGlyph,
        })
    }

    /// The whole title, or the longest start of it that fits with an ellipsis.
    fn clamped(&self, width: f32, renderer: &iced::Renderer) -> Paragraph {
        let line = LineHeight::default().to_absolute(Pixels(TITLE_SIZE)).0;
        let fits = |p: &Paragraph| p.min_height() <= TITLE_LINES * line + 0.5;
        let whole = Self::paragraph(&self.title, width, renderer);
        if fits(&whole) {
            return whole;
        }
        let (mut low, mut high) = (1, self.title.chars().count());
        while low < high {
            let mid = (low + high).div_ceil(2);
            if fits(&Self::paragraph(
                &truncate_chars(&self.title, mid),
                width,
                renderer,
            )) {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        Self::paragraph(&truncate_chars(&self.title, low), width, renderer)
    }
}

impl<M> Widget<M, Theme, iced::Renderer> for Title {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Paragraph>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Paragraph::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let width = limits.max().width;
        let paragraph = self.clamped(width, renderer);
        let height = paragraph.min_height();
        *tree.state.downcast_mut::<Paragraph>() = paragraph;
        layout::Node::new(limits.resolve(Length::Fill, Length::Shrink, Size::new(width, height)))
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: layout::Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        renderer.fill_paragraph(
            tree.state.downcast_ref::<Paragraph>(),
            layout.position(),
            self.color,
            *viewport,
        );
    }
}

/// Adds line breaks inside long runs without spaces so the tooltip bubble does not overflow.
pub(crate) fn breakable(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut run = 0;
    for c in label.chars() {
        if c.is_whitespace() {
            run = 0;
        } else if run == TOOLTIP_RUN {
            out.push('\n');
            run = 1;
        } else {
            run += 1;
        }
        out.push(c);
    }
    out
}

fn title_view<'a, M: 'a>(title: &str, p: Palette) -> Element<'a, M> {
    let text = Element::new(Title {
        title: title.to_owned(),
        color: p.text,
    });
    if title.chars().count() <= TITLE_TOOLTIP_CHARS {
        return text;
    }
    Tooltip::new(text, breakable(title))
        .position(Position::Bottom)
        .view(p)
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
                header = header.push(title_view(title, p));
            } else {
                header = header.push(space().width(Length::Fill));
            }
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
            container(opaque(modal_panel(panel)))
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

/// Real text layout for tests; the null renderer measures all text as zero.
#[cfg(test)]
pub(crate) mod test_layout {
    use std::borrow::Cow;

    use iced::advanced::graphics::text::font_system;
    use iced::advanced::layout::{Limits, Node};
    use iced::advanced::renderer::Headless;
    use iced::advanced::widget::Tree;
    use iced::{Element, Pixels, Size};

    use crate::theme::fonts;

    /// A 200-character value with nowhere for word wrapping to break.
    pub(crate) fn unbroken() -> String {
        "abcdefghij".repeat(20)
    }

    /// Lays `element` out within `width` by `height` on the software renderer.
    pub(crate) fn lay_out<M>(element: Element<'_, M>, width: f32, height: f32) -> Node {
        Layouter::new().lay_out(element, width, height)
    }

    /// The software renderer and fonts, loaded once for tests that lay out many times.
    pub(crate) struct Layouter(pub(crate) iced::Renderer);

    impl Layouter {
        pub(crate) fn new() -> Self {
            for font in fonts::bundled() {
                font_system()
                    .write()
                    .expect("font system")
                    .load_font(Cow::Owned(font.into_owned()));
            }
            let renderer = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("runtime")
                .block_on(<iced::Renderer as Headless>::new(
                    fonts::font_for("Inter"),
                    Pixels(14.0),
                    Some("tiny-skia"),
                ))
                .expect("headless renderer");
            Self(renderer)
        }

        pub(crate) fn lay_out<M>(
            &self,
            mut element: Element<'_, M>,
            width: f32,
            height: f32,
        ) -> Node {
            let mut tree = Tree::new(&element);
            element.as_widget_mut().layout(
                &mut tree,
                &self.0,
                &Limits::new(Size::ZERO, Size::new(width, height)),
            )
        }
    }

    pub(crate) fn height_of<M>(element: Element<'_, M>, width: f32) -> f32 {
        lay_out(element, width, 2000.0).size().height
    }
}

#[cfg(test)]
mod tests {
    use super::test_layout::{lay_out, unbroken};
    use super::*;
    use crate::kit::test_screen::Screen;
    use iced::widget::column;

    /// Sizes of the title and close button, and the bottom of the footer, in a 1000 x 700 window.
    fn header_layout(title: &str) -> (Size, Size, f32) {
        let p = Palette::default();
        // The stack takes its size from the page under the dialog.
        let page = space().width(Length::Fill).height(Length::Fill);
        let dialog = Modal::new(page, body(p, space().height(2000)), Close)
            .title(title)
            .size(ModalSize::Standard)
            .window_size(Some(Size::new(1000.0, 700.0)))
            .footer(space().height(FOOTER_HEIGHT))
            .view(p);
        let root = lay_out(dialog, 1000.0, 700.0);
        // stack > scrim > panel > dialog column
        let scrim = &root.children()[1];
        let panel = &scrim.children()[0];
        let column = &panel.children()[0];
        let header = &column.children()[0];
        let footer = &column.children()[2];
        let bottom = panel.bounds().y + column.bounds().y + footer.bounds().y;
        (
            header.children()[0].size(),
            header.children()[1].size(),
            bottom + footer.size().height,
        )
    }

    #[test]
    fn a_long_title_takes_two_lines_and_keeps_the_close_button_and_footer() {
        let (short, close, _) = header_layout("Widget");
        let (long, long_close, footer_bottom) = header_layout(&unbroken().repeat(3));
        assert!(long.height > short.height * 1.5, "{long:?} {short:?}");
        assert!(long.height <= HEADER_HEIGHT, "{long:?}");
        assert!(long.width + long_close.width <= ModalSize::Standard.bounds().1);
        assert_eq!(long_close, close);
        assert!(footer_bottom <= 700.0, "{footer_bottom}");
    }

    #[test]
    fn the_tooltip_label_breaks_long_runs_only() {
        assert_eq!(breakable("a short title"), "a short title");
        let broken = breakable(&unbroken());
        assert!(broken.lines().all(|line| line.len() <= TOOLTIP_RUN));
        assert_eq!(broken.replace('\n', ""), unbroken());
    }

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
        // 600 - 48 - 44 - 47 - 40 - 28
        assert_eq!(short, 393.0);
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

    /// Two sidebar buttons beside a page that hosts `page`, which may itself be a dialog.
    fn window<'a>(page: Element<'a, Close>) -> Element<'a, Close> {
        row![column![stop(), stop()], page].into()
    }

    fn stop<'a>() -> Element<'a, Close> {
        focus_button(Palette::default(), text("go"))
            .on_press(Close)
            .into()
    }

    fn dialog<'a>(base: Element<'a, Close>, body: Element<'a, Close>) -> Element<'a, Close> {
        Modal::new(base, body, Close)
            .dismissible(false)
            .view(Palette::default())
    }

    /// Positions of the focused stops after each Tab (`false`) or Shift+Tab (`true`).
    fn walk(
        screen: &mut Screen,
        view: impl Fn() -> Element<'static, Close>,
        presses: &[bool],
    ) -> Vec<Vec<usize>> {
        presses
            .iter()
            .map(|&backwards| {
                screen.tab(view(), backwards);
                screen.survey(view()).focused
            })
            .collect()
    }

    const FORWARD: bool = false;
    const BACK: bool = true;

    fn hosted() -> Element<'static, Close> {
        window(dialog(stop(), column![stop(), stop()].into()))
    }

    #[test]
    fn tab_stays_inside_a_dialog_hosted_by_a_page() {
        // Stops: two in the sidebar, then the two of the dialog; the page under it takes none.
        let mut screen = Screen::new(800.0, 600.0);
        assert_eq!(
            walk(
                &mut screen,
                hosted,
                &[FORWARD, FORWARD, FORWARD, BACK, BACK]
            ),
            [[2], [3], [2], [3], [2]]
        );
        let mut screen = Screen::new(800.0, 600.0);
        assert_eq!(walk(&mut screen, hosted, &[BACK]), [[3]]);
    }

    #[test]
    fn tab_moves_focus_from_the_sidebar_into_a_dialog_that_opened() {
        let closed = || window(column![stop()].into());
        for (backwards, expected) in [(FORWARD, 2), (BACK, 3)] {
            let mut screen = Screen::new(800.0, 600.0);
            assert_eq!(walk(&mut screen, closed, &[FORWARD]), [[0]]);
            assert_eq!(walk(&mut screen, hosted, &[backwards]), [[expected]]);
        }
    }

    #[test]
    fn tab_covers_the_window_without_a_dialog() {
        let page = || window(column![stop()].into());
        let mut screen = Screen::new(800.0, 600.0);
        assert_eq!(
            walk(
                &mut screen,
                page,
                &[FORWARD, FORWARD, FORWARD, FORWARD, BACK]
            ),
            [[0], [1], [2], [0], [2]]
        );
    }

    #[test]
    fn the_innermost_or_topmost_dialog_keeps_tab() {
        // A dialog in the body of another, with a control of the outer one on either side.
        let nested = || {
            let inner = dialog(space().into(), stop());
            window(dialog(
                stop(),
                column![stop(), container(inner).height(200), stop()].into(),
            ))
        };
        let mut screen = Screen::new(800.0, 600.0);
        assert_eq!(
            walk(&mut screen, nested, &[FORWARD, FORWARD, BACK]),
            [[3], [3], [3]]
        );
        // A dialog over a page that shows one already.
        let stacked = || window(dialog(dialog(stop(), stop()), stop()));
        let mut screen = Screen::new(800.0, 600.0);
        assert_eq!(walk(&mut screen, stacked, &[FORWARD, FORWARD]), [[2], [2]]);
    }

    #[test]
    fn a_dialog_without_controls_leaves_nothing_focused() {
        let empty = || window(dialog(stop(), space().into()));
        let closed = || window(column![stop()].into());
        let mut screen = Screen::new(800.0, 600.0);
        assert_eq!(walk(&mut screen, closed, &[FORWARD]), [[0]]);
        for focused in walk(&mut screen, empty, &[FORWARD, BACK]) {
            assert!(focused.is_empty());
        }
    }

    #[test]
    fn a_dialog_layered_over_another_returns_focus_to_it() {
        let lower = || Some(dialog(blank(), column![stop(), stop()].into()));
        let closed = || layers([lower(), None]).unwrap();
        let open = || layers([lower(), Some(dialog(blank(), stop()))]).unwrap();
        let mut screen = Screen::new(800.0, 600.0);
        assert_eq!(walk(&mut screen, closed, &[FORWARD, FORWARD]), [[0], [1]]);
        assert_eq!(walk(&mut screen, open, &[FORWARD, FORWARD]), [[0], [0]]);
        assert_eq!(screen.survey(closed()).focused, [1]);
        assert!(layers::<Close, 2>([None, None]).is_none());
    }

    #[test]
    fn only_escape_counts_as_escape() {
        assert!(is_escape(&Key::Named(Named::Escape)));
        assert!(!is_escape(&Key::Named(Named::Enter)));
    }
}
