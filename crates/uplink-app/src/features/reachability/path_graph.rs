//! Canvas path graph: the computed [`PathLayout`] drawn as rune-styled hop nodes joined by
//! severity-coloured curves.
//!
//! Node colours, positions and appearance ease when a new run changes the layout (snapping
//! under reduced motion). Drag pans, the wheel zooms around the cursor, a click on a node opens
//! it, right-click on a node asks for its menu and right-click elsewhere resets the view, and
//! hovering a node shows its details. Danger edges carry a travelling pulse while
//! motion is allowed; the canvas paces its own window for it, so the pulse never asks the app
//! for frames.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::advanced::layout;
use iced::advanced::renderer::{self, Quad};
use iced::advanced::text::{self as core_text, LineHeight, Shaping, Wrapping};
use iced::advanced::widget::{self, tree::Tree};
use iced::advanced::{overlay, Clipboard, Layout, Shell, Widget};
use iced::advanced::{text::Renderer as _, Renderer as _};
use iced::alignment::Vertical;
use iced::mouse::{self, Button, Cursor, ScrollDelta};
use iced::widget::canvas::{self, Action, Event, Frame, Geometry, LineDash, Path, Stroke, Text};
use iced::widget::text::Alignment as TextAlign;
use iced::widget::Canvas;
use iced::{
    Border, Color, Element, Font, Length, Pixels, Point, Rectangle, Renderer, Shadow, Size, Theme,
    Vector,
};

use super::hop_format::{
    asn_label, format_loss, format_ms, host_label, location_label, severity_tone,
};
use super::model::path_layout::{HopSeverity, PathLayout, PathNode};
use crate::format::truncate_chars;
use crate::kit::chart::{is_moving, tooltip_origin, AnimatedTone, KeyedCache, Tone};
use crate::kit::spinner::loop_phase;
use crate::motion::{
    Animate, Animated, Easing, FramePace, MotionClock, MotionDuration, PacedFrame, ScrollGate,
};
use crate::theme::color::with_alpha;
use crate::theme::style::glow_intensity;
use crate::theme::Palette;

const NODE_W: f32 = 176.0;
const NODE_H: f32 = 76.0;
const CLIP: f32 = 11.0;
const MARGIN: f32 = 28.0;
const MIN_FIT_SCALE: f32 = 0.55;
const MIN_SCALE: f32 = 0.2;
const MAX_SCALE: f32 = 2.0;
/// Below this scale node text would be unreadable, so only shapes are drawn.
const TEXT_MIN_SCALE: f32 = 0.35;
/// A press released within this distance of where it started is a click, not a pan.
const CLICK_SLOP: f32 = 4.0;
const PULSE_PERIOD: Duration = Duration::from_millis(1600);
const TIP_SIZE: f32 = 11.0;
const TIP_CHAR_W: f32 = TIP_SIZE * 0.6;

/// Eased presentation of one node.
#[derive(Debug, Clone, Copy)]
struct NodeMotion {
    tone: AnimatedTone,
    x: Animated,
    y: Animated,
    appear: Animated,
}

impl NodeMotion {
    fn new(node: &PathNode, clock: &MotionClock, fade_in: bool) -> Self {
        let duration = MotionDuration::Slow;
        let mut appear = Animated::new(if fade_in { 0.0 } else { 1.0 }, duration, Easing::Standard);
        if fade_in {
            appear.set(1.0, clock);
        }
        Self {
            tone: AnimatedTone::new(tone_of(node), duration, Easing::Standard),
            x: Animated::new(node.x, duration, Easing::Standard),
            y: Animated::new(node.y, duration, Easing::Standard),
            appear,
        }
    }

    fn retarget(&mut self, node: &PathNode, clock: &MotionClock) {
        self.tone.set(tone_of(node), clock);
        self.x.set(node.x, clock);
        self.y.set(node.y, clock);
    }

    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.tone.is_animating(clock)
            || is_moving(&self.x, clock)
            || is_moving(&self.y, clock)
            || is_moving(&self.appear, clock)
    }
}

fn tone_of(node: &PathNode) -> Tone {
    if node.is_origin() {
        Tone::Accent
    } else {
        severity_tone(node.severity)
    }
}

/// Everything the cached layer's picture depends on.
#[derive(Debug, Clone, Copy, PartialEq)]
struct GraphKey {
    revision: u64,
    moving: Option<Instant>,
    size: Size,
    scale: f32,
    offset: Vector,
    palette: Palette,
    selected: Option<u8>,
}

#[derive(Debug, Default)]
pub struct PathGraph {
    layout: PathLayout,
    motion: HashMap<String, NodeMotion>,
    revision: u64,
    cache: KeyedCache<GraphKey>,
    /// The node under the cursor, shared with the overlay that draws its details. Hover is
    /// not part of the cached picture, so changing it never invalidates the cache.
    hover: Arc<Mutex<Option<NodeHover>>>,
}

