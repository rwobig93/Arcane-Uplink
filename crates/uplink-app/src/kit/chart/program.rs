use std::time::Instant;

use iced::alignment::Vertical;
use iced::mouse::{self, Button, Cursor, ScrollDelta};
use iced::widget::canvas::{self, Action, Event, Frame, Geometry, Path, Stroke, Text};
use iced::widget::text::Alignment as TextAlign;
use iced::widget::Canvas;
use iced::{Color, Element, Length, Point, Rectangle, Renderer, Size, Theme};
use uplink_proto::query::{TimeRange, UnixMs};

use super::decimate::{Decimator, Sample};
use super::hover::{in_window, nearest_index, tooltip_origin};
use super::style::ChartColors;
use super::ticks::NiceScale;
use super::TooltipOrder;
use super::{ChartKind, ChartState};
use crate::format::time::{time_settings_generation, ClockStyle};
use crate::motion::{Animate, MotionClock};
use crate::theme::color::with_alpha;

const LABEL_SIZE: f32 = 11.0;
/// Rough advance of an 11 px glyph; canvas text cannot be measured before drawing.
const CHAR_WIDTH: f32 = LABEL_SIZE * 0.62;
const BRUSH_MIN_PX: f32 = 4.0;
const DEFAULT_MIN_SPAN_MS: i64 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct GridKey {
    window: TimeRange,
    lo: f32,
    hi: f32,
    colors: ChartColors,
    axes: bool,
    /// Axis labels are formatted text, so a zone or clock change must rebuild the grid.
    time_settings: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SeriesKey {
    revision: u64,
    moving: Option<Instant>,
    window: TimeRange,
    lo: f32,
    hi: f32,
    colors: ChartColors,
    axes: bool,
}

/// Most time ticks that fit `width` without their labels touching; `12:30 PM` is wider than `12:30`.
fn max_time_ticks(width: f32, style: ClockStyle) -> usize {
    let per_tick = match style {
        ClockStyle::H24 => 90.0,
        ClockStyle::H12 => 120.0,
    };
    ((width / per_tick) as usize).max(2)
}

/// Plot rectangle inside the canvas, leaving gutters for axis labels.
#[derive(Debug, Clone, Copy)]
struct Plot(Rectangle);

impl Plot {
    fn new(size: Size, axes: bool, gutter: f32) -> Self {
        let (left, right, top, bottom) = if axes {
            (gutter, 10.0, 8.0, 20.0)
        } else {
            (1.0, 1.0, 2.0, 1.0)
        };
        Self(Rectangle {
            x: left,
            y: top,
            width: (size.width - left - right).max(1.0),
            height: (size.height - top - bottom).max(1.0),
        })
    }

    fn right(&self) -> f32 {
        self.0.x + self.0.width
    }

    fn bottom(&self) -> f32 {
        self.0.y + self.0.height
    }

    fn y_px(&self, value: f32, lo: f32, hi: f32) -> f32 {
        let t = (value - lo) / (hi - lo);
        (self.bottom() - t * self.0.height).clamp(self.0.y, self.bottom())
    }

    fn contains(&self, p: Point) -> bool {
        self.0.contains(p)
    }
}

/// Pointer state kept by the canvas between events.
#[derive(Debug, Default)]
pub struct Pointer {
    hover: Option<Point>,
    /// Index last reported through `on_hover`, so moves within one point stay silent.
    hovered: Option<usize>,
    drag_from: Option<f32>,
    drag_to: f32,
}

/// Canvas view of a [`ChartState`], built by [`ChartState::view`].
pub struct Chart<'a, M> {
    state: &'a ChartState,
    clock: MotionClock,
    colors: ChartColors,
    on_select: Option<Box<dyn Fn(TimeRange) -> M + 'a>>,
    on_hover: Option<Box<dyn Fn(Option<UnixMs>) -> M + 'a>>,
    height: Length,
    axes: bool,
    wheel_zoom: bool,
    min_span_ms: i64,
}

