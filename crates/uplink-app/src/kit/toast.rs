//! Transient notifications: a FIFO queue showing at most [`MAX_VISIBLE`] at a time, each
//! sliding and fading in and out.
//!
//! The host is plain state. Render [`ToastHost::view`] as the last child of the root `stack`,
//! route [`ToastMessage`] into [`ToastHost::update`], keep animation frames running while
//! [`ToastHost::is_animating`], and call [`ToastHost::tick`] on every frame and every expiry from
//! [`ToastHost::subscription`].

use std::time::{Duration, Instant};

use iced::advanced::widget::operation::Focusable;
use iced::advanced::widget::{tree, Id, Operation, Tree, Widget};
use iced::advanced::{layout, mouse, renderer, Clipboard, Layout, Shell};
use iced::futures::stream::{self, Stream};
use iced::futures::StreamExt;
use iced::widget::{button, column, container, row, space, text};
use iced::{
    Alignment, Background, Border, Color, Element, Event, Length, Padding, Rectangle, Size,
    Subscription, Theme,
};

use super::badge::Tone;
use super::focus_button::focus_button;
use crate::motion::{Animate, Animated, Easing, MotionClock, MotionDuration};
use crate::theme::color::{lerp_color, with_alpha};
use crate::theme::style::glow_shadow;
use crate::theme::{ButtonKind, Palette};

pub const MAX_VISIBLE: usize = 3;
pub const INFO_DURATION: Duration = Duration::from_secs(4);
pub const SUCCESS_DURATION: Duration = Duration::from_secs(4);
pub const WARNING_DURATION: Duration = Duration::from_secs(6);
pub const ERROR_DURATION: Duration = Duration::from_secs(10);
const CARD_MAX_WIDTH: f32 = 420.0;
const SLIDE: f32 = 36.0;
/// Share of the kind colour mixed into the panel colour for the card fill.
const TINT: f32 = 0.14;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

impl ToastKind {
    pub const ALL: [Self; 4] = [Self::Info, Self::Success, Self::Warning, Self::Error];

    pub fn tone(self) -> Tone {
        match self {
            Self::Info => Tone::Info,
            Self::Success => Tone::Success,
            Self::Warning => Tone::Warning,
            Self::Error => Tone::Danger,
        }
    }