/// The node under the cursor and where the cursor is inside the canvas.
#[derive(Debug, Clone, PartialEq)]
struct NodeHover {
    node: String,
    cursor: Point,
}

impl PathGraph {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn layout(&self) -> &PathLayout {
        &self.layout
    }

    /// Replaces the layout; surviving nodes ease to their new colour and position, new ones
    /// fade in. The first layout appears without a fade.
    pub fn set_layout(&mut self, layout: PathLayout, clock: &MotionClock) {
        if layout == self.layout {
            return;
        }
        let fade_in = !self.motion.is_empty();
        let mut previous = std::mem::take(&mut self.motion);
        for node in &layout.nodes {
            let motion = match previous.remove(&node.id) {
                Some(mut motion) => {
                    motion.retarget(node, clock);
                    motion
                }
                None => NodeMotion::new(node, clock, fade_in),
            };
            self.motion.insert(node.id.clone(), motion);
        }
        self.layout = layout;
        self.revision += 1;
    }

    /// Forgets the layout, so the next one appears without easing from the old target's path.
    pub fn clear(&mut self) {
        *self = Self {
            revision: self.revision + 1,
            ..Self::default()
        };
    }

    pub fn has_danger_edges(&self) -> bool {
        self.layout
            .edges
            .iter()
            .any(|e| e.severity == HopSeverity::Danger)
    }

    /// Whether the graph needs app frames: only while nodes ease. Danger pulses run for as long
    /// as the path stays lossy, and an app frame rebuilds and redraws every open window, so the
    /// canvas paces its own window for them instead.
    pub fn needs_frames(&self, clock: &MotionClock) -> bool {
        self.is_animating(clock)
    }

    /// Whether danger pulses travel under `gate`: they follow the main window's chart pace,
    /// but are not chart scrolling, so the smooth-scroll setting does not stop them.
    fn pulses_move(&self, clock: &MotionClock, gate: ScrollGate) -> bool {
        let gate = ScrollGate {
            smooth_scroll: true,
            ..gate
        };
        self.has_danger_edges() && FramePace::for_chart().scroll_allowed(gate, clock.reduced())
    }

    /// The canvas wrapped so the hovered node's details draw in an overlay layer above every
    /// node's text: a canvas draws all its geometry into one layer, where text always lands
    /// over meshes, so a tooltip drawn inside it would sit under the nodes' text.
    ///
    /// `selected` is the hop number drawn with a selection ring. `open` receives the hop a click
    /// landed on; `context` also receives the window position of a right press on it.
    pub fn view<'a, M: 'a>(
        &'a self,
        palette: Palette,
        clock: &MotionClock,
        height: f32,
        selected: Option<u8>,
        open: impl Fn(u8, Option<IpAddr>) -> M + 'a,
        context: impl Fn(u8, Option<IpAddr>, Point) -> M + 'a,
    ) -> Element<'a, M> {
        let canvas = Canvas::new(GraphProgram {
            graph: self,
            palette,
            clock: *clock,
            selected,
            open: Box::new(open),
            context: Box::new(context),
        })
        .width(Length::Fill)
        .height(height);
        HoverHost {
            content: canvas.into(),
            graph: self,
            palette,
            clock: *clock,
        }
        .into()
    }

    fn hover(&self) -> Option<NodeHover> {
        self.hover.lock().ok().and_then(|hover| hover.clone())
    }

    /// Records the hovered node and reports whether it changed.
    fn set_hover(&self, next: Option<NodeHover>) -> bool {
        let Ok(mut hover) = self.hover.lock() else {
            return false;
        };
        if *hover == next {
            return false;
        }
        *hover = next;
        true
    }

    fn position(&self, node: &PathNode, clock: &MotionClock) -> Point {
        self.motion
            .get(&node.id)
            .map_or(Point::new(node.x, node.y), |m| {
                Point::new(m.x.value(clock), m.y.value(clock))
            })
    }

    fn color(&self, node: &PathNode, palette: &Palette, clock: &MotionClock) -> Color {
        self.motion.get(&node.id).map_or_else(
            || tone_of(node).color(palette),
            |m| m.tone.color(palette, clock),
        )
    }

    fn appear(&self, id: &str, clock: &MotionClock) -> f32 {
        self.motion
            .get(id)
            .map_or(1.0, |m| m.appear.value(clock).clamp(0.0, 1.0))
    }

    /// Target-position bounds, so fitting does not chase easing nodes.
    fn content_bounds(&self) -> Rectangle {
        let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
        let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
        for node in &self.layout.nodes {
            min_x = min_x.min(node.x);
            max_x = max_x.max(node.x);
            min_y = min_y.min(node.y);
            max_y = max_y.max(node.y);
        }
        if !min_x.is_finite() {
            return Rectangle::new(Point::ORIGIN, Size::new(1.0, 1.0));
        }
        Rectangle {
            x: min_x - NODE_W / 2.0 - MARGIN,
            y: min_y - NODE_H / 2.0 - MARGIN,
            width: max_x - min_x + NODE_W + 2.0 * MARGIN,
            height: max_y - min_y + NODE_H + 2.0 * MARGIN,
        }
    }
}