impl<'a, M: 'a> Chart<'a, M> {
    pub(crate) fn new(state: &'a ChartState, clock: MotionClock, colors: ChartColors) -> Self {
        Self {
            state,
            clock,
            colors,
            on_select: None,
            on_hover: None,
            height: Length::Fixed(180.0),
            axes: true,
            wheel_zoom: true,
            min_span_ms: DEFAULT_MIN_SPAN_MS,
        }
    }

    /// Enables drag-to-brush and wheel zoom, both reporting the chosen x window.
    pub fn on_select(mut self, f: impl Fn(TimeRange) -> M + 'a) -> Self {
        self.on_select = Some(Box::new(f));
        self
    }

    /// Reports the timestamp of the nearest visible point when the hovered point changes, and
    /// `None` once the cursor leaves the plot area.
    pub fn on_hover(mut self, f: impl Fn(Option<UnixMs>) -> M + 'a) -> Self {
        self.on_hover = Some(Box::new(f));
        self
    }

    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.height = height.into();
        self
    }

    /// Hides axes, grid and gutters for compact embeds.
    pub fn axes(mut self, axes: bool) -> Self {
        self.axes = axes;
        self
    }

    /// Wheel zoom captures scroll events; turn it off for charts inside scrollables.
    pub fn wheel_zoom(mut self, enabled: bool) -> Self {
        self.wheel_zoom = enabled;
        self
    }

    /// Narrowest window wheel zoom may reach.
    pub fn min_span_ms(mut self, ms: i64) -> Self {
        self.min_span_ms = ms.max(1);
        self
    }

    /// Plot area for a canvas of `size`. The left gutter fits the widest y label of the target
    /// scale, so it holds still while the bounds ease.
    fn plot(&self, size: Size) -> Plot {
        if !self.axes {
            return Plot::new(size, false, 0.0);
        }
        let (lo, hi) = self.state.y_target();
        let widest = NiceScale::new(lo, hi, y_tick_budget(size.height - 28.0))
            .ticks
            .iter()
            .map(|t| self.state.value_format.format(*t).chars().count())
            .max()
            .unwrap_or(1);
        Plot::new(
            size,
            true,
            (widest as f32 * CHAR_WIDTH + 12.0).clamp(28.0, 120.0),
        )
    }

    /// Index of the visible sample nearest to the chart-local `x`.
    fn nearest_visible(&self, plot: Plot, x: f32) -> Option<usize> {
        let window = self.state.window()?;
        let xs = &self.state.data.xs;
        let at = Decimator::new(window, plot.0.width).ms_at(x - plot.0.x);
        nearest_index(xs, in_window(xs, window), at)
    }

    /// Message for a hover change; `None` while the nearest point is unchanged.
    fn hover_message(&self, pointer: &mut Pointer, over: Option<Point>, plot: Plot) -> Option<M> {
        let on_hover = self.on_hover.as_ref()?;
        let index = over.and_then(|p| self.nearest_visible(plot, p.x));
        if index == pointer.hovered {
            return None;
        }
        pointer.hovered = index;
        Some(on_hover(index.map(|i| self.state.data.xs[i])))
    }

    fn series_color(&self, index: usize) -> Color {
        self.colors.resolve(&self.state.data.series[index], index)
    }

    fn visible_indices(&self) -> Vec<usize> {
        (0..self.state.data.series.len())
            .filter(|&i| !self.state.is_hidden(i))
            .collect()
    }

    fn draw_grid(&self, frame: &mut Frame, plot: Plot, window: TimeRange, lo: f32, hi: f32) {
        if !self.axes {
            return;
        }
        let grid = Stroke::default()
            .with_color(self.colors.grid)
            .with_width(1.0);
        let max_y = y_tick_budget(plot.0.height);
        let epsilon = (hi - lo) * 1e-4;
        for tick in NiceScale::new(lo, hi, max_y).ticks {
            if tick < lo - epsilon || tick > hi + epsilon {
                continue;
            }
            let y = plot.y_px(tick, lo, hi).round() + 0.5;
            frame.stroke(
                &Path::line(Point::new(plot.0.x, y), Point::new(plot.right(), y)),
                grid,
            );
            frame.fill_text(self.label(
                self.state.value_format.format(tick),
                Point::new(plot.0.x - 6.0, y),
                TextAlign::Right,
                Vertical::Center,
            ));
        }

        let dec = Decimator::new(window, plot.0.width);
        let max_x = max_time_ticks(plot.0.width, ClockStyle::current());
        for tick in self.state.time_axis().ticks(window, max_x) {
            let x = (plot.0.x + dec.x_px(tick.at)).round() + 0.5;
            frame.stroke(
                &Path::line(Point::new(x, plot.0.y), Point::new(x, plot.bottom())),
                grid,
            );
            frame.fill_text(self.label(
                tick.label,
                Point::new(x, plot.bottom() + 4.0),
                TextAlign::Center,
                Vertical::Top,
            ));
        }
    }

    fn label(&self, content: String, position: Point, x: TextAlign, y: Vertical) -> Text {
        Text {
            content,
            position,
            color: self.colors.axis_text,
            size: LABEL_SIZE.into(),
            align_x: x,
            align_y: y,
            ..Text::default()
        }
    }

    fn draw_series(&self, frame: &mut Frame, plot: Plot, window: TimeRange, lo: f32, hi: f32) {
        let data = &self.state.data;
        if data.xs.is_empty() {
            return;
        }
        let span = data.visible_span(window);
        let dec = Decimator::new(window, plot.0.width);
        if self.state.kind == ChartKind::StackedBar {
            self.draw_bars(frame, plot, window, lo, hi);
            return;
        }
        let baseline = plot.y_px(0.0_f32.clamp(lo, hi), lo, hi);
        for index in self.visible_indices() {
            let color = self.series_color(index);
            let values = self.state.eased[index].current(&self.clock);
            let samples = dec.run(&data.xs, &values, span.clone());
            for run in samples.split(|s| *s == Sample::Gap) {
                let points: Vec<Point> = run
                    .iter()
                    .filter_map(|s| match *s {
                        Sample::At { x, value } => {
                            Some(Point::new(plot.0.x + x, plot.y_px(value, lo, hi)))
                        }
                        Sample::Gap => None,
                    })
                    .collect();
                let points = clip_x(&points, plot.0.x, plot.right());
                match points.as_slice() {
                    [] => {}
                    [single] => frame.fill(&Path::circle(*single, 1.5), color),
                    [first, .., last] => {
                        if self.state.kind == ChartKind::Area {
                            let area = Path::new(|b| {
                                b.move_to(Point::new(first.x, baseline));
                                for p in &points {
                                    b.line_to(*p);
                                }
                                b.line_to(Point::new(last.x, baseline));
                                b.close();
                            });
                            frame.fill(&area, with_alpha(color, color.a * 0.16));
                        }
                        let line = Path::new(|b| {
                            b.move_to(*first);
                            for p in &points[1..] {
                                b.line_to(*p);
                            }
                        });
                        frame.stroke(&line, Stroke::default().with_color(color).with_width(1.6));
                    }
                }
            }
        }
    }

    fn bar_width(&self, plot: Plot, dec: &Decimator, span: std::ops::Range<usize>) -> f32 {
        let xs = &self.state.data.xs[span];
        let spacing = xs
            .windows(2)
            .map(|w| dec.x_px(w[1]) - dec.x_px(w[0]))
            .filter(|d| *d > 0.0)
            .fold(f32::INFINITY, f32::min);
        let spacing = if spacing.is_finite() {
            spacing
        } else {
            plot.0.width / 4.0
        };
        (spacing * 0.7).clamp(1.0, 48.0)
    }

    fn draw_bars(&self, frame: &mut Frame, plot: Plot, window: TimeRange, lo: f32, hi: f32) {
        let data = &self.state.data;
        let span = in_window(&data.xs, window);
        let dec = Decimator::new(window, plot.0.width);
        let width = self.bar_width(plot, &dec, span.clone());
        let visible = self.visible_indices();
        for i in span {
            let x = plot.0.x + dec.x_px(data.xs[i]) - width / 2.0;
            let mut base = 0.0_f32;
            for &series in &visible {
                let Some(value) = self.state.eased[series].current_at(i, &self.clock) else {
                    continue;
                };
                if value <= 0.0 {
                    continue;
                }
                let top = plot.y_px(base + value, lo, hi);
                let bottom = plot.y_px(base, lo, hi);
                if bottom - top >= 0.5 {
                    frame.fill_rectangle(
                        Point::new(x, top),
                        Size::new(width, bottom - top),
                        self.series_color(series),
                    );
                }
                base += value;
            }
        }
    }

    /// Sample the overlay marks and where its tooltip hangs: the local cursor wins, otherwise
    /// the linked chart's guide when it falls inside the window.
    fn overlay_target(
        &self,
        pointer: &Pointer,
        plot: Plot,
        window: TimeRange,
    ) -> Option<(usize, Anchor)> {
        if let Some(cursor) = pointer.hover {
            let index = self.nearest_visible(plot, cursor.x)?;
            return Some((index, Anchor::Cursor(cursor)));
        }
        let guide = self.state.guide.filter(|ms| window.contains(*ms))?;
        let xs = &self.state.data.xs;
        let index = nearest_index(xs, in_window(xs, window), guide)?;
        let x = plot.0.x + Decimator::new(window, plot.0.width).x_px(xs[index]);
        Some((index, Anchor::Guide(Point::new(x, plot.0.y))))
    }

    fn draw_overlay(&self, frame: &mut Frame, pointer: &Pointer, plot: Plot, window: TimeRange) {
        if let Some(from) = pointer.drag_from {
            let (a, b) = (from.min(pointer.drag_to), from.max(pointer.drag_to));
            frame.fill_rectangle(
                Point::new(a, plot.0.y),
                Size::new(b - a, plot.0.height),
                self.colors.brush,
            );
            return;
        }
        let data = &self.state.data;
        let dec = Decimator::new(window, plot.0.width);
        let Some((index, anchor)) = self.overlay_target(pointer, plot, window) else {
            return;
        };
        let cursor = anchor.point();
        let x = plot.0.x + dec.x_px(data.xs[index]);
        frame.stroke(
            &Path::line(Point::new(x, plot.0.y), Point::new(x, plot.bottom())),
            Stroke::default()
                .with_color(self.colors.crosshair)
                .with_width(1.0),
        );

        let (lo, hi) = self.state.y_bounds(&self.clock);
        let mut lines = vec![(
            self.state.time_axis().point_label(data.xs[index], window),
            self.colors.tooltip_text,
        )];
        let mut stack = 0.0_f32;
        let mut rows: Vec<TooltipRow<String>> = Vec::new();
        for series in self.visible_indices() {
            let shown = self.state.eased[series].current_at(index, &self.clock);
            let target = data.series[series].values[index];
            let color = self.series_color(series);
            if let Some(value) = shown {
                let y_value = if self.state.kind == ChartKind::StackedBar {
                    stack += value.max(0.0);
                    stack
                } else {
                    value
                };
                let dot = Point::new(x, plot.y_px(y_value, lo, hi));
                frame.fill(&Path::circle(dot, 3.0), color);
            }
            let value =
                target.map_or_else(|| "-".to_owned(), |v| self.state.value_format.format(v));
            rows.push(TooltipRow {
                value: target,
                content: format!("{}  {value}", data.series[series].label),
                color,
                pinned_last: data.series[series].pinned_last,
            });
        }
        sort_tooltip_rows(&mut rows, self.state.tooltip_order);
        lines.extend(rows.into_iter().map(|row| (row.content, row.color)));
        if let Some(label) = &self.state.tooltip_total {
            let total = self.state.value_format.format(self.state.total_at(index));
            lines.push((format!("{label}  {total}"), self.colors.tooltip_text));
        }

        let line_height = LABEL_SIZE + 5.0;
        let widest = lines
            .iter()
            .map(|(l, _)| l.chars().count())
            .max()
            .unwrap_or(0);
        let size = Size::new(
            widest as f32 * CHAR_WIDTH + 16.0,
            lines.len() as f32 * line_height + 10.0,
        );
        let area = Rectangle::new(Point::ORIGIN, frame.size());
        let origin = tooltip_origin(cursor, size, area);
        let panel = Path::rounded_rectangle(origin, size, 6.0.into());
        frame.fill(&panel, self.colors.tooltip_background);
        frame.stroke(
            &panel,
            Stroke::default()
                .with_color(self.colors.tooltip_border)
                .with_width(1.0),
        );
        for (row, (content, color)) in lines.into_iter().enumerate() {
            frame.fill_text(Text {
                content,
                position: Point::new(origin.x + 8.0, origin.y + 5.0 + row as f32 * line_height),
                color,
                size: LABEL_SIZE.into(),
                ..Text::default()
            });
        }
    }

    fn selection(&self, plot: Plot, from_px: f32, to_px: f32) -> Option<TimeRange> {
        let window = self.state.window()?;
        let dec = Decimator::new(window, plot.0.width);
        let (a, b) = (from_px.min(to_px), from_px.max(to_px));
        let range = TimeRange::new(dec.ms_at(a - plot.0.x), dec.ms_at(b - plot.0.x));
        range.is_valid().then_some(range)
    }

    fn zoom(&self, plot: Plot, cursor_x: f32, lines: f32) -> Option<TimeRange> {
        let window = self.state.window()?;
        let dec = Decimator::new(window, plot.0.width);
        let anchor = dec.ms_at(cursor_x - plot.0.x);
        let span = window.duration_ms().max(1) as f64;
        let next = (span * 0.85_f64.powf(f64::from(lines))).max(self.min_span_ms as f64);
        let ratio = next / span;
        let start = anchor - ((anchor - window.start_unix_ms) as f64 * ratio).round() as i64;
        let range = TimeRange::new(start, start + next.round() as i64);
        (range != window && range.is_valid()).then_some(range)
    }
}

