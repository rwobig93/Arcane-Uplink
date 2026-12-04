//! Transient notifications: a FIFO queue showing at most [`MAX_VISIBLE`] at a time, each
//! sliding and fading in and out.
//!
//! The host is plain state. Render [`ToastHost::view`] as the last child of the root `stack`,
//! route [`ToastMessage`] into [`ToastHost::update`], and feed every tick from
//! [`ToastHost::subscription`] into [`ToastHost::tick`].

use std::time::{Duration, Instant};

use iced::futures::stream::{self, Stream};
use iced::futures::StreamExt;
use iced::widget::{button, column, container, row, space, text};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding, Subscription, Theme};

use super::badge::Tone;
use super::focus_button::focus_button;
use crate::motion::{frames, Animate, Animated, Easing, MotionClock, MotionDuration};
use crate::theme::color::with_alpha;
use crate::theme::style::glow_shadow;
use crate::theme::Palette;

pub const MAX_VISIBLE: usize = 3;
pub const DEFAULT_DURATION: Duration = Duration::from_secs(5);
pub const ERROR_DURATION: Duration = Duration::from_secs(6);
const WIDTH: f32 = 340.0;
const SLIDE: f32 = 36.0;

#[derive(Debug, Clone, PartialEq)]
pub struct ToastOptions {
    pub tone: Tone,
    pub title: Option<String>,
    pub message: String,
    /// Time on screen once visible; `None` keeps the toast until dismissed.
    pub duration: Option<Duration>,
    pub placement: Placement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    TopRight,
    TopCentre,
}