impl Animate for PathGraph {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.motion.values().any(|m| m.is_animating(clock))
    }
}

/// `screen = world * scale + offset`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Viewport {
    scale: f32,
    offset: Vector,
}

impl Viewport {
    /// Fits the content, never below a readable scale nor above 1:1. Content that fits is
    /// centred; wider content starts at the origin so "This device" is always on screen first.
    fn fit(size: Size, content: Rectangle) -> Self {
        let fit = (size.width / content.width).min(size.height / content.height);
        let scale = fit.clamp(MIN_FIT_SCALE, 1.0);
        let width = content.width * scale;
        let x = if width <= size.width {
            (size.width - width) / 2.0
        } else {
            0.0
        };
        let y = (size.height - content.height * scale) / 2.0;
        Self {
            scale,
            offset: Vector::new(x - content.x * scale, y - content.y * scale),
        }
    }

    fn to_screen(self, p: Point) -> Point {
        Point::new(
            p.x * self.scale + self.offset.x,
            p.y * self.scale + self.offset.y,
        )
    }

    fn to_world(self, p: Point) -> Point {
        Point::new(
            (p.x - self.offset.x) / self.scale,
            (p.y - self.offset.y) / self.scale,
        )
    }
}

/// Pan, zoom and the pulse redraw pacing kept by the canvas between events.
#[derive(Debug, Clone, Copy)]
pub struct ViewState {
    zoom: f32,
    pan: Vector,
    drag: Option<(Point, Vector)>,
    paced: PacedFrame,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: Vector::ZERO,
            drag: None,
            paced: PacedFrame::default(),
        }
    }
}

struct GraphProgram<'a, M> {
    graph: &'a PathGraph,
    palette: Palette,
    clock: MotionClock,
    selected: Option<u8>,
    open: Box<dyn Fn(u8, Option<IpAddr>) -> M + 'a>,
    context: Box<dyn Fn(u8, Option<IpAddr>, Point) -> M + 'a>,
}