    /// Time on screen unless a caller overrides it; every kind expires.
    pub fn default_duration(self) -> Option<Duration> {
        Some(match self {
            Self::Info => INFO_DURATION,
            Self::Success => SUCCESS_DURATION,
            Self::Warning => WARNING_DURATION,
            Self::Error => ERROR_DURATION,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToastOptions {
    pub kind: ToastKind,
    pub title: Option<String>,
    pub message: String,
    /// Time on screen once visible; `None` keeps the toast until dismissed.
    pub duration: Option<Duration>,
    /// One button shown next to an explicit Close button.
    pub action: Option<ToastAction>,
}

/// What the app should do when a toast's action button is pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastActionKind {
    RunAsAdministrator,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastAction {
    pub label: String,
    pub kind: ToastActionKind,
}

impl ToastOptions {
    fn of_kind(kind: ToastKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            title: None,
            message: message.into(),
            duration: kind.default_duration(),
            action: None,
        }
    }

    pub fn info(message: impl Into<String>) -> Self {
        Self::of_kind(ToastKind::Info, message)
    }

    pub fn success(message: impl Into<String>) -> Self {
        Self::of_kind(ToastKind::Success, message)
    }

    pub fn warning(message: impl Into<String>) -> Self {
        Self::of_kind(ToastKind::Warning, message)
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self::of_kind(ToastKind::Error, message)
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Overrides the kind's default; `None` keeps the toast until dismissed.
    pub fn duration(mut self, duration: Option<Duration>) -> Self {
        self.duration = duration;
        self
    }

    pub fn action(mut self, label: impl Into<String>, kind: ToastActionKind) -> Self {
        self.action = Some(ToastAction {
            label: label.into(),
            kind,
        });
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastMessage {
    Dismiss(u64),
    Action(u64),
    /// The pointer or keyboard focus reached a toast (`true`) or left it.
    Hold(u64, bool),
}

#[derive(Debug, Clone)]
struct Entry {
    id: u64,
    options: ToastOptions,
    /// Set when the toast leaves the queue and becomes visible; the timer starts here.
    shown_at: Option<Instant>,
    /// Set while the timer is paused.
    held_at: Option<Instant>,
    /// 0 hidden, 1 fully shown; drives slide and fade.
    presence: Animated,
    leaving: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ToastHost {
    entries: Vec<Entry>,
    next_id: u64,
    pending_action: Option<ToastActionKind>,
}

impl ToastHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues a toast and returns its id.
    pub fn push(&mut self, options: ToastOptions, clock: &MotionClock) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.entries.push(Entry {
            id,
            options,
            shown_at: None,
            held_at: None,
            presence: Animated::new(0.0, MotionDuration::Base, Easing::Standard),
            leaving: false,
        });
        self.promote(clock);
        id
    }

    /// Starts the exit of a visible toast, or drops a queued one outright.
    pub fn dismiss(&mut self, id: u64, clock: &MotionClock) {
        let Some(index) = self.entries.iter().position(|e| e.id == id) else {
            return;
        };
        let entry = &mut self.entries[index];
        if entry.shown_at.is_none() {
            self.entries.remove(index);
            return;
        }
        entry.leaving = true;
        entry.presence.set(0.0, clock);
    }

    pub fn update(&mut self, message: ToastMessage, clock: &MotionClock) {
        match message {
            ToastMessage::Dismiss(id) => self.dismiss(id, clock),
            ToastMessage::Action(id) => {
                let kind = self
                    .entries
                    .iter()
                    .find(|e| e.id == id && !e.leaving)
                    .and_then(|e| e.options.action.as_ref())
                    .map(|a| a.kind);
                if kind.is_some() {
                    self.pending_action = kind;
                }
                self.dismiss(id, clock);
            }
            ToastMessage::Hold(id, held) => self.hold(id, held, clock.now()),
        }
    }

    /// Pauses the timer of a toast, or lets it run on for the time it had left.
    fn hold(&mut self, id: u64, held: bool, now: Instant) {
        let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) else {
            return;
        };
        if held {
            entry.held_at.get_or_insert(now);
        } else if let Some(since) = entry.held_at.take() {
            let paused = now.saturating_duration_since(since);
            entry.shown_at = entry.shown_at.map(|at| at + paused);
        }
    }

    /// The action chosen on a toast since the last call, if any.
    pub fn take_action(&mut self) -> Option<ToastActionKind> {
        self.pending_action.take()
    }

    /// Expires timed-out toasts, drops finished exits and promotes queued toasts into free slots.
    pub fn tick(&mut self, clock: &MotionClock) {
        let now = clock.now();
        for entry in &mut self.entries {
            let expired = match (entry.shown_at, entry.options.duration) {
                (Some(at), Some(duration)) => now.saturating_duration_since(at) >= duration,
                _ => false,
            };
            if expired && !entry.leaving && entry.held_at.is_none() {
                entry.leaving = true;
                entry.presence.set(0.0, clock);
            }
        }
        self.entries
            .retain(|e| !(e.leaving && e.presence.value(clock) <= 0.0));
        self.promote(clock);
    }

    fn promote(&mut self, clock: &MotionClock) {
        for entry in self.entries.iter_mut().take(MAX_VISIBLE) {
            if entry.shown_at.is_none() {
                entry.shown_at = Some(clock.now());
                entry.presence.set(1.0, clock);
            }
        }
    }

    /// Ids on screen (including ones still sliding out), oldest first.
    pub fn visible_ids(&self) -> Vec<u64> {
        self.entries
            .iter()
            .take(MAX_VISIBLE)
            .filter(|e| e.shown_at.is_some())
            .map(|e| e.id)
            .collect()
    }

    /// Options of every toast still held, shown or queued, oldest first.
    pub fn options(&self) -> impl Iterator<Item = &ToastOptions> {
        self.entries.iter().map(|e| &e.options)
    }

    pub fn queued_len(&self) -> usize {
        self.entries.iter().skip(MAX_VISIBLE).count()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn is_animating(&self, clock: &MotionClock) -> bool {
        self.entries.iter().any(|e| e.presence.is_animating(clock))
    }

    /// Earliest moment a visible, timed toast runs out; `None` when nothing is pending expiry.
    fn next_deadline(&self) -> Option<Instant> {
        self.entries
            .iter()
            .filter(|e| !e.leaving && e.held_at.is_none())
            .filter_map(|e| Some(e.shown_at? + e.options.duration?))
            .min()
    }

    /// A one-shot timer at the next expiry. Frames while sliding come from the owner's frame
    /// stream, driven by [`ToastHost::is_animating`].
    pub fn subscription(&self) -> Subscription<Instant> {
        match self.next_deadline() {
            Some(deadline) => Subscription::run_with(deadline, expiry_at),
            None => Subscription::none(),
        }
    }

    /// Visible toasts in one top-centre stack; the rest of the layer stays transparent to input.
    /// `top_inset` keeps the stack clear of window chrome drawn above the content.
    pub fn view(
        &self,
        p: Palette,
        clock: &MotionClock,
        top_inset: f32,
    ) -> Element<'_, ToastMessage> {
        let mut layers: Vec<Element<'_, ToastMessage>> = Vec::new();
        let mut stack = column![].spacing(8).align_x(Alignment::Center);
        let mut any = false;
        for entry in self.entries.iter().take(MAX_VISIBLE) {
            if entry.shown_at.is_some() {
                stack = stack.push(toast_view(entry, p, entry.presence.value(clock)));
                any = true;
            }
        }
        if any {
            layers.push(
                container(stack)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .padding(Padding::new(16.0).top(16.0 + top_inset))
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Start)
                    .into(),
            );
        }
        iced::widget::Stack::with_children(layers).into()
    }
}

/// Yields once when `deadline` passes. A new deadline is a new subscription, so the timer
/// restarts only when the next expiry changes.
fn expiry_at(deadline: &Instant) -> impl Stream<Item = Instant> + use<> {
    let deadline = tokio::time::Instant::from_std(*deadline);
    stream::once(async move {
        tokio::time::sleep_until(deadline).await;
        Instant::now()
    })
    .chain(stream::pending())
}

fn fade(color: Color, t: f32) -> Color {
    with_alpha(color, color.a * t)
}

/// Colours of one toast card, derived from the palette so every theme supplies its own.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ToastStyle {
    fill: Color,
    border: Color,
    accent: Color,
    text: Color,
}

fn toast_style(p: &Palette, kind: ToastKind) -> ToastStyle {
    let accent = kind.tone().color(p);
    ToastStyle {
        fill: with_alpha(lerp_color(p.panel, accent, TINT), 1.0),
        border: accent,
        accent,
        text: p.text,
    }
}

fn toast_view(entry: &Entry, p: Palette, t: f32) -> Element<'_, ToastMessage> {
    let ToastStyle {
        fill,
        border,
        accent,
        text: text_color,
    } = toast_style(&p, entry.options.kind);
    let mut body = column![].spacing(2).width(Length::Fill);
    if let Some(title) = &entry.options.title {
        body = body.push(text(title.clone()).size(14).color(fade(text_color, t)));
    }
    body = body.push(
        text(entry.options.message.clone())
            .size(13)
            .color(fade(text_color, t)),
    );

    let close_glyph = focus_button(
        p,
        text("\u{00d7}").size(16).color(fade(p.text_secondary, t)),
    )
    .padding([0, 6])
    .ring_radius(6.0)
    .on_press(ToastMessage::Dismiss(entry.id))
    .style(move |_: &Theme, status| button::Style {
        background: Some(Background::Color(with_alpha(
            p.accent,
            if status == button::Status::Hovered {
                0.15 * t
            } else {
                0.0
            },
        ))),
        text_color: p.text_secondary,
        border: Border {
            radius: 6.0.into(),
            ..Default::default()
        },
        ..Default::default()
    });

    let controls: Element<'_, ToastMessage> = match &entry.options.action {
        Some(action) => row![
            focus_button(p, text(action.label.clone()).size(12))
                .padding([3, 10])
                .style(p.button(ButtonKind::Primary))
                .on_press(ToastMessage::Action(entry.id)),
            focus_button(p, text("Close").size(12))
                .padding([3, 10])
                .style(p.button(ButtonKind::Ghost))
                .on_press(ToastMessage::Dismiss(entry.id)),
        ]
        .spacing(6)
        .into(),
        None => close_glyph.into(),
    };