/// Where the tooltip hangs off the crosshair.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Anchor {
    Cursor(Point),
    /// Top of the plot at the guide line, so the box stays clear of the hovered chart.
    Guide(Point),
}

impl Anchor {
    /// Point `tooltip_origin` offsets the box from.
    fn point(self) -> Point {
        match self {
            Self::Cursor(p) => p,
            Self::Guide(p) => Point::new(p.x, p.y - 14.0),
        }
    }
}

/// One tooltip line before ordering.
struct TooltipRow<T> {
    value: Option<f32>,
    content: T,
    color: Color,
    pinned_last: bool,
}

/// Orders tooltip rows by hovered value; the sort is stable so ties keep series order.
/// Pinned rows follow all others in either order.
fn sort_tooltip_rows<T>(rows: &mut [TooltipRow<T>], order: TooltipOrder) {
    rows.sort_by(|a, b| {
        a.pinned_last.cmp(&b.pinned_last).then_with(|| {
            if order != TooltipOrder::ValueDesc {
                return std::cmp::Ordering::Equal;
            }
            match (a.value, b.value) {
                (Some(x), Some(y)) => y.total_cmp(&x),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            }
        })
    });
}

/// Horizontal grid lines that fit a plot of this height, about one per 36 px.
fn y_tick_budget(plot_height: f32) -> usize {
    ((plot_height / 36.0) as usize).max(2)
}

