//! Hover label drawn as an overlay beside its content, without touching layout.
//!
//! iced's `tooltip` invalidates the window layout when the bubble opens and closes, which makes
//! the whole UI relayout and redraw, and its far-off redraw request replaces the pending frame time
//! of a running scene. This widget keeps its hover state in the widget tree and only requests short
//! redraws; the bubble is laid out inside the overlay pass, so the rest of the window stays untouched.
//! It is the engine behind `kit::tooltip::Tooltip`.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{tree, Operation, Tree};
use iced::advanced::{mouse, overlay, renderer, Clipboard, Shell, Widget};
use iced::widget::text::Wrapping;
use iced::widget::{container, text};
use iced::window;
use iced::{Element, Event, Length, Point, Rectangle, Size, Vector};

use super::tooltip::{DEFAULT_DELAY, GAP, MAX_WIDTH};
use crate::theme::Palette;

/// First wake requested when the hover starts. iced keeps one pending redraw time per window and a
/// request made from a mouse event replaces it, so a far-off request would push back the next frame
/// of a running scene until the delay ended; a near one only brings a redraw forward. The later
/// wakes are made from redraw events, where iced merges them with the scene's own request.
const WAKE_INTERVAL: Duration = Duration::from_millis(16);

/// Which side of the hovered widget the bubble sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Position {
    Top,
    Bottom,
    Left,
    #[default]
    Right,
}

type Renderer = iced::Renderer;
type Theme = iced::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    #[default]
    Idle,
    Hovered {
        since: Instant,
    },
    Open,
}

/// What the widget asks of the shell after a state change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wake {
    Nothing,
    /// Redraw at the instant the delay ends.
    At(Instant),
    /// Redraw now so the overlay pass picks up the new phase.
    Now,
}

/// Advances `phase` for one mouse or redraw event. `redraw_event` is true when the event is itself
/// a redraw, which needs no further redraw request to show a closed bubble.
fn step(
    phase: Phase,
    over: bool,
    now: Instant,
    delay: Duration,
    redraw_event: bool,
) -> (Phase, Wake) {
    match (phase, over) {
        (Phase::Idle, true) => (
            Phase::Hovered { since: now },
            Wake::At(now + delay.min(WAKE_INTERVAL)),
        ),
        (Phase::Hovered { .. }, false) => (Phase::Idle, Wake::Nothing),
        (Phase::Hovered { since }, true) => {
            let waited = now.saturating_duration_since(since);
            if waited < delay {
                let wake = if redraw_event {
                    Wake::At(now + (delay - waited))
                } else {
                    Wake::Nothing
                };
                (phase, wake)
            } else {
                (Phase::Open, Wake::Now)
            }
        }
        (Phase::Open, false) => (
            Phase::Idle,
            if redraw_event {
                Wake::Nothing
            } else {
                Wake::Now
            },
        ),
        (Phase::Open, true) | (Phase::Idle, false) => (phase, Wake::Nothing),
    }
}

pub struct HoverLabel<'a, Message> {
    content: Element<'a, Message>,
    bubble: Element<'a, Message>,
    delay: Duration,
    position: Position,
    /// When present, the bubble opens only while it holds `true`.
    gate: Option<Rc<Cell<bool>>>,
}

impl<'a, Message: 'a> HoverLabel<'a, Message> {
    pub fn new(
        content: impl Into<Element<'a, Message>>,
        label: impl Into<String>,
        p: Palette,
    ) -> Self {
        let bubble = container(
            text(label.into())
                .size(12)
                .color(p.text)
                .wrapping(Wrapping::Word),
        )
        .max_width(MAX_WIDTH)
        .padding([4, 8])
        .style(p.tooltip());
        Self::with_bubble(content.into(), bubble.into())
    }

    /// For callers without a palette: the label takes the theme's text colour and `style` frames it.
    pub fn styled(
        content: impl Into<Element<'a, Message>>,
        label: impl Into<String>,
        style: impl Fn(&Theme) -> container::Style + 'a,
    ) -> Self {
        let bubble = container(text(label.into()).size(12).wrapping(Wrapping::Word))
            .max_width(MAX_WIDTH)
            .padding([4, 8])
            .style(style);
        Self::with_bubble(content.into(), bubble.into())
    }

    fn with_bubble(content: Element<'a, Message>, bubble: Element<'a, Message>) -> Self {
        Self {
            content,
            bubble,
            delay: DEFAULT_DELAY,
            position: Position::default(),
            gate: None,
        }
    }

    /// Opens the bubble only while `gate` holds `true`, e.g. for a text that was cut short.
    pub fn only_when(mut self, gate: Rc<Cell<bool>>) -> Self {
        self.gate = Some(gate);
        self
    }

    pub fn position(mut self, position: Position) -> Self {
        self.position = position;
        self
    }

    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

