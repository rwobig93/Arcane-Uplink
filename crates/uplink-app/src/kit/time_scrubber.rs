//! Time scrubber: a traffic sparkline over an entry-count heat band with a draggable cursor, span
//! presets, minute stepping and a Live button.

use iced::keyboard::key::Named;
use iced::keyboard::Key;
use iced::widget::text::Wrapping;
use iced::widget::{column, container, row, space, stack, text, Row};
use iced::{Alignment, Element, Length};
use time::{OffsetDateTime, UtcOffset};

use crate::format::format_size;
use crate::format::time::format_clock;
use crate::kit::badge::Tone;
use crate::kit::focus_button::focus_button;
use crate::kit::icon::Icon;
use crate::kit::slider::focus_slider;
use crate::kit::sparkline::{SparkRange, SparklineState};
use crate::kit::status_glyph::StatusGlyph;
use crate::kit::tooltip::{Position, Tooltip};
use crate::motion::{Animate, MotionClock};
use crate::theme::{ButtonKind, Palette};

/// Granularity of the cursor; matches one-minute buckets.
pub const STEP_MS: i64 = 60_000;
/// Steps taken by a page key.
pub const PAGE_STEPS: i32 = 10;
/// Columns the heat band and sparkline are reduced to, however many buckets the series has.
const DISPLAY_COLUMNS: usize = 120;
const BAR_HEIGHT: f32 = 40.0;
const HOUR_MS: i64 = 60 * STEP_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// How much history the bar covers, ending at the newest moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrubSpan {
    Hour,
    SixHours,
    Day,
    Week,
}

impl ScrubSpan {
    pub const ALL: [Self; 4] = [Self::Hour, Self::SixHours, Self::Day, Self::Week];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Hour => "1 h",
            Self::SixHours => "6 h",
            Self::Day => "24 h",
            Self::Week => "7 d",
        }
    }

    pub const fn duration_ms(self) -> i64 {
        match self {
            Self::Hour => HOUR_MS,
            Self::SixHours => 6 * HOUR_MS,
            Self::Day => DAY_MS,
            Self::Week => 7 * DAY_MS,
        }
    }

    /// Distance between labelled marks under the bar.
    const fn tick_step_ms(self) -> i64 {
        match self {
            Self::Hour => 15 * STEP_MS,
            Self::SixHours => HOUR_MS,
            Self::Day => 4 * HOUR_MS,
            Self::Week => DAY_MS,
        }
    }
}

/// Where the cursor sits: following the newest moment, or pinned to a past one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrubPosition {
    Live,
    At(i64),
}

/// One bucket of the series: traffic (`None` when unmeasured) and how many entries were active.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrubBucket {
    pub bytes: Option<f32>,
    pub entries: u32,
}

/// Equal-width buckets starting at `start_unix_ms`.
#[derive(Debug, Clone, PartialEq)]
pub struct ScrubSeries {
    pub bucket_ms: i64,
    pub start_unix_ms: i64,
    pub buckets: Vec<ScrubBucket>,
}

impl ScrubSeries {
    pub fn traffic_values(&self) -> Vec<Option<f32>> {
        self.buckets.iter().map(|b| b.bytes).collect()
    }

    /// Entries scaled to 0-100 against the busiest bucket. Every value is `None` when no bucket
    /// has entries, so the band draws empty rather than hot.
    pub fn heat_values(&self) -> Vec<Option<f32>> {
        let max = self.buckets.iter().map(|b| b.entries).max().unwrap_or(0);
        self.buckets
            .iter()
            .map(|b| (max > 0).then(|| b.entries as f32 / max as f32 * 100.0))
            .collect()
    }

    /// Bucket under `fraction` (0 = left edge, 1 = right edge) of the series width.
    pub fn bucket_at(&self, fraction: f32) -> Option<usize> {
        let len = self.buckets.len();
        if len == 0 || !fraction.is_finite() {
            return None;
        }
        Some(((fraction.clamp(0.0, 1.0) * len as f32) as usize).min(len - 1))
    }
}