impl<M> GraphProgram<'_, M> {
    fn base(&self, size: Size) -> Viewport {
        Viewport::fit(size, self.graph.content_bounds())
    }

    /// Records a redraw of the canvas's window and asks that window alone for the next one
    /// while the pulses travel.
    fn pace_pulses(
        &self,
        view: &mut ViewState,
        event: &Event,
        gate: ScrollGate,
    ) -> Option<Action<M>> {
        view.paced
            .on_event(Some(FramePace::for_chart()), event, &self.clock, |clock| {
                self.graph.pulses_move(clock, gate)
            })
    }

    fn viewport(&self, size: Size, view: &ViewState) -> Viewport {
        let base = self.base(size);
        Viewport {
            scale: base.scale * view.zoom,
            offset: Vector::new(
                base.offset.x * view.zoom + view.pan.x,
                base.offset.y * view.zoom + view.pan.y,
            ),
        }
    }

    /// Topmost node whose eased rectangle contains `cursor`.
    fn node_at(&self, vp: Viewport, cursor: Point) -> Option<&PathNode> {
        let world = vp.to_world(cursor);
        self.graph.layout.nodes.iter().rev().find(|node| {
            let c = self.graph.position(node, &self.clock);
            (world.x - c.x).abs() <= NODE_W / 2.0 && (world.y - c.y).abs() <= NODE_H / 2.0
        })
    }

    /// The hop (never the origin) under `cursor`.
    fn hop_at(&self, vp: Viewport, cursor: Point) -> Option<(u8, Option<IpAddr>)> {
        self.node_at(vp, cursor)
            .filter(|node| !node.is_origin())
            .map(|node| (node.ttl, node.address))
    }

    fn edge_points(&self, vp: Viewport, source: &PathNode, target: &PathNode) -> [Point; 4] {
        let s = vp.to_screen(self.graph.position(source, &self.clock));
        let t = vp.to_screen(self.graph.position(target, &self.clock));
        let half = NODE_W / 2.0 * vp.scale;
        let from = Point::new(s.x + half, s.y);
        let to = Point::new(t.x - half, t.y);
        let dx = (to.x - from.x) / 2.0;
        [
            from,
            Point::new(from.x + dx, from.y),
            Point::new(to.x - dx, to.y),
            to,
        ]
    }

    fn draw_background(&self, frame: &mut Frame, size: Size, vp: Viewport) {
        let step = 24.0 * vp.scale;
        if step < 8.0 {
            return;
        }
        let start_x = vp.offset.x.rem_euclid(step);
        let start_y = vp.offset.y.rem_euclid(step);
        let radius = (vp.scale).clamp(0.6, 1.2);
        let dots = Path::new(|b| {
            let mut x = start_x;
            while x < size.width {
                let mut y = start_y;
                while y < size.height {
                    b.circle(Point::new(x, y), radius);
                    y += step;
                }
                x += step;
            }
        });
        frame.fill(&dots, with_alpha(self.palette.text_muted, 0.18));
    }

    fn draw_edges(&self, frame: &mut Frame, vp: Viewport) {
        let layout = &self.graph.layout;
        let dash = [6.0 * vp.scale, 4.0 * vp.scale];
        for edge in &layout.edges {
            let (Some(source), Some(target)) =
                (layout.node(&edge.source), layout.node(&edge.target))
            else {
                continue;
            };
            let [a, b, c, d] = self.edge_points(vp, source, target);
            let path = Path::new(|p| {
                p.move_to(a);
                p.bezier_curve_to(b, c, d);
            });
            let alpha = self
                .graph
                .appear(&source.id, &self.clock)
                .min(self.graph.appear(&target.id, &self.clock));
            let color = self.graph.color(target, &self.palette, &self.clock);
            let mut stroke = Stroke::default()
                .with_color(with_alpha(color, 0.75 * alpha))
                .with_width((1.6 * vp.scale).max(1.0));
            if edge.severity == HopSeverity::Danger {
                stroke.line_dash = LineDash {
                    segments: &dash,
                    offset: 0,
                };
            }
            frame.stroke(&path, stroke);
        }
    }

    fn draw_nodes(&self, frame: &mut Frame, vp: Viewport) {
        let view = Rectangle::with_size(frame.size());
        for node in &self.graph.layout.nodes {
            let centre = vp.to_screen(self.graph.position(node, &self.clock));
            if node_intersects(centre, vp.scale, view) {
                self.draw_node(frame, vp, node);
            }
        }
    }

    fn draw_node(&self, frame: &mut Frame, vp: Viewport, node: &PathNode) {
        let p = &self.palette;
        let s = vp.scale;
        let centre = vp.to_screen(self.graph.position(node, &self.clock));
        let alpha = self.graph.appear(&node.id, &self.clock);
        let color = self.graph.color(node, p, &self.clock);
        let size = Size::new(NODE_W * s, NODE_H * s);
        let top_left = Point::new(centre.x - size.width / 2.0, centre.y - size.height / 2.0);
        let shape = rune_frame(top_left, size, CLIP * s);

        if self.selected == Some(node.ttl) && !node.is_origin() {
            let ring = rune_frame(
                Point::new(top_left.x - 6.0 * s, top_left.y - 6.0 * s),
                Size::new(size.width + 12.0 * s, size.height + 12.0 * s),
                (CLIP + 4.0) * s,
            );
            frame.stroke(
                &ring,
                Stroke::default()
                    .with_color(with_alpha(p.accent, alpha))
                    .with_width(2.0 * s.max(0.7)),
            );
        }
        if node.blamed {
            let halo = rune_frame(
                Point::new(top_left.x - 3.0 * s, top_left.y - 3.0 * s),
                Size::new(size.width + 6.0 * s, size.height + 6.0 * s),
                (CLIP + 2.0) * s,
            );
            frame.stroke(
                &halo,
                Stroke::default()
                    .with_color(with_alpha(p.danger, 0.35 * alpha))
                    .with_width(5.0 * s),
            );
        }
        frame.fill(&shape, with_alpha(p.raised, 0.94 * alpha));
        frame.fill(&shape, with_alpha(color, 0.07 * alpha));
        frame.stroke(
            &shape,
            Stroke::default()
                .with_color(with_alpha(color, alpha))
                .with_width(if node.blamed { 2.4 } else { 1.4 } * s.max(0.7)),
        );

        let sigil = Point::new(top_left.x + 15.0 * s, top_left.y + 16.0 * s);
        draw_sigil(
            frame,
            sigil,
            6.0 * s,
            with_alpha(color, alpha),
            node.severity,
        );

        if s < TEXT_MIN_SCALE {
            return;
        }
        let left = top_left.x + 27.0 * s;
        let title = if node.is_origin() {
            "This device".to_owned()
        } else {
            format!("Hop {}", node.ttl)
        };
        frame.fill_text(text_at(
            title,
            Point::new(left, top_left.y + 9.0 * s),
            12.5 * s,
            with_alpha(p.text, alpha),
        ));

        if let Some(hop) = &node.hop {
            let readout = format!(
                "{}  {}",
                format_loss(hop.loss_pct),
                format_ms(hop.rtt_avg_ms)
            );
            let mut t = text_at(
                readout,
                Point::new(top_left.x + size.width - 10.0 * s, top_left.y + 10.0 * s),
                10.5 * s,
                with_alpha(color, alpha),
            );
            t.align_x = TextAlign::Right;
            frame.fill_text(t);
        }

        let address = if node.is_origin() {
            "This device".to_owned()
        } else {
            node.address
                .map_or_else(|| "unknown".to_owned(), |a| a.to_string())
        };
        let mut line = text_at(
            address,
            Point::new(left, top_left.y + 29.0 * s),
            11.0 * s,
            with_alpha(p.text_secondary, alpha),
        );
        line.font = Font::MONOSPACE;
        frame.fill_text(line);

        if let Some(name) = node
            .hop
            .as_ref()
            .and_then(|h| h.enrichment.as_ref())
            .and_then(|e| e.as_name.clone())
        {
            frame.fill_text(text_at(
                truncate_chars(&name, 24).into_owned(),
                Point::new(left, top_left.y + 45.0 * s),
                10.5 * s,
                with_alpha(p.text_muted, alpha),
            ));
        }

        let mut badges: Vec<(&str, Color)> = Vec::new();
        if let Some(diff) = node.diff.filter(|d| d.label() != "unchanged") {
            badges.push((diff.label(), p.info));
        }
        if node.blamed {
            badges.push(("likely cause", p.danger));
        }
        let mut right = top_left.x + size.width - 10.0 * s;
        let y = top_left.y + size.height - 19.0 * s;
        for (label, tone) in badges {
            let width = (label.len() as f32 * 9.5 * 0.6 + 10.0) * s;
            let rect = Path::rounded_rectangle(
                Point::new(right - width, y),
                Size::new(width, 14.0 * s),
                (4.0 * s).into(),
            );
            frame.fill(&rect, with_alpha(tone, 0.2 * alpha));
            frame.stroke(
                &rect,
                Stroke::default()
                    .with_color(with_alpha(tone, 0.7 * alpha))
                    .with_width(1.0),
            );
            let mut t = text_at(
                label.to_owned(),
                Point::new(right - width / 2.0, y + 7.0 * s),
                9.5 * s,
                with_alpha(tone, alpha),
            );
            t.align_x = TextAlign::Center;
            t.align_y = Vertical::Center;
            frame.fill_text(t);
            right -= width + 4.0 * s;
        }
    }

    /// Draws the pulses at `clock`, the time of the redraw, which runs ahead of the app clock
    /// the nodes are placed with.
    fn draw_pulses(&self, frame: &mut Frame, vp: Viewport, clock: &MotionClock) {
        if clock.reduced() {
            return;
        }
        let t = loop_phase(clock, PULSE_PERIOD);
        let layout = &self.graph.layout;
        for edge in layout
            .edges
            .iter()
            .filter(|e| e.severity == HopSeverity::Danger)
        {
            let (Some(source), Some(target)) =
                (layout.node(&edge.source), layout.node(&edge.target))
            else {
                continue;
            };
            let point = bezier_at(self.edge_points(vp, source, target), t);
            let glow = Path::circle(point, 5.0 * vp.scale.max(0.6));
            frame.fill(
                &glow,
                with_alpha(self.palette.danger, 0.12 * glow_intensity()),
            );
            frame.fill(
                &Path::circle(point, 2.5 * vp.scale.max(0.6)),
                self.palette.danger,
            );
        }
    }
}