impl ToastOptions {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            tone: Tone::Neutral,
            title: None,
            message: message.into(),
            duration: Some(DEFAULT_DURATION),
            placement: Placement::TopRight,
        }
    }

    /// A failure notice that stays long enough to read, top-centre.
    pub fn error(message: impl Into<String>) -> Self {
        Self::new(message)
            .tone(Tone::Danger)
            .duration(Some(ERROR_DURATION))
            .placement(Placement::TopCentre)
    }

    pub fn placement(mut self, placement: Placement) -> Self {
        self.placement = placement;
        self
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn duration(mut self, duration: Option<Duration>) -> Self {
        self.duration = duration;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastMessage {
    Dismiss(u64),
}

#[derive(Debug, Clone)]
struct Entry {
    id: u64,
    options: ToastOptions,
    /// Set when the toast leaves the queue and becomes visible; the timer starts here.
    shown_at: Option<Instant>,
    /// 0 hidden, 1 fully shown; drives slide and fade.
    presence: Animated,
    leaving: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ToastHost {
    entries: Vec<Entry>,
    next_id: u64,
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
        }
    }

    /// Expires timed-out toasts, drops finished exits and promotes queued toasts into free slots.
    pub fn tick(&mut self, clock: &MotionClock) {
        let now = clock.now();
        for entry in &mut self.entries {
            let expired = match (entry.shown_at, entry.options.duration) {
                (Some(at), Some(duration)) => now.saturating_duration_since(at) >= duration,
                _ => false,
            };
            if expired && !entry.leaving {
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
            .filter(|e| !e.leaving)
            .filter_map(|e| Some(e.shown_at? + e.options.duration?))
            .min()
    }

    /// Frames only while sliding, plus a one-shot timer at the next expiry.
    pub fn subscription(&self, clock: &MotionClock) -> Subscription<Instant> {
        let expiry = match self.next_deadline() {
            Some(deadline) => Subscription::run_with(deadline, expiry_at),
            None => Subscription::none(),
        };
        Subscription::batch([frames(self.is_animating(clock)), expiry])
    }

    /// Visible toasts stacked per placement; leave the rest of the layer transparent to input.
    /// `top_inset` keeps the stacks clear of window chrome drawn above the content.
    pub fn view(
        &self,
        p: Palette,
        clock: &MotionClock,
        top_inset: f32,
    ) -> Element<'_, ToastMessage> {
        let mut layers: Vec<Element<'_, ToastMessage>> = Vec::new();
        for (placement, align) in [
            (Placement::TopRight, Alignment::End),
            (Placement::TopCentre, Alignment::Center),
        ] {
            let mut stack = column![].spacing(8).align_x(align);
            let mut any = false;
            for entry in self.entries.iter().take(MAX_VISIBLE) {
                if entry.shown_at.is_some() && entry.options.placement == placement {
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
                        .align_x(align)
                        .align_y(Alignment::Start)
                        .into(),
                );
            }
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

fn toast_view(entry: &Entry, p: Palette, t: f32) -> Element<'_, ToastMessage> {
    let accent = entry.options.tone.color(&p);
    let mut body = column![].spacing(2).width(Length::Fill);
    if let Some(title) = &entry.options.title {
        body = body.push(text(title.clone()).size(14).color(fade(p.text, t)));
    }
    body = body.push(
        text(entry.options.message.clone())
            .size(13)
            .color(fade(p.text_secondary, t)),
    );

    let dismiss = focus_button(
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
            dismiss,
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
    .width(WIDTH)
    .padding([10, 12])
    .style(move |_: &Theme| container::Style {
        text_color: Some(fade(p.text, t)),
        background: Some(Background::Color(fade(p.panel, t))),
        border: Border {
            color: fade(with_alpha(accent, 0.6), t),
            width: 1.0,
            radius: 10.0.into(),
        },
        shadow: glow_shadow(accent, 0.25 * t, 16.0),
        snap: false,
    });

    container(card)
        .padding(Padding::default().left((1.0 - t) * SLIDE))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock(t0: Instant, ms: u64, reduced: bool) -> MotionClock {
        MotionClock::new(t0 + Duration::from_millis(ms), reduced)
    }

    fn host_with(n: usize, t0: Instant) -> ToastHost {
        let mut host = ToastHost::new();
        for i in 0..n {
            host.push(ToastOptions::new(format!("m{i}")), &clock(t0, 0, false));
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
            ToastOptions::new("hi").duration(Some(Duration::from_secs(2))),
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
            host.push(ToastOptions::new("a").duration(None), &clock(t0, 0, false));
        }
        host.push(
            ToastOptions::new("late").duration(Some(Duration::from_secs(1))),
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
    fn error_preset_is_danger_six_seconds_top_centre() {
        let options = ToastOptions::error("nope");
        assert_eq!(options.tone, Tone::Danger);
        assert_eq!(options.duration, Some(Duration::from_secs(6)));
        assert_eq!(options.placement, Placement::TopCentre);
    }

    #[test]
    fn sticky_toast_never_expires() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        host.push(ToastOptions::new("x").duration(None), &clock(t0, 0, false));
        host.tick(&clock(t0, 3_600_000, false));
        assert_eq!(host.visible_ids(), vec![0]);
    }

    #[test]
    fn steady_toast_has_one_expiry_timer_and_no_frames() {
        let t0 = Instant::now();
        let host = host_with(1, t0);
        let steady = clock(t0, 1_000, false);
        assert_eq!(host.subscription(&steady).units(), 1);
    }

    #[test]
    fn sticky_or_empty_host_has_no_subscription() {
        let t0 = Instant::now();
        let steady = clock(t0, 1_000, false);
        assert_eq!(ToastHost::new().subscription(&steady).units(), 0);
        let mut host = ToastHost::new();
        host.push(ToastOptions::new("x").duration(None), &clock(t0, 0, false));
        assert_eq!(host.subscription(&steady).units(), 0);
    }

    #[test]
    fn next_deadline_is_the_earliest_shown_expiry() {
        let t0 = Instant::now();
        let mut host = ToastHost::new();
        host.push(
            ToastOptions::new("a").duration(Some(Duration::from_secs(5))),
            &clock(t0, 0, false),
        );
        host.push(
            ToastOptions::new("b").duration(Some(Duration::from_secs(2))),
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
        let id = host.push(ToastOptions::new("x"), &clock(t0, 0, true));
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
}