impl<Message> Widget<Message, Theme, Renderer> for HoverLabel<'_, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Phase>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Phase::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content), Tree::new(&self.bubble)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(&[&self.content, &self.bubble]);
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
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
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let redraw_event = matches!(event, Event::Window(window::Event::RedrawRequested(_)));
        if redraw_event || matches!(event, Event::Mouse(_)) {
            let phase = tree.state.downcast_mut::<Phase>();
            let over = cursor.position_over(layout.bounds()).is_some()
                && self.gate.as_ref().is_none_or(|gate| gate.get());
            let (next, wake) = step(*phase, over, Instant::now(), self.delay, redraw_event);
            *phase = next;
            match wake {
                Wake::Nothing => {}
                Wake::At(at) => shell.request_redraw_at(at),
                Wake::Now => shell.request_redraw(),
            }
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
        renderer: &Renderer,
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
        renderer: &mut Renderer,
        theme: &Theme,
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
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        let open = *tree.state.downcast_ref::<Phase>() == Phase::Open;
        let bounds = layout.bounds() + translation;
        let (content_tree, rest) = tree.children.split_first_mut()?;
        let content = self.content.as_widget_mut().overlay(
            content_tree,
            layout,
            renderer,
            viewport,
            translation,
        );
        let bubble = open.then(|| {
            overlay::Element::new(Box::new(Bubble {
                bubble: &mut self.bubble,
                tree: &mut rest[0],
                anchor: bounds,
                position: self.position,
            }))
        });
        match (content, bubble) {
            (None, None) => None,
            (content, bubble) => Some(
                overlay::Group::with_children(content.into_iter().chain(bubble).collect())
                    .overlay(),
            ),
        }
    }
}

struct Bubble<'a, 'b, Message> {
    bubble: &'b mut Element<'a, Message>,
    tree: &'b mut Tree,
    anchor: Rectangle,
    position: Position,
}

impl<Message> overlay::Overlay<Message, Theme, Renderer> for Bubble<'_, '_, Message> {
    fn layout(&mut self, renderer: &Renderer, bounds: Size) -> layout::Node {
        let node = self.bubble.as_widget_mut().layout(
            self.tree,
            renderer,
            &layout::Limits::new(Size::ZERO, bounds),
        );
        let size = node.size();
        let origin = place(self.position, self.anchor, size, bounds);
        node.move_to(origin)
    }

    fn draw(
        &self,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
    ) {
        self.bubble.as_widget().draw(
            self.tree,
            renderer,
            theme,
            style,
            layout,
            cursor,
            &Rectangle::with_size(Size::INFINITE),
        );
    }
}

/// Top-left of a bubble of `size` placed on the `position` side of `anchor`, centred on the other
/// axis and kept inside `bounds`.
fn place(position: Position, anchor: Rectangle, size: Size, bounds: Size) -> Point {
    let centre_x = anchor.x + (anchor.width - size.width) / 2.0;
    let centre_y = anchor.y + (anchor.height - size.height) / 2.0;
    let (x, y) = match position {
        Position::Right => (anchor.x + anchor.width + GAP, centre_y),
        Position::Left => (anchor.x - size.width - GAP, centre_y),
        Position::Top => (centre_x, anchor.y - size.height - GAP),
        Position::Bottom => (centre_x, anchor.y + anchor.height + GAP),
    };
    Point::new(
        x.min(bounds.width - size.width).max(0.0),
        y.min(bounds.height - size.height).max(0.0),
    )
}