impl<M> canvas::Program<M> for GraphProgram<'_, M> {
    type State = ViewState;

    fn update(
        &self,
        view: &mut ViewState,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<Action<M>> {
        let Event::Mouse(event) = event else {
            return self.pace_pulses(view, event, ScrollGate::current());
        };
        let position = cursor.position_in(bounds);
        match event {
            mouse::Event::ButtonPressed(Button::Left) => {
                let p = position?;
                view.drag = Some((p, view.pan));
                self.graph.set_hover(None);
                Some(Action::request_redraw().and_capture())
            }
            mouse::Event::ButtonReleased(Button::Left) => {
                let (anchor, pan) = view.drag.take()?;
                let Some(p) = position.filter(|p| distance(*p, anchor) <= CLICK_SLOP) else {
                    return Some(Action::request_redraw());
                };
                view.pan = pan;
                let vp = self.viewport(bounds.size(), view);
                match self.hop_at(vp, p) {
                    Some((ttl, address)) => Some(Action::publish((self.open)(ttl, address))),
                    None => Some(Action::request_redraw()),
                }
            }
            mouse::Event::ButtonPressed(Button::Right) => {
                let p = position?;
                let vp = self.viewport(bounds.size(), view);
                if let Some((ttl, address)) = self.hop_at(vp, p) {
                    let window = Point::new(bounds.x + p.x, bounds.y + p.y);
                    self.graph.set_hover(None);
                    return Some(
                        Action::publish((self.context)(ttl, address, window)).and_capture(),
                    );
                }
                view.zoom = 1.0;
                view.pan = Vector::ZERO;
                self.graph.set_hover(None);
                Some(Action::request_redraw().and_capture())
            }
            mouse::Event::CursorMoved { .. } => {
                if let Some((anchor, pan)) = view.drag {
                    let p = cursor.position_in(bounds).or(cursor
                        .position()
                        .map(|g| Point::new(g.x - bounds.x, g.y - bounds.y)))?;
                    view.pan = pan + (p - anchor);
                    return Some(Action::request_redraw());
                }
                let vp = self.viewport(bounds.size(), view);
                let hover = position.and_then(|p| {
                    self.node_at(vp, p).map(|node| NodeHover {
                        node: node.id.clone(),
                        cursor: p,
                    })
                });
                self.graph.set_hover(hover).then(Action::request_redraw)
            }
            mouse::Event::CursorLeft => {
                view.drag = None;
                self.graph.set_hover(None).then(Action::request_redraw)
            }
            mouse::Event::WheelScrolled { delta } => {
                let p = position?;
                let lines = match *delta {
                    ScrollDelta::Lines { y, .. } => y,
                    ScrollDelta::Pixels { y, .. } => y / 40.0,
                };
                if lines == 0.0 {
                    return None;
                }
                let size = bounds.size();
                let base = self.base(size);
                let before = self.viewport(size, view);
                let scale = (before.scale * 1.12_f32.powf(lines)).clamp(MIN_SCALE, MAX_SCALE);
                let zoom = scale / base.scale;
                // Keep the world point under the cursor fixed.
                let world = before.to_world(p);
                let offset = Vector::new(p.x - world.x * scale, p.y - world.y * scale);
                self.graph.set_hover(None);
                view.zoom = zoom;
                view.pan = Vector::new(
                    offset.x - base.offset.x * zoom,
                    offset.y - base.offset.y * zoom,
                );
                Some(Action::request_redraw().and_capture())
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        view: &ViewState,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<Geometry> {
        let size = bounds.size();
        let vp = self.viewport(size, view);
        let moving = self
            .graph
            .is_animating(&self.clock)
            .then(|| self.clock.now());
        let key = GraphKey {
            revision: self.graph.revision,
            moving,
            size,
            scale: vp.scale,
            offset: vp.offset,
            palette: self.palette,
            selected: self.selected,
        };
        let mut layers = vec![self.graph.cache.draw(renderer, size, key, |frame| {
            frame.with_clip(Rectangle::with_size(size), |frame| {
                self.draw_background(frame, size, vp);
                self.draw_edges(frame, vp);
                self.draw_nodes(frame, vp);
            });
        })];

        if !self.clock.reduced() && self.graph.has_danger_edges() {
            let mut frame = Frame::new(renderer, size);
            self.draw_pulses(&mut frame, vp, &view.paced.clock(&self.clock));
            layers.push(frame.into_geometry());
        }
        layers
    }

    fn mouse_interaction(
        &self,
        view: &ViewState,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> mouse::Interaction {
        if view.drag.is_some() {
            mouse::Interaction::Grabbing
        } else if cursor.is_over(bounds) {
            let over_hop = cursor
                .position_in(bounds)
                .is_some_and(|p| self.hop_at(self.viewport(bounds.size(), view), p).is_some());
            if over_hop {
                mouse::Interaction::Pointer
            } else {
                mouse::Interaction::Grab
            }
        } else {
            mouse::Interaction::default()
        }
    }
}

fn distance(a: Point, b: Point) -> f32 {
    (a.x - b.x).hypot(a.y - b.y)
}

/// Which colour a tooltip row takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TipTone {
    Primary,
    Secondary,
    /// The hovered node's own severity colour.
    Node,
    Info,
    Danger,
}

/// The rows of the details tooltip for `node`.
fn tooltip_lines(node: &PathNode) -> Vec<(String, TipTone)> {
    let mut lines: Vec<(String, TipTone)> = Vec::new();
    if node.is_origin() {
        lines.push(("This device".into(), TipTone::Primary));
        lines.push(("Where every trace starts".into(), TipTone::Secondary));
    } else {
        lines.push((format!("Hop {}", node.ttl), TipTone::Node));
    }
    if let Some(hop) = &node.hop {
        let enrichment = hop.enrichment.as_ref();
        lines.push((format!("Host     {}", host_label(hop)), TipTone::Primary));
        if let Some(address) = hop.address {
            lines.push((format!("Address  {address}"), TipTone::Secondary));
        }
        lines.push((
            format!("ASN      {}", asn_label(enrichment)),
            TipTone::Secondary,
        ));
        if let Some(location) = location_label(enrichment) {
            lines.push((format!("Location {location}"), TipTone::Secondary));
        }
        lines.push((
            format!(
                "Loss     {} ({} of {} replied)",
                format_loss(hop.loss_pct),
                hop.received,
                hop.sent
            ),
            TipTone::Node,
        ));
        for (label, value) in [
            ("Last    ", hop.last_rtt_ms),
            ("Avg     ", hop.rtt_avg_ms),
            ("Best    ", hop.rtt_min_ms),
            ("Worst   ", hop.rtt_max_ms),
            ("Jitter  ", hop.jitter_ms),
        ] {
            lines.push((format!("{label} {}", format_ms(value)), TipTone::Secondary));
        }
    }
    if let Some(diff) = node.diff {
        lines.push((
            format!("Route    {} since the last check", diff.label()),
            TipTone::Info,
        ));
    }
    if node.blamed {
        lines.push(("Likely cause of the latest problem".into(), TipTone::Danger));
    }
    lines
}

const TIP_LINE_H: f32 = TIP_SIZE + 5.0;

/// Estimated card size for `lines` in the monospace tooltip font.
fn tooltip_size(lines: &[(String, TipTone)]) -> Size {
    let widest = lines
        .iter()
        .map(|(l, _)| l.chars().count())
        .max()
        .unwrap_or(0);
    Size::new(
        widest as f32 * TIP_CHAR_W + 18.0,
        lines.len() as f32 * TIP_LINE_H + 12.0,
    )
}

/// The path canvas plus an overlay for the hovered node's details. Layout, drawing and events
/// all belong to the canvas.
struct HoverHost<'a, M> {
    content: Element<'a, M>,
    graph: &'a PathGraph,
    palette: Palette,
    clock: MotionClock,
}

impl<'a, M: 'a> Widget<M, Theme, Renderer> for HoverHost<'a, M> {
    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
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

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: Cursor,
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

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn widget::Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &iced::Event,
        layout: Layout<'_>,
        cursor: Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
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
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: Cursor,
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

    fn overlay<'b>(
        &'b mut self,
        _tree: &'b mut Tree,
        layout: Layout<'b>,
        _renderer: &Renderer,
        _viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, M, Theme, Renderer>> {
        let bounds = layout.bounds();
        Some(overlay::Element::new(Box::new(HoverOverlay {
            graph: self.graph,
            palette: self.palette,
            clock: self.clock,
            canvas: Rectangle::new(
                Point::new(bounds.x + translation.x, bounds.y + translation.y),
                bounds.size(),
            ),
        })))
    }
}

impl<'a, M: 'a> From<HoverHost<'a, M>> for Element<'a, M> {
    fn from(host: HoverHost<'a, M>) -> Self {
        Element::new(host)
    }
}

/// Draws the hovered node's details card. Its layout is always the whole window, so hover
/// changes never need a relayout; the card is placed from the hover at draw time.
struct HoverOverlay<'b> {
    graph: &'b PathGraph,
    palette: Palette,
    clock: MotionClock,
    canvas: Rectangle,
}