/// Keeps the largest value of each group when there are more values than `columns`.
fn downsample_max(values: &[Option<f32>], columns: usize) -> Vec<Option<f32>> {
    if values.len() <= columns || columns == 0 {
        return values.to_vec();
    }
    (0..columns)
        .map(|i| {
            let (from, to) = (i * values.len() / columns, (i + 1) * values.len() / columns);
            values[from..to]
                .iter()
                .flatten()
                .copied()
                .fold(None, |acc: Option<f32>, v| {
                    Some(acc.map_or(v, |a| a.max(v)))
                })
        })
        .collect()
}

/// Cursor, bounds and the series shown behind it.
#[derive(Debug)]
pub struct ScrubberState {
    span: ScrubSpan,
    min_unix_ms: i64,
    max_unix_ms: i64,
    position: ScrubPosition,
    series: Option<ScrubSeries>,
    traffic: SparklineState,
    band: Vec<Option<f32>>,
}

impl ScrubberState {
    pub fn new(span: ScrubSpan) -> Self {
        Self {
            span,
            min_unix_ms: 0,
            max_unix_ms: 0,
            position: ScrubPosition::Live,
            series: None,
            traffic: SparklineState::new(DISPLAY_COLUMNS, SparkRange::AutoFromZero),
            band: Vec::new(),
        }
    }

    pub fn span(&self) -> ScrubSpan {
        self.span
    }

    pub fn position(&self) -> ScrubPosition {
        self.position
    }

    pub fn is_live(&self) -> bool {
        self.position == ScrubPosition::Live
    }

    pub fn series(&self) -> Option<&ScrubSeries> {
        self.series.as_ref()
    }

    /// Sets the oldest retained moment and the newest one ("now"); the cursor keeps its absolute
    /// time unless it falls outside.
    pub fn set_bounds(&mut self, min_unix_ms: i64, max_unix_ms: i64) {
        self.min_unix_ms = min_unix_ms.min(max_unix_ms);
        self.max_unix_ms = max_unix_ms;
        self.reclamp();
    }

    /// The moment range the bar covers: `span` back from the newest moment, no older than the
    /// retention floor.
    pub fn window(&self) -> (i64, i64) {
        let end = self.max_unix_ms;
        let start = (end - self.span.duration_ms())
            .max(self.min_unix_ms)
            .min(end);
        (start, end)
    }

    /// Whether the retained history reaches back across `span`. The shortest span is always
    /// available.
    pub fn span_available(&self, span: ScrubSpan) -> bool {
        span == ScrubSpan::ALL[0] || span.duration_ms() <= self.max_unix_ms - self.min_unix_ms
    }

    pub fn set_span(&mut self, span: ScrubSpan) {
        self.span = span;
        self.reclamp();
    }

    /// The moment the cursor shows; `now_ms` while live.
    pub fn position_ms(&self, now_ms: i64) -> i64 {
        match self.position {
            ScrubPosition::Live => now_ms,
            ScrubPosition::At(ms) => ms,
        }
    }

    /// Cursor offset across the window, 0 at the oldest edge and 1 at the newest.
    pub fn fraction(&self) -> f32 {
        let (start, end) = self.window();
        match self.position {
            ScrubPosition::Live => 1.0,
            ScrubPosition::At(_) if end <= start => 1.0,
            ScrubPosition::At(ms) => ((ms - start) as f32 / (end - start) as f32).clamp(0.0, 1.0),
        }
    }

    /// Moves the cursor to `ms`: clamped to the window, snapped to whole minutes, and live when
    /// within one step of the newest moment.
    pub fn drag_to(&mut self, ms: i64) {
        let (start, end) = self.window();
        let snapped =
            ((ms.clamp(start, end) + STEP_MS / 2).div_euclid(STEP_MS) * STEP_MS).clamp(start, end);
        self.position = if end - snapped < STEP_MS {
            ScrubPosition::Live
        } else {
            ScrubPosition::At(snapped)
        };
    }