    let card = container(
        row![
            container(space().width(3).height(Length::Fill)).style(move |_: &Theme| {
                container::Style {
                    background: Some(Background::Color(fade(accent, t))),
                    border: Border {
                        radius: 2.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }
            }),
            body,
            controls,
        ]
        .spacing(10)
        .height(Length::Shrink)
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .max_width(CARD_MAX_WIDTH)
    .height(Length::Shrink)
    .padding([10, 14])
    .style(move |_: &Theme| container::Style {
        text_color: Some(fade(text_color, t)),
        background: Some(Background::Color(fade(fill, t))),
        border: Border {
            color: fade(border, t),
            width: 1.0,
            radius: 10.0.into(),
        },
        shadow: glow_shadow(accent, 0.25 * t, 16.0),
        snap: false,
    });

    let card = container(card)
        .width(Length::Fill)
        .max_width(CARD_MAX_WIDTH)
        .height(Length::Shrink)
        .padding(Padding::default().left((1.0 - t) * SLIDE));
    match &entry.options.action {
        // An offered action must not run out while somebody is on the way to it.
        Some(_) => Element::new(Reach {
            id: entry.id,
            content: card.into(),
        }),
        None => card.into(),
    }
}

/// Publishes [`ToastMessage::Hold`] when the pointer or keyboard focus reaches or leaves
/// `content`.
struct Reach<'a> {
    id: u64,
    content: Element<'a, ToastMessage>,
}

#[derive(Default)]
struct AnyFocused(bool);

impl Operation for AnyFocused {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn focusable(&mut self, _: Option<&Id>, _: Rectangle, state: &mut dyn Focusable) {
        self.0 |= state.is_focused();
    }
}

impl Widget<ToastMessage, Theme, iced::Renderer> for Reach<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<(u64, bool)>()
    }

    fn state(&self) -> tree::State {
        // The toast that was last reported; a slot passes to the next toast when one leaves.
        tree::State::new((self.id, false))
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
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, ToastMessage>,
        viewport: &Rectangle,
    ) {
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
        let mut focused = AnyFocused::default();
        self.operate(tree, layout, renderer, &mut focused);
        let now = (self.id, cursor.is_over(layout.bounds()) || focused.0);
        let reported = tree.state.downcast_mut::<(u64, bool)>();
        if *reported != now {
            if now.1 || reported.0 == now.0 {
                shell.publish(ToastMessage::Hold(now.0, now.1));
            }
            *reported = now;
        }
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::test_screen::Screen;

    fn clock(t0: Instant, ms: u64, reduced: bool) -> MotionClock {
        MotionClock::new(t0 + Duration::from_millis(ms), reduced)
    }

    fn host_with(n: usize, t0: Instant) -> ToastHost {
        let mut host = ToastHost::new();
        for i in 0..n {
            host.push(ToastOptions::info(format!("m{i}")), &clock(t0, 0, false));
        }
        host
    }

    #[test]
    fn shows_three_in_arrival_order_and_queues_the_rest() {
        let t0 = Instant::now();
        let host = host_with(5, t0);
        assert_eq!(host.visible_ids(), vec![0, 1, 2]);
        assert_eq!(host.queued_len(), 2);
    }

    #[test]
    fn dismissed_toast_frees_a_slot_for_the_next_in_line() {
        let t0 = Instant::now();
        let mut host = host_with(4, t0);
        host.dismiss(0, &clock(t0, 100, false));
        host.tick(&clock(t0, 150, false));
        assert_eq!(host.visible_ids(), vec![0, 1, 2], "still sliding out");
        host.tick(&clock(t0, 600, false));
        assert_eq!(host.visible_ids(), vec![1, 2, 3]);
        assert_eq!(host.queued_len(), 0);
    }

    #[test]
    fn toast_expires_after_its_duration_and_then_leaves() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        host.push(
            ToastOptions::info("hi").duration(Some(Duration::from_secs(2))),
            &clock(t0, 0, false),
        );
        host.tick(&clock(t0, 1900, false));
        assert_eq!(host.visible_ids(), vec![0]);
        host.tick(&clock(t0, 2000, false));
        host.tick(&clock(t0, 2050, false));
        assert!(!host.is_empty(), "exit is eased");
        host.tick(&clock(t0, 2600, false));
        assert!(host.is_empty());
    }

    #[test]
    fn queued_toast_timer_starts_when_it_becomes_visible() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        for _ in 0..3 {
            host.push(ToastOptions::info("a").duration(None), &clock(t0, 0, false));
        }
        host.push(
            ToastOptions::info("late").duration(Some(Duration::from_secs(1))),
            &clock(t0, 0, false),
        );
        host.dismiss(0, &clock(t0, 10_000, false));
        host.tick(&clock(t0, 10_600, false));
        host.tick(&clock(t0, 11_000, false));
        assert!(host.visible_ids().contains(&3), "not expired yet");
        host.tick(&clock(t0, 11_700, false));
        host.tick(&clock(t0, 12_400, false));
        assert!(!host.visible_ids().contains(&3));
    }

    #[test]
    fn constructors_set_their_kind_and_default_duration() {
        let secs = |s| Some(Duration::from_secs(s));
        for (options, kind, duration) in [
            (ToastOptions::info("m"), ToastKind::Info, secs(4)),
            (ToastOptions::success("m"), ToastKind::Success, secs(4)),
            (ToastOptions::warning("m"), ToastKind::Warning, secs(6)),
            (ToastOptions::error("m"), ToastKind::Error, secs(10)),
        ] {
            assert_eq!(options.kind, kind);
            assert_eq!(options.duration, duration);
            assert_eq!(kind.default_duration(), duration);
        }
    }

    #[test]
    fn explicit_duration_wins_over_the_kind_default() {
        assert_eq!(ToastOptions::error("m").duration(None).duration, None);
        let short = Some(Duration::from_secs(1));
        assert_eq!(ToastOptions::error("m").duration(short).duration, short);
        assert_eq!(ToastOptions::info("m").duration(None).duration, None);
    }

    #[test]
    fn error_toast_expires_at_ten_seconds_and_not_before() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        host.push(ToastOptions::error("m"), &clock(t0, 0, true));
        assert_eq!(host.next_deadline(), Some(t0 + Duration::from_secs(10)));
        host.tick(&clock(t0, 9_900, true));
        assert_eq!(host.visible_ids(), vec![0]);
        host.tick(&clock(t0, 10_000, true));
        host.tick(&clock(t0, 10_001, true));
        assert!(host.is_empty());
    }

    #[test]
    fn error_toast_with_an_action_still_expires_at_ten_seconds() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        host.push(action_options(), &clock(t0, 0, true));
        host.tick(&clock(t0, 9_900, true));
        assert_eq!(host.visible_ids(), vec![0]);
        host.tick(&clock(t0, 10_000, true));
        host.tick(&clock(t0, 10_001, true));
        assert!(host.is_empty());
        assert_eq!(host.take_action(), None);
    }

    #[test]
    fn card_height_shrinks_so_the_accent_bar_cannot_stretch_it() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        host.push(ToastOptions::error("m").title("t"), &clock(t0, 0, true));
        let entry = &host.entries[0];
        let card = toast_view(entry, Palette::default(), 1.0);
        let size = card.as_widget().size();
        assert_eq!(size.height, Length::Shrink);
        assert_eq!(size.width, Length::Fill);
    }

    #[test]
    fn view_builds_one_stack_with_a_toast_of_each_kind() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        for options in [
            ToastOptions::info("a"),
            ToastOptions::success("b"),
            ToastOptions::warning("c"),
        ] {
            host.push(options, &clock(t0, 0, true));
        }
        let _ = host.view(Palette::default(), &clock(t0, 1, true), 0.0);
        assert_eq!(host.visible_ids().len(), 3);
    }

    #[test]
    fn toast_colours_are_opaque_distinct_and_readable_in_every_theme() {
        use crate::theme::glass::contrast_ratio;
        use crate::theme::ThemeRegistry;
        let registry = ThemeRegistry::builtin();
        for theme in registry.all() {
            let p = theme.palette;
            let styles = ToastKind::ALL.map(|kind| toast_style(&p, kind));
            for (kind, style) in ToastKind::ALL.iter().zip(&styles) {
                assert_eq!(style.fill.a, 1.0, "{} {kind:?} fill", theme.id);
                let ratio = contrast_ratio(style.text, style.fill);
                assert!(ratio >= 4.5, "{} {kind:?} contrast {ratio}", theme.id);
            }
            for (i, a) in styles.iter().enumerate() {
                for b in &styles[i + 1..] {
                    assert_ne!(a.accent, b.accent, "{} accents", theme.id);
                }
            }
        }
    }

    #[test]
    fn sticky_toast_never_expires() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        host.push(ToastOptions::info("x").duration(None), &clock(t0, 0, false));
        host.tick(&clock(t0, 3_600_000, false));
        assert_eq!(host.visible_ids(), vec![0]);
    }

    #[test]
    fn a_toast_has_one_expiry_timer_and_never_its_own_frames() {
        let t0 = Instant::now();
        let host = host_with(1, t0);
        let sliding = clock(t0, 0, false);
        assert!(host.is_animating(&sliding));
        assert_eq!(host.subscription().units(), 1);
        let steady = clock(t0, 1_000, false);
        assert!(!host.is_animating(&steady));
        assert_eq!(host.subscription().units(), 1);
    }

    #[test]
    fn sticky_or_empty_host_has_no_subscription() {
        let t0 = Instant::now();
        assert_eq!(ToastHost::new().subscription().units(), 0);
        let mut host = ToastHost::new();
        host.push(ToastOptions::info("x").duration(None), &clock(t0, 0, false));
        assert_eq!(host.subscription().units(), 0);
    }

    #[test]
    fn next_deadline_is_the_earliest_shown_expiry() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        host.push(
            ToastOptions::info("a").duration(Some(Duration::from_secs(5))),
            &clock(t0, 0, false),
        );
        host.push(
            ToastOptions::info("b").duration(Some(Duration::from_secs(2))),
            &clock(t0, 100, false),
        );
        assert_eq!(
            host.next_deadline(),
            Some(t0 + Duration::from_millis(2_100))
        );
        host.tick(&clock(t0, 2_200, false));
        assert_eq!(host.next_deadline(), Some(t0 + Duration::from_secs(5)));
    }

    #[test]
    fn expiry_stream_fires_at_the_deadline() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let deadline = Instant::now() + Duration::from_millis(300);
            let mut stream = Box::pin(expiry_at(&deadline));
            let early = tokio::time::timeout(Duration::from_millis(100), stream.next()).await;
            assert!(early.is_err(), "not before the deadline");
            let fired = tokio::time::timeout(Duration::from_secs(5), stream.next()).await;
            assert!(fired.is_ok_and(|v| v.is_some()));
            assert!(Instant::now() >= deadline);
        });
    }

    #[test]
    fn reduced_motion_removes_dismissed_toasts_immediately() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        let id = host.push(ToastOptions::info("x"), &clock(t0, 0, true));
        host.update(ToastMessage::Dismiss(id), &clock(t0, 1, true));
        host.tick(&clock(t0, 1, true));
        assert!(host.is_empty());
    }

    #[test]
    fn dismissing_a_queued_toast_drops_it() {
        let t0 = Instant::now();
        let mut host = host_with(4, t0);
        host.dismiss(3, &clock(t0, 1, false));
        assert_eq!(host.queued_len(), 0);
        assert_eq!(host.visible_ids(), vec![0, 1, 2]);
    }

    fn action_options() -> ToastOptions {
        ToastOptions::error("denied")
            .action("Run as administrator", ToastActionKind::RunAsAdministrator)
    }

    #[test]
    fn action_toast_view_builds_with_action_and_close() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        host.push(action_options(), &clock(t0, 0, true));
        let _ = host.view(Palette::default(), &clock(t0, 1, true), 0.0);
        let label = host
            .options()
            .next()
            .and_then(|o| o.action.as_ref())
            .map(|a| a.label.as_str());
        assert_eq!(label, Some("Run as administrator"));
    }

    #[test]
    fn action_message_yields_the_kind_once_and_removes_the_toast() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        let id = host.push(action_options(), &clock(t0, 0, true));
        host.update(ToastMessage::Action(id), &clock(t0, 1, true));
        host.tick(&clock(t0, 1, true));
        assert!(host.is_empty());
        assert_eq!(
            host.take_action(),
            Some(ToastActionKind::RunAsAdministrator)
        );
        assert_eq!(host.take_action(), None);
    }

    #[test]
    fn dismiss_yields_no_action() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        let id = host.push(action_options(), &clock(t0, 0, true));
        host.update(ToastMessage::Dismiss(id), &clock(t0, 1, true));
        assert_eq!(host.take_action(), None);
    }

    #[test]
    fn action_toast_expires_at_its_deadline_without_an_action() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        host.push(
            action_options().duration(Some(Duration::from_secs(2))),
            &clock(t0, 0, true),
        );
        host.tick(&clock(t0, 1_900, true));
        assert_eq!(host.visible_ids(), vec![0]);
        host.tick(&clock(t0, 2_000, true));
        host.tick(&clock(t0, 2_001, true));
        assert!(host.is_empty());
        assert_eq!(host.take_action(), None);
    }

    #[test]
    fn a_held_toast_keeps_the_time_it_had_left() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        let id = host.push(action_options(), &clock(t0, 0, true));
        host.update(ToastMessage::Hold(id, true), &clock(t0, 8_000, true));
        assert_eq!(host.next_deadline(), None);
        host.tick(&clock(t0, 60_000, true));
        assert_eq!(host.visible_ids(), vec![0]);
        host.update(ToastMessage::Hold(id, false), &clock(t0, 60_000, true));
        assert_eq!(host.next_deadline(), Some(t0 + Duration::from_secs(62)));
    }

    #[test]
    fn hovering_or_focusing_an_action_toast_holds_it() {
        let mut host = ToastHost::new();
        let id = host.push(action_options(), &clock(Instant::now(), 0, true));
        let p = Palette::default();
        let shown = clock(Instant::now(), 1, true);
        let view = || host.view(p, &shown, 0.0);
        let redraw = || Event::Window(iced::window::Event::RedrawRequested(Instant::now()));
        let mut screen = Screen::new(800.0, 600.0);

        assert!(screen.send(view(), redraw()).1.is_empty());
        screen.cursor = mouse::Cursor::Available(iced::Point::new(400.0, 30.0));
        assert_eq!(
            screen.send(view(), redraw()).1,
            [ToastMessage::Hold(id, true)]
        );
        screen.cursor = mouse::Cursor::Unavailable;
        assert_eq!(
            screen.send(view(), redraw()).1,
            [ToastMessage::Hold(id, false)]
        );
        screen.tab(view(), false);
        assert_eq!(
            screen.send(view(), redraw()).1,
            [ToastMessage::Hold(id, true)]
        );
    }

    #[test]
    fn action_toast_with_no_duration_never_expires() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        host.push(action_options().duration(None), &clock(t0, 0, true));
        host.tick(&clock(t0, 3_600_000, true));
        assert_eq!(host.visible_ids(), vec![0]);
        assert_eq!(host.next_deadline(), None);
    }

    #[test]
    fn options_without_an_action_are_unchanged() {
        assert_eq!(ToastOptions::info("x").action, None);
        assert_eq!(ToastOptions::error("x").action, None);
    }
}