impl<M> overlay::Overlay<M, Theme, Renderer> for HoverOverlay<'_> {
    fn layout(&mut self, _renderer: &Renderer, bounds: Size) -> layout::Node {
        layout::Node::new(bounds)
    }

    fn draw(
        &self,
        renderer: &mut Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        _layout: Layout<'_>,
        cursor: Cursor,
    ) {
        // Hover is kept while the tab is away; only show it with the cursor on the canvas.
        if !cursor.is_over(self.canvas) {
            return;
        }
        let Some(hover) = self.graph.hover() else {
            return;
        };
        let Some(node) = self.graph.layout.node(&hover.node) else {
            return;
        };

        let p = &self.palette;
        let node_color = self.graph.color(node, p, &self.clock);
        let lines = tooltip_lines(node);
        let size = tooltip_size(&lines);
        let anchor = Point::new(
            self.canvas.x + hover.cursor.x,
            self.canvas.y + hover.cursor.y,
        );
        let origin = tooltip_origin(anchor, size, self.canvas);
        let card = Rectangle::new(origin, size);

        renderer.fill_quad(
            Quad {
                bounds: card,
                border: Border {
                    color: p.border_strong,
                    width: 1.0,
                    radius: 6.0.into(),
                },
                shadow: Shadow::default(),
                snap: false,
            },
            p.panel,
        );
        for (row, (content, tone)) in lines.into_iter().enumerate() {
            let color = match tone {
                TipTone::Primary => p.text,
                TipTone::Secondary => p.text_secondary,
                TipTone::Node => node_color,
                TipTone::Info => p.info,
                TipTone::Danger => p.danger,
            };
            renderer.fill_text(
                core_text::Text {
                    content,
                    bounds: Size::new(size.width - 18.0, TIP_LINE_H),
                    size: Pixels(TIP_SIZE),
                    line_height: LineHeight::Absolute(Pixels(TIP_LINE_H)),
                    font: Font::MONOSPACE,
                    align_x: core_text::Alignment::Default,
                    align_y: Vertical::Top,
                    shaping: Shaping::Advanced,
                    wrapping: Wrapping::None,
                },
                Point::new(origin.x + 9.0, origin.y + 6.0 + row as f32 * TIP_LINE_H),
                color,
                card,
            );
        }
    }
}