    /// Moves by whole minutes; positive is towards live.
    pub fn step(&mut self, delta_steps: i32) {
        let from = match self.position {
            ScrubPosition::At(ms) => ms,
            ScrubPosition::Live => self.max_unix_ms.div_euclid(STEP_MS) * STEP_MS,
        };
        if self.is_live() && delta_steps >= 0 {
            return;
        }
        self.drag_to(from + i64::from(delta_steps) * STEP_MS);
    }

    pub fn go_live(&mut self) {
        self.position = ScrubPosition::Live;
    }

    fn reclamp(&mut self) {
        if let ScrubPosition::At(ms) = self.position {
            self.drag_to(ms);
        }
    }

    /// Replaces the series; `None` draws a flat baseline and an empty band. The cursor stays.
    pub fn set_series(&mut self, series: Option<ScrubSeries>, clock: &MotionClock) {
        let (traffic, heat) = series
            .as_ref()
            .map(|s| (s.traffic_values(), s.heat_values()))
            .unwrap_or_default();
        self.traffic
            .replace(&downsample_max(&traffic, DISPLAY_COLUMNS), clock);
        self.band = downsample_max(&heat, DISPLAY_COLUMNS);
        self.series = series;
    }

    /// The moment as text: `Live`, `Today 14:32`, or the date and time on another day.
    pub fn label(&self, offset: UtcOffset) -> String {
        match self.position {
            ScrubPosition::Live => "Live".to_owned(),
            ScrubPosition::At(ms) => moment_label(ms, self.max_unix_ms, offset),
        }
    }

    /// Tooltip text for the cursor: its moment plus the bucket under it when a series is loaded.
    pub fn detail(&self, offset: UtcOffset) -> String {
        let label = self.label(offset);
        let bucket = self
            .series
            .as_ref()
            .and_then(|s| s.bucket_at(self.fraction()).map(|i| s.buckets[i]));
        match bucket {
            Some(b) => format!(
                "{label}\n{} - {} entries",
                format_size(b.bytes.map(|v| v.max(0.0) as u64)),
                b.entries
            ),
            None => label,
        }
    }
}

impl Animate for ScrubberState {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.traffic.is_animating(clock)
    }
}

fn local_time(ms: i64, offset: UtcOffset) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(ms.div_euclid(1000))
        .unwrap_or(OffsetDateTime::UNIX_EPOCH)
        .to_offset(offset)
}

fn moment_label(ms: i64, now_ms: i64, offset: UtcOffset) -> String {
    let (at, now) = (local_time(ms, offset), local_time(now_ms, offset));
    let clock = format_clock(at, false);
    if at.date() == now.date() {
        format!("Today {clock}")
    } else {
        format!(
            "{:04}-{:02}-{:02} {clock}",
            at.year(),
            u8::from(at.month()),
            at.day()
        )
    }
}

/// Local-time multiples of `step_ms` strictly inside `(start, end)`.
fn tick_times(start: i64, end: i64, step_ms: i64, offset: UtcOffset) -> Vec<i64> {
    let shift = i64::from(offset.whole_seconds()) * 1_000;
    let mut tick = (start + shift).div_euclid(step_ms) * step_ms - shift + step_ms;
    let mut ticks = Vec::new();
    while tick < end {
        ticks.push(tick);
        tick += step_ms;
    }
    ticks
}

fn tick_label(ms: i64, step_ms: i64, offset: UtcOffset) -> String {
    let t = local_time(ms, offset);
    if step_ms >= DAY_MS {
        format!("{:02}-{:02}", u8::from(t.month()), t.day())
    } else {
        format_clock(t, false)
    }
}

/// What a key press does to the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrubKey {
    /// Whole minutes; negative is towards the past.
    Step(i32),
    Live,
}