/// Clips a polyline to `x0..=x1`; only the ends can lie outside because the visible span
/// holds a single neighbour per side.
fn clip_x(points: &[Point], x0: f32, x1: f32) -> Vec<Point> {
    let lerp = |a: Point, b: Point, x: f32| {
        let t = (x - a.x) / (b.x - a.x);
        Point::new(x, a.y + (b.y - a.y) * t)
    };
    let mut out = Vec::with_capacity(points.len());
    for (i, &p) in points.iter().enumerate() {
        let inside = p.x >= x0 && p.x <= x1;
        if inside {
            if let Some(&prev) = i.checked_sub(1).and_then(|j| points.get(j)) {
                if prev.x < x0 {
                    out.push(lerp(prev, p, x0));
                }
            }
            out.push(p);
        } else if let Some(&prev) = i.checked_sub(1).and_then(|j| points.get(j)) {
            if prev.x >= x0 && prev.x <= x1 {
                out.push(lerp(prev, p, if p.x > x1 { x1 } else { x0 }));
            } else if prev.x < x0 && p.x > x1 {
                out.push(lerp(prev, p, x0));
                out.push(lerp(prev, p, x1));
            }
        }
    }
    out
}

impl<M> canvas::Program<M> for Chart<'_, M> {
    type State = Pointer;

    fn update(
        &self,
        pointer: &mut Pointer,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<Action<M>> {
        let plot = self.plot(bounds.size());
        let position = cursor.position_in(bounds);
        let in_plot = position.filter(|p| plot.contains(*p));
        let Event::Mouse(event) = event else {
            return None;
        };
        match event {
            mouse::Event::CursorMoved { .. } => {
                if pointer.drag_from.is_some() {
                    pointer.drag_to = position
                        .map_or(pointer.drag_to, |p| p.x)
                        .clamp(plot.0.x, plot.right());
                    return Some(Action::request_redraw());
                }
                let message = self.hover_message(pointer, in_plot, plot);
                if in_plot == pointer.hover {
                    return message.map(Action::publish);
                }
                pointer.hover = in_plot;
                Some(message.map_or_else(Action::request_redraw, Action::publish))
            }
            mouse::Event::CursorLeft => {
                let message = self.hover_message(pointer, None, plot);
                let was_hovering = pointer.hover.take().is_some();
                match message {
                    Some(m) => Some(Action::publish(m)),
                    None => was_hovering.then(Action::request_redraw),
                }
            }
            mouse::Event::ButtonPressed(Button::Left) => {
                let p = in_plot?;
                self.on_select.as_ref()?;
                pointer.drag_from = Some(p.x);
                pointer.drag_to = p.x;
                Some(Action::request_redraw().and_capture())
            }
            mouse::Event::ButtonReleased(Button::Left) => {
                let from = pointer.drag_from.take()?;
                let on_select = self.on_select.as_ref()?;
                if (pointer.drag_to - from).abs() >= BRUSH_MIN_PX {
                    if let Some(range) = self.selection(plot, from, pointer.drag_to) {
                        return Some(Action::publish(on_select(range)).and_capture());
                    }
                }
                Some(Action::request_redraw())
            }
            mouse::Event::WheelScrolled { delta } => {
                let p = in_plot?;
                let on_select = self.on_select.as_ref().filter(|_| self.wheel_zoom)?;
                let lines = match *delta {
                    ScrollDelta::Lines { y, .. } => y,
                    ScrollDelta::Pixels { y, .. } => y / 40.0,
                };
                if lines == 0.0 {
                    return None;
                }
                let range = self.zoom(plot, p.x, lines)?;
                Some(Action::publish(on_select(range)).and_capture())
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        pointer: &Pointer,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<Geometry> {
        let size = bounds.size();
        let plot = self.plot(size);
        let Some(window) = self.state.window() else {
            return Vec::new();
        };
        let (lo, hi) = self.state.y_bounds(&self.clock);
        let moving = self
            .state
            .is_animating(&self.clock)
            .then(|| self.clock.now());

        let grid_key = GridKey {
            window,
            lo,
            hi,
            colors: self.colors,
            axes: self.axes,
            time_settings: time_settings_generation(),
        };
        let series_key = SeriesKey {
            revision: self.state.revision,
            moving,
            window,
            lo,
            hi,
            colors: self.colors,
            axes: self.axes,
        };
        let mut layers = vec![
            self.state.grid_cache.draw(renderer, size, grid_key, |f| {
                self.draw_grid(f, plot, window, lo, hi)
            }),
            self.state
                .series_cache
                .draw(renderer, size, series_key, |f| {
                    self.draw_series(f, plot, window, lo, hi)
                }),
        ];
        if pointer.hover.is_some() || pointer.drag_from.is_some() || self.state.guide.is_some() {
            let mut frame = Frame::new(renderer, size);
            self.draw_overlay(&mut frame, pointer, plot, window);
            layers.push(frame.into_geometry());
        }
        layers
    }

    fn mouse_interaction(
        &self,
        pointer: &Pointer,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> mouse::Interaction {
        let plot = self.plot(bounds.size());
        let over = cursor.position_in(bounds).is_some_and(|p| plot.contains(p));
        if pointer.drag_from.is_some() || (over && self.on_select.is_some()) {
            mouse::Interaction::Crosshair
        } else {
            mouse::Interaction::default()
        }
    }
}

impl<'a, M: 'a> From<Chart<'a, M>> for Element<'a, M> {
    fn from(chart: Chart<'a, M>) -> Self {
        let height = chart.height;
        Canvas::new(chart).width(Length::Fill).height(height).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twelve_hour_labels_get_fewer_ticks() {
        assert_eq!(max_time_ticks(720.0, ClockStyle::H24), 8);
        assert_eq!(max_time_ticks(720.0, ClockStyle::H12), 6);
        assert_eq!(max_time_ticks(50.0, ClockStyle::H12), 2);
    }

    #[test]
    fn a_new_time_setting_generation_invalidates_the_grid() {
        let key = |time_settings| GridKey {
            window: TimeRange::new(0, 10),
            lo: 0.0,
            hi: 1.0,
            colors: ChartColors::from_palette(&crate::theme::Palette::default()),
            axes: true,
            time_settings,
        };
        assert_eq!(key(1), key(1));
        assert_ne!(key(1), key(2));
    }

    fn row(
        value: Option<f32>,
        content: &'static str,
        pinned_last: bool,
    ) -> TooltipRow<&'static str> {
        TooltipRow {
            value,
            content,
            color: Color::BLACK,
            pinned_last,
        }
    }

    fn names(rows: &[TooltipRow<&'static str>]) -> Vec<&'static str> {
        rows.iter().map(|r| r.content).collect()
    }

    #[test]
    fn tooltip_value_desc_puts_missing_last() {
        let mut rows = vec![
            row(Some(1.0), "a", false),
            row(None, "b", false),
            row(Some(9.0), "c", false),
            row(Some(1.0), "d", false),
        ];
        sort_tooltip_rows(&mut rows, TooltipOrder::ValueDesc);
        assert_eq!(names(&rows), ["c", "a", "d", "b"]);
    }

    #[test]
    fn tooltip_series_order_is_untouched() {
        let mut rows = vec![row(Some(1.0), "a", false), row(Some(9.0), "b", false)];
        sort_tooltip_rows(&mut rows, TooltipOrder::Series);
        assert_eq!(names(&rows), ["a", "b"]);
    }

    #[test]
    fn pinned_rows_stay_last_even_when_largest() {
        let build = || {
            vec![
                row(Some(99.0), "other", true),
                row(Some(1.0), "a", false),
                row(Some(5.0), "b", false),
            ]
        };
        let mut rows = build();
        sort_tooltip_rows(&mut rows, TooltipOrder::ValueDesc);
        assert_eq!(names(&rows), ["b", "a", "other"]);
        let mut rows = build();
        sort_tooltip_rows(&mut rows, TooltipOrder::Series);
        assert_eq!(names(&rows), ["a", "b", "other"]);
    }

    #[test]
    fn clip_interpolates_edge_neighbours() {
        let pts = [
            Point::new(-10.0, 0.0),
            Point::new(10.0, 20.0),
            Point::new(30.0, 0.0),
        ];
        let out = clip_x(&pts, 0.0, 20.0);
        assert_eq!(
            out,
            vec![
                Point::new(0.0, 10.0),
                Point::new(10.0, 20.0),
                Point::new(20.0, 10.0)
            ]
        );
    }

    #[test]
    fn clip_keeps_segment_spanning_the_plot() {
        let pts = [Point::new(-10.0, 0.0), Point::new(30.0, 40.0)];
        let out = clip_x(&pts, 0.0, 20.0);
        assert_eq!(out, vec![Point::new(0.0, 10.0), Point::new(20.0, 30.0)]);
    }
}

#[cfg(test)]
mod hover_tests {
    use std::time::Instant;

    use iced::widget::canvas::Program;

    use super::*;
    use crate::kit::chart::{ChartData, Series};
    use crate::theme::Palette;

    const BOUNDS: Rectangle = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 400.0,
        height: 180.0,
    };

    fn state() -> (ChartState, MotionClock) {
        let clock = MotionClock::new(Instant::now(), true);
        let mut state = ChartState::new(ChartKind::Line);
        let data = ChartData::new(vec![0, 100, 200, 300, 400])
            .with_series(Series::new("a", vec![Some(1.0); 5]));
        state.set_data(data, &clock);
        (state, clock)
    }

    /// Cursor x inside the plot at `ms`.
    fn x_at(chart: &Chart<'_, Option<UnixMs>>, ms: UnixMs) -> f32 {
        let plot = chart.plot(BOUNDS.size());
        let window = chart.state.window().unwrap();
        plot.0.x + Decimator::new(window, plot.0.width).x_px(ms)
    }

    fn move_to(
        chart: &Chart<'_, Option<UnixMs>>,
        pointer: &mut Pointer,
        x: f32,
    ) -> Option<Option<UnixMs>> {
        let plot = chart.plot(BOUNDS.size());
        let at = Point::new(x, plot.0.y + plot.0.height / 2.0);
        let event = Event::Mouse(mouse::Event::CursorMoved { position: at });
        let action = chart.update(pointer, &event, BOUNDS, Cursor::Available(at))?;
        action.into_inner().0
    }

    #[test]
    fn publishes_only_when_the_nearest_point_changes() {
        let (state, clock) = state();
        let chart: Chart<'_, Option<UnixMs>> =
            state.view(&clock, &Palette::default()).on_hover(|ms| ms);
        let mut pointer = Pointer::default();

        assert_eq!(
            move_to(&chart, &mut pointer, x_at(&chart, 98)),
            Some(Some(100))
        );
        assert_eq!(move_to(&chart, &mut pointer, x_at(&chart, 104)), None);
        assert_eq!(
            move_to(&chart, &mut pointer, x_at(&chart, 296)),
            Some(Some(300))
        );
    }

    #[test]
    fn publishes_none_when_the_cursor_leaves() {
        let (state, clock) = state();
        let chart: Chart<'_, Option<UnixMs>> =
            state.view(&clock, &Palette::default()).on_hover(|ms| ms);
        let mut pointer = Pointer::default();
        move_to(&chart, &mut pointer, x_at(&chart, 200));

        let left = chart.update(
            &mut pointer,
            &Event::Mouse(mouse::Event::CursorLeft),
            BOUNDS,
            Cursor::Unavailable,
        );
        assert_eq!(left.and_then(|a| a.into_inner().0), Some(None));

        let again = chart.update(
            &mut pointer,
            &Event::Mouse(mouse::Event::CursorLeft),
            BOUNDS,
            Cursor::Unavailable,
        );
        assert!(again.is_none());
    }

    #[test]
    fn publishes_none_when_the_cursor_exits_the_plot_area() {
        let (state, clock) = state();
        let chart: Chart<'_, Option<UnixMs>> =
            state.view(&clock, &Palette::default()).on_hover(|ms| ms);
        let mut pointer = Pointer::default();
        move_to(&chart, &mut pointer, x_at(&chart, 200));

        assert_eq!(move_to(&chart, &mut pointer, -5.0), Some(None));
    }

    #[test]
    fn charts_without_on_hover_publish_nothing() {
        let (state, clock) = state();
        let chart: Chart<'_, Option<UnixMs>> = state.view(&clock, &Palette::default());
        let mut pointer = Pointer::default();
        assert_eq!(move_to(&chart, &mut pointer, x_at(&chart, 200)), None);
    }

    fn guided_state(guide: Option<UnixMs>) -> (ChartState, MotionClock) {
        let (mut state, clock) = state();
        state.set_guide(guide);
        (state, clock)
    }

    #[test]
    fn a_guide_marks_the_nearest_sample_when_nothing_is_hovered() {
        let (state, clock) = guided_state(Some(204));
        let chart: Chart<'_, Option<UnixMs>> = state.view(&clock, &Palette::default());
        let plot = chart.plot(BOUNDS.size());
        let window = state.window().unwrap();
        let (index, anchor) = chart
            .overlay_target(&Pointer::default(), plot, window)
            .unwrap();
        assert_eq!(index, 2);
        assert!(
            matches!(anchor, Anchor::Guide(p) if (p.x - x_at(&chart, 200)).abs() < 0.01 && p.y == plot.0.y)
        );
    }

    #[test]
    fn local_hover_overrides_the_guide() {
        let (state, clock) = guided_state(Some(400));
        let chart: Chart<'_, Option<UnixMs>> = state.view(&clock, &Palette::default());
        let plot = chart.plot(BOUNDS.size());
        let window = state.window().unwrap();
        let at = Point::new(x_at(&chart, 100), plot.0.y + 10.0);
        let pointer = Pointer {
            hover: Some(at),
            ..Pointer::default()
        };
        let (index, anchor) = chart.overlay_target(&pointer, plot, window).unwrap();
        assert_eq!(index, 1);
        assert_eq!(anchor, Anchor::Cursor(at));
    }

    #[test]
    fn a_guide_outside_the_window_draws_nothing() {
        let (state, clock) = guided_state(Some(9_000));
        let chart: Chart<'_, Option<UnixMs>> = state.view(&clock, &Palette::default());
        let plot = chart.plot(BOUNDS.size());
        let window = state.window().unwrap();
        assert!(chart
            .overlay_target(&Pointer::default(), plot, window)
            .is_none());
    }

    #[test]
    fn an_unchanged_guide_requests_no_redraws() {
        let (state, clock) = guided_state(Some(200));
        let chart: Chart<'_, Option<UnixMs>> =
            state.view(&clock, &Palette::default()).on_hover(|ms| ms);
        let mut pointer = Pointer::default();
        assert_eq!(move_to(&chart, &mut pointer, -5.0), None);
        let outside = Point::new(-5.0, 5.0);
        let event = Event::Mouse(mouse::Event::CursorMoved { position: outside });
        assert!(chart
            .update(&mut pointer, &event, BOUNDS, Cursor::Available(outside))
            .is_none());
    }
}