/// Whether a node centred at `centre` (including its halo) overlaps `view`.
fn node_intersects(centre: Point, scale: f32, view: Rectangle) -> bool {
    let halo = 6.0 * scale;
    let node = Rectangle::new(
        Point::new(
            centre.x - NODE_W * scale / 2.0 - halo,
            centre.y - NODE_H * scale / 2.0 - halo,
        ),
        Size::new(NODE_W * scale + 2.0 * halo, NODE_H * scale + 2.0 * halo),
    );
    node.intersects(&view)
}

/// Rectangle with clipped corners, the rune-frame silhouette.
fn rune_frame(top_left: Point, size: Size, clip: f32) -> Path {
    let (x0, y0) = (top_left.x, top_left.y);
    let (x1, y1) = (x0 + size.width, y0 + size.height);
    let c = clip.min(size.width / 3.0).min(size.height / 3.0);
    Path::new(|b| {
        b.move_to(Point::new(x0 + c, y0));
        b.line_to(Point::new(x1 - c, y0));
        b.line_to(Point::new(x1, y0 + c));
        b.line_to(Point::new(x1, y1 - c));
        b.line_to(Point::new(x1 - c, y1));
        b.line_to(Point::new(x0 + c, y1));
        b.line_to(Point::new(x0, y1 - c));
        b.line_to(Point::new(x0, y0 + c));
        b.close();
    })
}