impl ScrubKey {
    /// Left and Right step one minute, PageUp and PageDown ten, End goes live.
    pub fn from_key(key: &Key) -> Option<Self> {
        match key {
            Key::Named(Named::ArrowLeft) => Some(Self::Step(-1)),
            Key::Named(Named::ArrowRight) => Some(Self::Step(1)),
            Key::Named(Named::PageUp) => Some(Self::Step(-PAGE_STEPS)),
            Key::Named(Named::PageDown) => Some(Self::Step(PAGE_STEPS)),
            Key::Named(Named::End) => Some(Self::Live),
            _ => None,
        }
    }
}

/// Starts the scrubber bar for `state`; convert with `Element::from`.
pub fn view<'a, M: Clone + 'a>(
    state: &'a ScrubberState,
    palette: &Palette,
    clock: &MotionClock,
    offset: UtcOffset,
) -> TimeScrubber<'a, M> {
    TimeScrubber {
        state,
        palette: *palette,
        clock: *clock,
        offset,
        on_drag: None,
        on_commit: None,
        on_step: None,
        on_live: None,
        on_span: None,
    }
}

pub struct TimeScrubber<'a, M> {
    state: &'a ScrubberState,
    palette: Palette,
    clock: MotionClock,
    offset: UtcOffset,
    on_drag: Option<Box<dyn Fn(i64) -> M + 'a>>,
    on_commit: Option<M>,
    on_step: Option<Box<dyn Fn(i32) -> M + 'a>>,
    on_live: Option<M>,
    on_span: Option<Box<dyn Fn(ScrubSpan) -> M + 'a>>,
}