impl<'a, Message: 'a> From<HoverLabel<'a, Message>> for Element<'a, Message> {
    fn from(label: HoverLabel<'a, Message>) -> Self {
        Element::new(label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DELAY: Duration = Duration::from_millis(450);

    #[test]
    fn hover_arms_then_opens_after_the_delay_with_redraws_only() {
        let t0 = Instant::now();
        let (phase, wake) = step(Phase::Idle, true, t0, DELAY, false);
        assert_eq!(phase, Phase::Hovered { since: t0 });
        assert_eq!(wake, Wake::At(t0 + WAKE_INTERVAL));

        let early = t0 + Duration::from_millis(100);
        let (phase, wake) = step(phase, true, early, DELAY, false);
        assert_eq!(phase, Phase::Hovered { since: t0 });
        assert_eq!(wake, Wake::Nothing);

        let (phase, wake) = step(phase, true, early, DELAY, true);
        assert_eq!(phase, Phase::Hovered { since: t0 });
        assert_eq!(wake, Wake::At(early + (DELAY - Duration::from_millis(100))));

        let (phase, wake) = step(phase, true, t0 + DELAY, DELAY, true);
        assert_eq!(phase, Phase::Open);
        assert_eq!(wake, Wake::Now);
    }

    #[test]
    fn leaving_before_the_delay_cancels_quietly() {
        let t0 = Instant::now();
        let (phase, _) = step(Phase::Idle, true, t0, DELAY, false);
        assert_eq!(
            step(phase, false, t0, DELAY, false),
            (Phase::Idle, Wake::Nothing)
        );
    }

    #[test]
    fn closing_redraws_on_input_but_not_on_a_redraw_event() {
        let t0 = Instant::now();
        assert_eq!(
            step(Phase::Open, false, t0, DELAY, false),
            (Phase::Idle, Wake::Now)
        );
        assert_eq!(
            step(Phase::Open, false, t0, DELAY, true),
            (Phase::Idle, Wake::Nothing)
        );
        assert_eq!(
            step(Phase::Open, true, t0, DELAY, false),
            (Phase::Open, Wake::Nothing)
        );
    }

    #[test]
    fn the_bubble_sits_on_the_chosen_side_and_stays_on_screen() {
        let anchor = Rectangle::new(Point::new(100.0, 100.0), Size::new(44.0, 40.0));
        let size = Size::new(80.0, 20.0);
        let window = Size::new(800.0, 600.0);
        let at = |p| place(p, anchor, size, window);
        assert_eq!(at(Position::Right), Point::new(156.0, 110.0));
        assert_eq!(at(Position::Left), Point::new(8.0, 110.0));
        assert_eq!(at(Position::Top), Point::new(82.0, 68.0));
        assert_eq!(at(Position::Bottom), Point::new(82.0, 152.0));

        let low = Rectangle::new(Point::new(10.0, 590.0), Size::new(44.0, 40.0));
        assert_eq!(place(Position::Right, low, size, window).y, 580.0);
        let corner = Rectangle::new(Point::new(2.0, 2.0), Size::new(20.0, 20.0));
        assert_eq!(
            place(Position::Left, corner, size, window),
            Point::new(0.0, 2.0)
        );
        assert_eq!(place(Position::Top, corner, size, window).y, 0.0);
        let edge = Rectangle::new(Point::new(780.0, 580.0), Size::new(20.0, 20.0));
        assert_eq!(
            place(Position::Bottom, edge, size, window),
            Point::new(720.0, 580.0)
        );
        assert_eq!(place(Position::Right, edge, size, window).x, 720.0);
    }

    #[test]
    fn a_styled_label_keeps_the_default_position_and_delay() {
        let label = HoverLabel::<()>::styled(text("x"), "label", container::rounded_box);
        assert_eq!(label.position, Position::Right);
        assert_eq!(label.delay, DEFAULT_DELAY);
    }

    #[test]
    fn a_zero_delay_opens_on_the_first_wake() {
        let t0 = Instant::now();
        let (phase, wake) = step(Phase::Idle, true, t0, Duration::ZERO, false);
        assert_eq!(wake, Wake::At(t0));
        assert_eq!(
            step(phase, true, t0, Duration::ZERO, true),
            (Phase::Open, Wake::Now)
        );
    }

    #[test]
    fn the_first_wake_from_input_never_exceeds_the_wake_interval() {
        let t0 = Instant::now();
        let (_, wake) = step(Phase::Idle, true, t0, Duration::from_secs(5), false);
        assert_eq!(wake, Wake::At(t0 + WAKE_INTERVAL));
    }
}