/// A small diamond rune whose inner mark reads the severity without relying on colour alone:
/// a dot for ok, a bar for warning, a cross for danger, hollow for unknown.
fn draw_sigil(frame: &mut Frame, centre: Point, r: f32, color: Color, severity: HopSeverity) {
    let diamond = Path::new(|b| {
        b.move_to(Point::new(centre.x, centre.y - r));
        b.line_to(Point::new(centre.x + r, centre.y));
        b.line_to(Point::new(centre.x, centre.y + r));
        b.line_to(Point::new(centre.x - r, centre.y));
        b.close();
    });
    let stroke = Stroke::default()
        .with_color(color)
        .with_width((r / 4.0).max(1.0));
    frame.stroke(&diamond, stroke);
    let k = r * 0.45;
    match severity {
        HopSeverity::Ok => frame.fill(&Path::circle(centre, r * 0.3), color),
        HopSeverity::Warning => frame.stroke(
            &Path::line(
                Point::new(centre.x - k, centre.y),
                Point::new(centre.x + k, centre.y),
            ),
            stroke,
        ),
        HopSeverity::Danger => {
            frame.stroke(
                &Path::line(
                    Point::new(centre.x - k, centre.y - k),
                    Point::new(centre.x + k, centre.y + k),
                ),
                stroke,
            );
            frame.stroke(
                &Path::line(
                    Point::new(centre.x - k, centre.y + k),
                    Point::new(centre.x + k, centre.y - k),
                ),
                stroke,
            );
        }
        HopSeverity::Unknown => {}
    }
}

fn text_at(content: String, position: Point, size: f32, color: Color) -> Text {
    Text {
        content,
        position,
        color,
        size: size.into(),
        ..Text::default()
    }
}

fn bezier_at([a, b, c, d]: [Point; 4], t: f32) -> Point {
    let u = 1.0 - t;
    let (w0, w1, w2, w3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    Point::new(
        a.x * w0 + b.x * w1 + c.x * w2 + d.x * w3,
        a.y * w0 + b.y * w1 + c.y * w2 + d.y * w3,
    )
}

#[cfg(test)]
mod tests;