impl<'a, M: Clone + 'a> TimeScrubber<'a, M> {
    /// Fires with the moment under the pointer for every drag movement.
    pub fn on_drag(mut self, f: impl Fn(i64) -> M + 'a) -> Self {
        self.on_drag = Some(Box::new(f));
        self
    }

    /// Fires once when the cursor is released.
    pub fn on_commit(mut self, message: M) -> Self {
        self.on_commit = Some(message);
        self
    }

    /// Fires with the minutes to move (negative is back) from the step buttons.
    pub fn on_step(mut self, f: impl Fn(i32) -> M + 'a) -> Self {
        self.on_step = Some(Box::new(f));
        self
    }

    pub fn on_live(mut self, message: M) -> Self {
        self.on_live = Some(message);
        self
    }

    pub fn on_span(mut self, f: impl Fn(ScrubSpan) -> M + 'a) -> Self {
        self.on_span = Some(Box::new(f));
        self
    }

    fn controls(&self) -> Element<'a, M> {
        let (p, state) = (self.palette, self.state);
        let mut spans = Row::new().spacing(4);
        for span in ScrubSpan::ALL {
            let kind = if span == state.span() {
                ButtonKind::Primary
            } else {
                ButtonKind::Ghost
            };
            let message = self
                .on_span
                .as_ref()
                .filter(|_| state.span_available(span))
                .map(|f| f(span));
            spans = spans.push(
                focus_button(p, text(span.label()).size(12))
                    .padding([3, 10])
                    .style(p.button(kind))
                    .on_press_maybe(message),
            );
        }

        let step_button = |icon: Icon, delta: i32, tip: &'static str| {
            let message = self.on_step.as_ref().map(|f| f(delta));
            Tooltip::new(
                focus_button(p, icon.view(14.0, p.text))
                    .padding([3, 8])
                    .style(p.button(ButtonKind::Ghost))
                    .on_press_maybe(message),
                tip,
            )
            .position(Position::Bottom)
            .view(p)
        };

        let moment: Element<'a, M> = if state.is_live() {
            StatusGlyph::new(Tone::Success)
                .label("Live")
                .pulse(&self.clock)
                .view(p)
        } else {
            text(state.label(self.offset)).size(13).color(p.text).into()
        };

        let live_kind = if state.is_live() {
            ButtonKind::Ghost
        } else {
            ButtonKind::Primary
        };
        let live_message = self.on_live.clone().filter(|_| !state.is_live());
        let live = Tooltip::new(
            focus_button(p, text("Live").size(12))
                .padding([3, 10])
                .style(p.button(live_kind))
                .on_press_maybe(live_message),
            "Return to live view",
        )
        .position(Position::Bottom)
        .view(p);

        row![
            spans,
            step_button(Icon::ChevronsLeft, -1, "Back one minute"),
            step_button(Icon::ChevronsRight, 1, "Forward one minute"),
            moment,
            space().width(Length::Fill),
            live,
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into()
    }

    fn band(&self) -> Element<'a, M> {
        let cells = self.state.band.len().max(1);
        let mut band = Row::new().width(Length::Fill).height(Length::Fill);
        for i in 0..cells {
            let level = self.state.band.get(i).copied().flatten().unwrap_or(0.0);
            let color = self.palette.heat_band(level);
            band = band.push(
                container(space())
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(move |_| container::Style {
                        background: Some(color.into()),
                        ..container::Style::default()
                    }),
            );
        }
        band.into()
    }

    fn bar(self) -> Element<'a, M> {
        let (p, state) = (self.palette, self.state);
        let mut layers: Vec<Element<'a, M>> = vec![
            self.band(),
            state
                .traffic
                .view(&self.clock, p.accent)
                .height(Length::Fill)
                .into(),
        ];
        if let Some(on_drag) = self.on_drag {
            let (start, end) = state.window();
            let total = ((end - start) as f32 / STEP_MS as f32).max(1.0);
            let value = state.fraction() * total;
            let mut cursor = focus_slider(p, 0.0..=total, value, move |minutes| {
                on_drag(start + (minutes * STEP_MS as f32) as i64)
            })
            .step(1.0f32)
            .height(BAR_HEIGHT)
            .style(p.scrubber_slider())
            .ring_inside();
            if let Some(commit) = self.on_commit {
                cursor = cursor.on_release(commit);
            }
            layers.push(cursor.into());
        }
        let bar = container(stack(layers).width(Length::Fill).height(Length::Fill))
            .height(BAR_HEIGHT)
            .clip(true)
            .style(p.inset());
        Tooltip::new(bar, state.detail(self.offset))
            .position(Position::Top)
            .view(p)
    }

    fn ticks(&self) -> Element<'a, M> {
        let (p, state) = (self.palette, self.state);
        let (start, end) = state.window();
        let step = state.span().tick_step_ms();
        let width = |from: i64, to: i64| {
            Length::FillPortion(u16::try_from(((to - from) / STEP_MS).max(1)).unwrap_or(u16::MAX))
        };
        let mut ticks = Row::new();
        let mut at = start;
        let mut label = String::new();
        for tick in tick_times(start, end, step, self.offset) {
            ticks = ticks.push(tick_cell(label, p, width(at, tick)));
            at = tick;
            label = tick_label(tick, step, self.offset);
        }
        ticks
            .push(tick_cell(label, p, width(at, end.max(at + STEP_MS))))
            .into()
    }
}

fn tick_cell<'a, M: 'a>(label: String, p: Palette, width: Length) -> Element<'a, M> {
    container(
        text(label)
            .size(10)
            .color(p.text_muted)
            .wrapping(Wrapping::None),
    )
    .width(width)
    .into()
}

impl<'a, M: Clone + 'a> From<TimeScrubber<'a, M>> for Element<'a, M> {
    fn from(scrubber: TimeScrubber<'a, M>) -> Self {
        let controls = scrubber.controls();
        let ticks = scrubber.ticks();
        column![controls, scrubber.bar(), ticks].spacing(6).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000 - 1_800_000_000_000 % DAY_MS + 14 * HOUR_MS + 30 * STEP_MS;

    fn state(span: ScrubSpan) -> ScrubberState {
        let mut s = ScrubberState::new(span);
        s.set_bounds(NOW - 3 * DAY_MS, NOW);
        s
    }

    fn series(entries: &[u32]) -> ScrubSeries {
        ScrubSeries {
            bucket_ms: STEP_MS,
            start_unix_ms: NOW - entries.len() as i64 * STEP_MS,
            buckets: entries
                .iter()
                .map(|&e| ScrubBucket {
                    bytes: Some(e as f32 * 100.0),
                    entries: e,
                })
                .collect(),
        }
    }

    fn clock() -> MotionClock {
        MotionClock::new(std::time::Instant::now(), true)
    }

    #[test]
    fn window_ends_now_and_respects_floor() {
        let mut s = state(ScrubSpan::Hour);
        assert_eq!(s.window(), (NOW - HOUR_MS, NOW));
        s.set_bounds(NOW - 10 * STEP_MS, NOW);
        assert_eq!(s.window(), (NOW - 10 * STEP_MS, NOW));
    }

    #[test]
    fn drag_clamps_to_window() {
        let mut s = state(ScrubSpan::Hour);
        s.drag_to(NOW - 5 * HOUR_MS);
        assert_eq!(s.position(), ScrubPosition::At(NOW - HOUR_MS));
        s.drag_to(NOW + 5 * HOUR_MS);
        assert!(s.is_live());
    }

    #[test]
    fn drag_snaps_to_whole_minutes() {
        let mut s = state(ScrubSpan::Hour);
        s.drag_to(NOW - 20 * STEP_MS + 29_000);
        assert_eq!(s.position(), ScrubPosition::At(NOW - 20 * STEP_MS));
        s.drag_to(NOW - 20 * STEP_MS + 31_000);
        assert_eq!(s.position(), ScrubPosition::At(NOW - 19 * STEP_MS));
    }

    #[test]
    fn right_edge_is_live_and_leaving_it_is_historical() {
        let mut s = state(ScrubSpan::Hour);
        s.drag_to(NOW - 20_000);
        assert!(s.is_live());
        s.drag_to(NOW - STEP_MS);
        assert_eq!(s.position(), ScrubPosition::At(NOW - STEP_MS));
        assert!(!s.is_live());
        s.go_live();
        assert!(s.is_live());
    }

    #[test]
    fn step_moves_by_minutes_and_ends_live() {
        let mut s = state(ScrubSpan::Hour);
        s.step(1);
        assert!(s.is_live());
        s.step(-3);
        assert_eq!(s.position(), ScrubPosition::At(NOW - 3 * STEP_MS));
        s.step(2);
        assert_eq!(s.position(), ScrubPosition::At(NOW - STEP_MS));
        s.step(1);
        assert!(s.is_live());
    }

    #[test]
    fn step_back_from_unaligned_live_leaves_live() {
        let mut s = ScrubberState::new(ScrubSpan::Hour);
        s.set_bounds(0, NOW + 30_000);
        s.step(-1);
        assert!(!s.is_live());
    }

    #[test]
    fn step_stops_at_window_start() {
        let mut s = state(ScrubSpan::Hour);
        s.drag_to(NOW - HOUR_MS);
        s.step(-5);
        assert_eq!(s.position(), ScrubPosition::At(NOW - HOUR_MS));
    }

    #[test]
    fn set_span_keeps_position_in_range_else_clamps() {
        let mut s = state(ScrubSpan::Day);
        s.drag_to(NOW - 3 * HOUR_MS);
        s.set_span(ScrubSpan::SixHours);
        assert_eq!(s.position(), ScrubPosition::At(NOW - 3 * HOUR_MS));
        s.set_span(ScrubSpan::Hour);
        assert_eq!(s.position(), ScrubPosition::At(NOW - HOUR_MS));
    }

    #[test]
    fn advancing_now_keeps_historical_position_absolute() {
        let mut s = state(ScrubSpan::Hour);
        s.drag_to(NOW - 10 * STEP_MS);
        s.set_bounds(NOW - 3 * DAY_MS, NOW + 5 * STEP_MS);
        assert_eq!(s.position(), ScrubPosition::At(NOW - 10 * STEP_MS));
        s.set_bounds(NOW - 3 * DAY_MS, NOW + 2 * HOUR_MS);
        assert_eq!(s.position(), ScrubPosition::At(NOW + 2 * HOUR_MS - HOUR_MS));
    }

    #[test]
    fn fraction_at_both_edges() {
        let mut s = state(ScrubSpan::Hour);
        assert_eq!(s.fraction(), 1.0);
        s.drag_to(NOW - HOUR_MS);
        assert_eq!(s.fraction(), 0.0);
        s.drag_to(NOW - 30 * STEP_MS);
        assert!((s.fraction() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn spans_longer_than_the_floor_are_unavailable() {
        let mut s = state(ScrubSpan::Hour);
        s.set_bounds(NOW - 7 * HOUR_MS, NOW);
        assert!(s.span_available(ScrubSpan::SixHours));
        assert!(!s.span_available(ScrubSpan::Day));
        s.set_bounds(NOW - 10 * STEP_MS, NOW);
        assert!(s.span_available(ScrubSpan::Hour));
        assert!(!s.span_available(ScrubSpan::SixHours));
    }

    #[test]
    fn labels_for_live_today_and_other_day() {
        let offset = UtcOffset::from_hms(2, 0, 0).unwrap();
        let mut s = state(ScrubSpan::Day);
        assert_eq!(s.label(offset), "Live");
        s.drag_to(NOW - 30 * STEP_MS);
        assert_eq!(s.label(offset), "Today 16:00");
        s.drag_to(NOW - 20 * HOUR_MS);
        let label = s.label(offset);
        assert!(
            label.ends_with(" 20:30") && !label.starts_with("Today"),
            "{label}"
        );
        assert_eq!(label.len(), "2027-01-15 20:30".len());
    }
    #[test]
    fn moment_label_follows_the_clock_style() {
        use crate::format::time::ClockStyle;
        ClockStyle::apply(ClockStyle::H12);
        assert_eq!(moment_label(NOW, NOW, UtcOffset::UTC), "Today 2:30 PM");
    }

    #[test]
    fn day_boundary_follows_the_offset() {
        let s_ms = NOW - 13 * HOUR_MS;
        let utc = moment_label(s_ms, NOW, UtcOffset::UTC);
        let shifted = moment_label(s_ms, NOW, UtcOffset::from_hms(-12, 0, 0).unwrap());
        assert!(utc.starts_with("Today"));
        assert!(!shifted.starts_with("Today"));
    }

    #[test]
    fn heat_values_scale_to_the_maximum() {
        let heat = series(&[0, 5, 10]).heat_values();
        assert_eq!(heat, vec![Some(0.0), Some(50.0), Some(100.0)]);
    }

    #[test]
    fn heat_values_are_empty_for_zero_or_no_series() {
        assert_eq!(series(&[0, 0]).heat_values(), vec![None, None]);
        assert!(series(&[]).heat_values().is_empty());
    }

    #[test]
    fn traffic_values_keep_missing_bytes() {
        let mut s = series(&[1, 2]);
        s.buckets[0].bytes = None;
        assert_eq!(s.traffic_values(), vec![None, Some(200.0)]);
    }

    #[test]
    fn bucket_at_maps_edges_and_midpoints() {
        let s = series(&[1, 2, 3, 4]);
        assert_eq!(s.bucket_at(0.0), Some(0));
        assert_eq!(s.bucket_at(0.49), Some(1));
        assert_eq!(s.bucket_at(0.5), Some(2));
        assert_eq!(s.bucket_at(1.0), Some(3));
        assert_eq!(s.bucket_at(7.0), Some(3));
        assert_eq!(series(&[]).bucket_at(0.5), None);
        assert_eq!(s.bucket_at(f32::NAN), None);
    }

    #[test]
    fn downsample_keeps_group_maxima_and_gaps() {
        let values = [Some(1.0), Some(9.0), None, None, Some(4.0), Some(2.0)];
        assert_eq!(downsample_max(&values, 3), vec![Some(9.0), None, Some(4.0)]);
        assert_eq!(downsample_max(&values, 6), values.to_vec());
        assert_eq!(downsample_max(&values, 2), vec![Some(9.0), Some(4.0)]);
    }

    #[test]
    fn set_series_keeps_the_cursor_and_fills_the_band() {
        let mut s = state(ScrubSpan::Hour);
        s.drag_to(NOW - 10 * STEP_MS);
        let entries: Vec<u32> = (0..300).collect();
        s.set_series(Some(series(&entries)), &clock());
        assert_eq!(s.position(), ScrubPosition::At(NOW - 10 * STEP_MS));
        assert_eq!(s.band.len(), DISPLAY_COLUMNS);
        assert_eq!(s.band[DISPLAY_COLUMNS - 1], Some(100.0));
        s.set_series(None, &clock());
        assert!(s.band.is_empty());
    }

    #[test]
    fn detail_names_the_bucket_under_the_cursor() {
        let mut s = state(ScrubSpan::Hour);
        s.set_series(Some(series(&[1, 2, 3, 4])), &clock());
        assert!(s.detail(UtcOffset::UTC).contains("4 entries"));
        s.drag_to(NOW - HOUR_MS);
        assert!(s.detail(UtcOffset::UTC).contains("1 entries"));
    }

    #[test]
    fn ticks_align_to_local_steps() {
        let offset = UtcOffset::from_hms(5, 30, 0).unwrap();
        let ticks = tick_times(NOW - HOUR_MS, NOW, 15 * STEP_MS, offset);
        assert!(ticks
            .iter()
            .all(|t| (t + 5 * HOUR_MS + 30 * STEP_MS) % (15 * STEP_MS) == 0));
        assert_eq!(ticks.len(), 3);
        assert!(ticks.iter().all(|t| *t > NOW - HOUR_MS && *t < NOW));
    }

    #[test]
    fn keys_map_to_cursor_actions() {
        let named = |n| ScrubKey::from_key(&Key::Named(n));
        assert_eq!(named(Named::ArrowLeft), Some(ScrubKey::Step(-1)));
        assert_eq!(named(Named::ArrowRight), Some(ScrubKey::Step(1)));
        assert_eq!(named(Named::PageUp), Some(ScrubKey::Step(-10)));
        assert_eq!(named(Named::PageDown), Some(ScrubKey::Step(10)));
        assert_eq!(named(Named::End), Some(ScrubKey::Live));
        assert_eq!(named(Named::Enter), None);
    }

    #[test]
    fn heat_band_is_clear_at_zero_and_stronger_when_hotter() {
        let p = Palette::default();
        assert_eq!(p.heat_band(0.0).a, 0.0);
        assert!(p.heat_band(10.0).a < p.heat_band(90.0).a);
    }

    #[test]
    fn view_builds_in_both_modes() {
        #[derive(Clone)]
        enum Msg {
            Nop,
        }
        let p = Palette::default();
        let c = clock();
        let mut s = state(ScrubSpan::Hour);
        s.set_bounds(NOW - 2 * HOUR_MS, NOW);
        for series in [None, Some(series(&[1, 2, 3]))] {
            s.set_series(series, &c);
            for live in [true, false] {
                if live {
                    s.go_live();
                } else {
                    s.drag_to(NOW - 10 * STEP_MS);
                }
                let _: Element<'_, Msg> = view(&s, &p, &c, UtcOffset::UTC)
                    .on_drag(|_| Msg::Nop)
                    .on_commit(Msg::Nop)
                    .on_step(|_| Msg::Nop)
                    .on_live(Msg::Nop)
                    .on_span(|_| Msg::Nop)
                    .into();
            }
        }
        let _: Element<'_, Msg> = view(&s, &p, &c, UtcOffset::UTC).into();
    }
}
