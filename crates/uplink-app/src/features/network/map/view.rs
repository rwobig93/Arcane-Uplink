//! Map canvas: cached basemap, endpoint and arc layer, hover tooltip, drag pan and wheel zoom.
//! The embedded form draws the same layers at the home view and leaves every mouse event to
//! whatever contains it.
//!
//! The basemap and the data layer each sit in a [`KeyedCache`], so an idle map reuses its
//! tessellated geometry and redraws nothing. Markers grow in when an endpoint first appears,
//! fade out when it leaves and ease their dot radius and arc width to new values; that animation
//! is driven from the canvas's own redraw events and stops requesting frames as soon as the last
//! mark settles.

use std::borrow::Cow;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use iced::mouse::{self, Button, Cursor, ScrollDelta};
use iced::widget::canvas::{
    self, gradient::Linear, Action, Event, Frame, Geometry, Gradient, Path, Stroke, Style, Text,
};
use iced::widget::{container, row, space, text, Canvas};
use iced::{
    window, Alignment, Color, Element, Length, Point, Rectangle, Renderer, Size, Theme, Vector,
};
use uplink_proto::network::FlowStat;

use super::edge_fade::{scaled, EdgeFade, FadeColors};
use super::model::{MapModel, Marker};
use super::projection::{GeoPoint, ScreenPoint, Viewport};
use super::{arcs, Message, State};
use crate::kit::badge::{Badge, Tone};
use crate::kit::chart::{tooltip_origin, KeyedCache};
use crate::kit::focus_button::focus_button;
use crate::kit::tooltip::Tooltip;
use crate::motion::{frame_interval, Easing, FramePace, MotionDuration};
use crate::platform::renderer::RendererInfo;
use crate::theme::color::{lerp_color, with_alpha};
use crate::theme::style::alpha;
use crate::theme::{ButtonKind, Palette};

pub const MAP_HEIGHT: f32 = 460.0;
const APPEAR: Duration = Duration::from_millis(700);
/// A tween closer than this to its goal counts as settled.
const SETTLED_EPSILON: f32 = 1e-3;
/// Vertices closer than this on screen are merged while drawing outlines.
const OUTLINE_MIN_STEP_PX: f64 = 0.6;
/// Extra pointer slack around a marker dot.
const HIT_SLOP_PX: f64 = 4.0;
/// Pointer travel between press and release still counted as a click.
const CLICK_SLOP_PX: f32 = 4.0;
const LABEL_SIZE: f32 = 12.0;
/// Rough advance of a 12 px glyph; canvas text cannot be measured before drawing.
const CHAR_WIDTH: f32 = LABEL_SIZE * 0.6;
/// The canvas size marks and strokes are drawn at full size for: the page map at its usual width.
const FULL_SCALE_SIZE: Size = Size::new(900.0, MAP_HEIGHT);
const MIN_MARK_SCALE: f32 = 0.4;
/// Smallest dot radius after scaling, so a tiny map still shows every endpoint.
const MIN_SCALED_RADIUS: f32 = 1.5;
/// Below this canvas height arcs appear at once rather than growing in.
const MIN_ANIMATED_HEIGHT: f32 = 90.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MapColors {
    ocean: Color,
    land: Color,
    outline: Color,
    arc_from: Color,
    arc_to: Color,
    marker: Color,
    cluster: Color,
    marker_edge: Color,
    home: Color,
    hover: Color,
    selection: Color,
    tooltip_background: Color,
    tooltip_border: Color,
    tooltip_title: Color,
    tooltip_text: Color,
}

impl MapColors {
    pub fn from_palette(p: &Palette) -> Self {
        Self {
            ocean: with_alpha(p.accent, alpha::MAP_OCEAN),
            land: lerp_color(p.raised, p.text_muted, 0.18),
            outline: with_alpha(p.border_strong, alpha::MAP_OUTLINE),
            arc_from: with_alpha(p.accent2, alpha::MAP_ARC),
            arc_to: with_alpha(p.accent, alpha::MAP_ARC),
            marker: p.accent,
            cluster: p.accent2,
            marker_edge: p.base,
            home: p.success,
            hover: p.text,
            selection: p.accent2,
            tooltip_background: with_alpha(p.panel, alpha::MAP_TOOLTIP),
            tooltip_border: p.border_strong,
            tooltip_title: p.text,
            tooltip_text: p.text_secondary,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BasemapKey {
    viewport: Viewport,
    size: Size,
    colors: MapColors,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayerKey {
    revision: u64,
    viewport: Viewport,
    size: Size,
    colors: MapColors,
    /// Frame time while any marker is still appearing, leaving or resizing; `None` once
    /// everything settled.
    moving: Option<Instant>,
    /// Whether a frame has run; before that the layer shows the model as it stands.
    synced: bool,
}

/// Geometry caches kept across views so a settled map reuses its tessellation.
#[derive(Debug, Default)]
pub struct MapCaches {
    basemap: KeyedCache<BasemapKey>,
    layer: KeyedCache<LayerKey>,
}

/// Canvas-local pointer and animation state.
#[derive(Debug, Default)]
pub struct Pointer {
    hover: Option<String>,
    drag_from: Option<Point>,
    /// Where the left button went down, to tell a click from a drag.
    pressed_at: Option<Point>,
    /// Time of the latest redraw, the clock for marker animation.
    now: Option<Instant>,
    revision: Option<u64>,
    /// Every marker on screen, including those fading out after leaving the model.
    tracks: Vec<Track>,
}

/// A value easing from where it was to a new goal.
#[derive(Debug, Clone, Copy)]
struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    duration: Duration,
    easing: Easing,
}

impl Tween {
    fn settled(value: f32, now: Instant, duration: Duration, easing: Easing) -> Self {
        Self {
            from: value,
            to: value,
            start: now,
            duration,
            easing,
        }
    }

    fn between(from: f32, to: f32, now: Instant, duration: Duration, easing: Easing) -> Self {
        Self {
            from,
            ..Self::settled(to, now, duration, easing)
        }
    }

    fn at(&self, now: Instant) -> f32 {
        let t = now.saturating_duration_since(self.start).as_secs_f32()
            / self.duration.as_secs_f32().max(f32::EPSILON);
        self.from + (self.to - self.from) * self.easing.apply(t)
    }

    fn moving(&self, now: Instant) -> bool {
        (self.to - self.from).abs() > SETTLED_EPSILON
            && now.saturating_duration_since(self.start) < self.duration
    }

    /// Eases from the current value to `to`; a goal already being approached is left alone.
    fn retarget(&mut self, to: f32, now: Instant) {
        if (to - self.to).abs() > SETTLED_EPSILON {
            self.from = self.at(now);
            self.to = to;
            self.start = now;
        }
    }
}

/// How dot radius and arc width ease to a new value.
#[derive(Debug, Clone, Copy)]
struct Resize {
    duration: Duration,
    easing: Easing,
}

/// The animated state of one marker and the arc ending at it.
#[derive(Debug, Clone)]
struct Track {
    /// Latest model data; kept after the marker leaves so it can fade out.
    marker: Marker,
    arc: Option<arcs::ArcDatum>,
    /// 0 (absent) to 1 (fully shown); heads for 0 once the marker leaves the model.
    presence: Tween,
    /// Dot radius before canvas scaling.
    radius: Tween,
    /// Arc stroke width before canvas scaling.
    width: Tween,
}

impl Track {
    /// A track for `marker`; `grow` starts it absent so it fades in.
    fn new(
        marker: &Marker,
        arc: Option<&arcs::ArcDatum>,
        now: Instant,
        grow: bool,
        resize: Resize,
    ) -> Self {
        let presence = if grow {
            Tween::between(0.0, 1.0, now, APPEAR, Easing::EaseOutCubic)
        } else {
            Tween::settled(1.0, now, APPEAR, Easing::EaseOutCubic)
        };
        Self {
            marker: marker.clone(),
            arc: arc.cloned(),
            presence,
            radius: Tween::settled(marker.radius(), now, resize.duration, resize.easing),
            width: Tween::settled(
                arc.map_or(0.0, |arc| arc_width(arc.count)),
                now,
                resize.duration,
                resize.easing,
            ),
        }
    }

    fn update(&mut self, marker: &Marker, arc: Option<&arcs::ArcDatum>, now: Instant) {
        self.presence.retarget(1.0, now);
        self.radius.retarget(marker.radius(), now);
        if let Some(arc) = arc {
            let goal = arc_width(arc.count);
            if self.arc.is_some() {
                self.width.retarget(goal, now);
            } else {
                self.width = Tween::settled(goal, now, self.width.duration, self.width.easing);
            }
        }
        self.marker = marker.clone();
        self.arc = arc.cloned();
    }

    fn leave(&mut self, now: Instant) {
        self.presence.retarget(0.0, now);
    }

    fn moving(&self, now: Instant) -> bool {
        self.presence.moving(now) || self.radius.moving(now) || self.width.moving(now)
    }

    fn gone(&self, now: Instant) -> bool {
        self.presence.to <= 0.0 && !self.presence.moving(now)
    }
}

/// One marker as drawn this frame, before canvas scaling.
struct Visual<'a> {
    marker: &'a Marker,
    arc: Option<&'a arcs::ArcDatum>,
    presence: f32,
    radius: f32,
    width: f32,
}

/// Arc stroke width for `count` connections, before canvas scaling.
fn arc_width(count: usize) -> f32 {
    (1.2 + 0.6 * (count.max(1) as f32).log2()).min(4.0)
}

pub struct MapCanvas<'a> {
    viewport: Viewport,
    caches: &'a MapCaches,
    model: Cow<'a, MapModel>,
    flows: &'a [FlowStat],
    colors: MapColors,
    reduced_motion: bool,
    /// Redraw interval while markers animate; `None` follows the renderer's own frame rate.
    pace: Option<FramePace>,
    resize: Resize,
    /// Marker ringed because its row is selected in the table.
    selected: Option<&'a str>,
}

impl<'a> MapCanvas<'a> {
    pub fn new(
        state: &'a State,
        model: MapModel,
        flows: &'a [FlowStat],
        colors: MapColors,
        reduced_motion: bool,
    ) -> Self {
        Self {
            viewport: state.viewport,
            caches: &state.caches,
            model: Cow::Owned(model),
            flows,
            colors,
            reduced_motion,
            pace: Some(FramePace::for_chart()),
            resize: Resize {
                duration: APPEAR,
                easing: Easing::EaseOutCubic,
            },
            selected: state.selected_marker.as_deref(),
        }
    }

    /// A map that always shows the whole world and takes no pointer input: no pan, zoom,
    /// hover or tooltip.
    pub fn embedded(
        caches: &'a MapCaches,
        model: &'a MapModel,
        colors: MapColors,
        reduced_motion: bool,
        pace: Option<FramePace>,
    ) -> EmbeddedCanvas<'a> {
        EmbeddedCanvas(Self {
            viewport: Viewport::home(),
            caches,
            model: Cow::Borrowed(model),
            flows: &[],
            colors,
            reduced_motion,
            pace,
            resize: Resize {
                duration: MotionDuration::WidgetGlide.as_duration(),
                easing: Easing::Linear,
            },
            selected: None,
        })
    }

    pub fn view(self) -> Element<'a, Message> {
        Canvas::new(self)
            .width(Length::Fill)
            .height(Length::Fixed(MAP_HEIGHT))
            .into()
    }

    /// Whether marks animate on a canvas of `size`; a tiny map shows them settled.
    fn animates(&self, size: Size) -> bool {
        !self.reduced_motion && size.height >= MIN_ANIMATED_HEIGHT
    }

    fn animating(&self, pointer: &Pointer, size: Size) -> bool {
        let Some(now) = pointer.now else {
            return false;
        };
        self.animates(size) && pointer.tracks.iter().any(|track| track.moving(now))
    }

    /// Dot radius of `marker` on a canvas of `size`.
    fn radius(marker: &Marker, size: Size) -> f32 {
        Self::scaled_radius(marker.radius(), size)
    }

    fn scaled_radius(radius: f32, size: Size) -> f32 {
        (radius * mark_scale(size)).max(MIN_SCALED_RADIUS)
    }

    fn on_frame<M>(&self, pointer: &mut Pointer, now: Instant, size: Size) -> Option<Action<M>> {
        pointer.now = Some(now);
        let animates = self.animates(size);
        let stale = pointer.revision != Some(self.model.revision)
            || (!animates && pointer.tracks.iter().any(|track| track.moving(now)));
        if stale {
            pointer.revision = Some(self.model.revision);
            self.sync(pointer, now, animates);
        }
        pointer.tracks.retain(|track| !track.gone(now));
        self.animating(pointer, size)
            .then(|| next_frame(now, self.pace))
    }

    fn arcs_by_marker(&self) -> HashMap<&str, &arcs::ArcDatum> {
        self.model
            .arcs
            .iter()
            .map(|arc| (arc.id.as_str(), arc))
            .collect()
    }

    /// Brings the tracks in line with the model: new markers grow in, departed ones fade out
    /// and the rest ease to their new size. Without animation they simply mirror the model.
    fn sync(&self, pointer: &mut Pointer, now: Instant, animates: bool) {
        let arc_of = self.arcs_by_marker();
        if !animates {
            pointer.tracks = self
                .model
                .markers
                .iter()
                .map(|marker| {
                    let arc = arc_of.get(marker.id.as_str()).copied();
                    Track::new(marker, arc, now, false, self.resize)
                })
                .collect();
            return;
        }
        let index: HashMap<String, usize> = pointer
            .tracks
            .iter()
            .enumerate()
            .map(|(i, track)| (track.marker.id.clone(), i))
            .collect();
        let mut kept = vec![false; pointer.tracks.len()];
        for marker in &self.model.markers {
            let arc = arc_of.get(marker.id.as_str()).copied();
            match index.get(&marker.id) {
                Some(&i) => {
                    kept[i] = true;
                    pointer.tracks[i].update(marker, arc, now);
                }
                None => pointer
                    .tracks
                    .push(Track::new(marker, arc, now, true, self.resize)),
            }
        }
        for (track, kept) in pointer.tracks.iter_mut().zip(kept) {
            if !kept {
                track.leave(now);
            }
        }
    }

    /// What to draw: the animated tracks, or the model as it stands before the first frame and
    /// whenever the canvas does not animate.
    fn visuals<'p>(&'p self, pointer: &'p Pointer, size: Size) -> Vec<Visual<'p>> {
        if let Some(now) = pointer.now.filter(|_| self.animates(size)) {
            return pointer
                .tracks
                .iter()
                .map(|track| Visual {
                    marker: &track.marker,
                    arc: track.arc.as_ref(),
                    presence: track.presence.at(now),
                    radius: track.radius.at(now),
                    width: track.width.at(now),
                })
                .collect();
        }
        let arc_of = self.arcs_by_marker();
        self.model
            .markers
            .iter()
            .map(|marker| {
                let arc = arc_of.get(marker.id.as_str()).copied();
                Visual {
                    marker,
                    arc,
                    presence: 1.0,
                    radius: marker.radius(),
                    width: arc.map_or(0.0, |arc| arc_width(arc.count)),
                }
            })
            .collect()
    }

    fn hit(&self, at: Point, size: Size) -> Option<String> {
        let at = ScreenPoint::from(at);
        self.model
            .markers
            .iter()
            .filter_map(|marker| {
                let distance = self.viewport.project(marker.position, size).distance(at);
                (distance <= f64::from(Self::radius(marker, size)) + HIT_SLOP_PX)
                    .then_some((distance, marker))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, marker)| marker.id.clone())
    }

    /// `None` when the button came up away from where it went down (a pan); otherwise the
    /// marker under the click, itself `None` on empty map.
    fn clicked(&self, pressed: Point, released: Point, size: Size) -> Option<Option<String>> {
        if pressed.distance(released) > CLICK_SLOP_PX {
            return None;
        }
        Some(self.hit(released, size))
    }

    fn draw_selection(&self, frame: &mut Frame, size: Size, marker: &Marker) {
        let center = self.viewport.project(marker.position, size).to_point();
        frame.stroke(
            &Path::circle(center, Self::radius(marker, size) + 4.0),
            Stroke::default()
                .with_color(self.colors.selection)
                .with_width(2.0),
        );
    }

    fn draw_basemap(&self, frame: &mut Frame, size: Size) {
        let scale = mark_scale(size);
        EdgeFade::for_canvas(size, scale).draw(
            frame,
            &self.viewport,
            size,
            &FadeColors {
                ocean: self.colors.ocean,
                land: self.colors.land,
                outline: self.colors.outline,
            },
            0.6 * scale,
            OUTLINE_MIN_STEP_PX,
        );
    }

    fn draw_layer(&self, frame: &mut Frame, size: Size, pointer: &Pointer) {
        let viewport = self.viewport;
        let project = |geo: GeoPoint| viewport.project(geo, size).to_point();
        let scale = mark_scale(size);
        let edge = EdgeFade::for_canvas(size, scale).canvas(size);

        let visuals = self.visuals(pointer, size);
        for visual in &visuals {
            let Some(arc) = visual.arc else {
                continue;
            };
            let progress = visual.presence;
            if progress <= 0.0 {
                continue;
            }
            let start = project(arc.source());
            let end = project(arc.target());
            let width = visual.width * scale;
            let style = |fade: f32| {
                if start.distance(end) >= 1.0 {
                    Style::Gradient(Gradient::Linear(
                        Linear::new(start, end)
                            .add_stop(0.0, scaled(self.colors.arc_from, fade))
                            .add_stop(1.0, scaled(self.colors.arc_to, fade)),
                    ))
                } else {
                    Style::Solid(scaled(self.colors.arc_to, fade))
                }
            };
            let path = arcs::great_circle(arc.source(), arc.target(), f64::from(progress));
            for run in arcs::split_at_antimeridian(&path) {
                if run.len() < 2 {
                    continue;
                }
                let points: Vec<Point> = run.iter().map(|&geo| project(geo)).collect();
                edge.stroke_polyline(frame, &points, width, style);
            }
        }

        for visual in &visuals {
            let progress = visual.presence;
            if progress <= 0.0 {
                continue;
            }
            let marker = visual.marker;
            let center = project(marker.position);
            let fade = edge.factor(center);
            let radius = Self::scaled_radius(visual.radius, size) * (0.35 + 0.65 * progress);
            let color = if marker.clustered {
                self.colors.cluster
            } else {
                self.colors.marker
            };
            let dot = Path::circle(center, radius);
            frame.fill(&dot, with_alpha(color, alpha::MAP_MARKER * progress * fade));
            frame.stroke(
                &dot,
                Stroke::default()
                    .with_color(with_alpha(
                        self.colors.marker_edge,
                        alpha::MAP_MARKER_EDGE * progress * fade,
                    ))
                    .with_width(scale),
            );
        }

        if let Some(home) = self.model.home {
            let center = project(home);
            let fade = edge.factor(center);
            frame.fill(
                &Path::circle(center, 4.5 * scale),
                scaled(self.colors.home, fade),
            );
            frame.stroke(
                &Path::circle(center, 8.0 * scale),
                Stroke::default()
                    .with_color(with_alpha(self.colors.home, alpha::MAP_HOME_RING * fade))
                    .with_width(1.5 * scale),
            );
        }
    }

    fn draw_tooltip(&self, frame: &mut Frame, size: Size, marker: &Marker) {
        let center = self.viewport.project(marker.position, size).to_point();
        frame.stroke(
            &Path::circle(center, Self::radius(marker, size) + 3.0),
            Stroke::default()
                .with_color(self.colors.hover)
                .with_width(1.5),
        );

        let lines = marker.tooltip(self.flows);
        let line_height = LABEL_SIZE + 5.0;
        let widest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
        let box_size = Size::new(
            widest as f32 * CHAR_WIDTH + 18.0,
            lines.len() as f32 * line_height + 10.0,
        );
        let area = Rectangle::new(Point::ORIGIN, size);
        let origin = tooltip_origin(center, box_size, area);
        let panel = Path::rounded_rectangle(origin, box_size, 6.0.into());
        frame.fill(&panel, self.colors.tooltip_background);
        frame.stroke(
            &panel,
            Stroke::default()
                .with_color(self.colors.tooltip_border)
                .with_width(1.0),
        );
        for (row, content) in lines.into_iter().enumerate() {
            frame.fill_text(Text {
                content,
                position: Point::new(origin.x + 9.0, origin.y + 5.0 + row as f32 * line_height),
                color: if row == 0 {
                    self.colors.tooltip_title
                } else {
                    self.colors.tooltip_text
                },
                size: LABEL_SIZE.into(),
                ..Text::default()
            });
        }
    }

    /// The cached basemap and data layer for a canvas of `bounds`.
    fn layers(&self, pointer: &Pointer, renderer: &Renderer, bounds: Rectangle) -> Vec<Geometry> {
        let size = bounds.size();
        let basemap_key = BasemapKey {
            viewport: self.viewport,
            size,
            colors: self.colors,
        };
        let layer_key = LayerKey {
            revision: self.model.revision,
            viewport: self.viewport,
            size,
            colors: self.colors,
            moving: pointer.now.filter(|_| self.animating(pointer, size)),
            synced: pointer.now.is_some(),
        };
        vec![
            self.caches
                .basemap
                .draw(renderer, size, basemap_key, |f| self.draw_basemap(f, size)),
            self.caches.layer.draw(renderer, size, layer_key, |f| {
                self.draw_layer(f, size, pointer)
            }),
        ]
    }
}

/// Size factor for dots, arcs and outlines: 1 from the page map's usual size up, smaller on a
/// smaller canvas so the marks keep their proportion to the land.
pub fn mark_scale(size: Size) -> f32 {
    (size.width / FULL_SCALE_SIZE.width)
        .min(size.height / FULL_SCALE_SIZE.height)
        .clamp(MIN_MARK_SCALE, 1.0)
}

fn next_frame<M>(now: Instant, pace: Option<FramePace>) -> Action<M> {
    let interval = pace
        .map(FramePace::interval)
        .or_else(|| frame_interval(RendererInfo::current().backend));
    match interval {
        Some(interval) => Action::request_redraw_at(now + interval),
        None => Action::request_redraw(),
    }
}

/// [`MapCanvas::embedded`]: the same drawing with no pointer handling, so a press, drag,
/// double-click or right-click reaches the window around it.
pub struct EmbeddedCanvas<'a>(MapCanvas<'a>);

impl<'a> EmbeddedCanvas<'a> {
    pub fn view<M: 'a>(self) -> Element<'a, M> {
        Canvas::new(self)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}

impl<M> canvas::Program<M> for EmbeddedCanvas<'_> {
    type State = Pointer;

    fn update(
        &self,
        pointer: &mut Pointer,
        event: &Event,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Option<Action<M>> {
        match event {
            Event::Window(window::Event::RedrawRequested(now)) => {
                self.0.on_frame(pointer, *now, bounds.size())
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
        self.0.layers(pointer, renderer, bounds)
    }
}

impl canvas::Program<Message> for MapCanvas<'_> {
    type State = Pointer;

    fn update(
        &self,
        pointer: &mut Pointer,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<Action<Message>> {
        let size = bounds.size();
        let event = match event {
            Event::Window(window::Event::RedrawRequested(now)) => {
                return self.on_frame(pointer, *now, size);
            }
            Event::Mouse(event) => event,
            _ => return None,
        };
        match event {
            mouse::Event::CursorMoved { .. } => {
                if let Some(last) = pointer.drag_from {
                    let position = cursor.position()?;
                    pointer.drag_from = Some(position);
                    let delta = position - last;
                    if delta == Vector::ZERO {
                        return None;
                    }
                    return Some(Action::publish(Message::Pan { delta, size }).and_capture());
                }
                let hover = cursor.position_in(bounds).and_then(|p| self.hit(p, size));
                if hover == pointer.hover {
                    return None;
                }
                pointer.hover = hover;
                Some(Action::request_redraw())
            }
            mouse::Event::CursorLeft => pointer.hover.take().map(|_| Action::request_redraw()),
            mouse::Event::ButtonPressed(Button::Left) => {
                let position = cursor.position_over(bounds)?;
                pointer.drag_from = Some(position);
                pointer.pressed_at = Some(position);
                pointer.hover = None;
                Some(Action::request_redraw().and_capture())
            }
            mouse::Event::ButtonPressed(Button::Right) => {
                let position = cursor.position_over(bounds)?;
                let local = Point::new(position.x - bounds.x, position.y - bounds.y);
                let id = self.hit(local, size);
                let geo = id
                    .as_deref()
                    .and_then(|id| self.model.marker(id))
                    .map(|marker| marker.position);
                Some(Action::publish(Message::MarkerMenu { id, position, geo }).and_capture())
            }
            mouse::Event::ButtonReleased(Button::Left) => {
                pointer.drag_from.take()?;
                let pressed = pointer.pressed_at.take();
                pointer.hover = cursor.position_in(bounds).and_then(|p| self.hit(p, size));
                let clicked = pressed
                    .zip(cursor.position())
                    .and_then(|(pressed, released)| {
                        let origin = bounds.position();
                        let local = |p: Point| Point::new(p.x - origin.x, p.y - origin.y);
                        self.clicked(local(pressed), local(released), size)
                    });
                match clicked {
                    Some(target) => {
                        Some(Action::publish(Message::SelectMarker(target)).and_capture())
                    }
                    None => Some(Action::request_redraw().and_capture()),
                }
            }
            mouse::Event::WheelScrolled { delta } => {
                let anchor = cursor.position_in(bounds)?;
                let lines = match *delta {
                    ScrollDelta::Lines { y, .. } => y,
                    ScrollDelta::Pixels { y, .. } => y / 40.0,
                };
                if lines == 0.0 {
                    return None;
                }
                Some(
                    Action::publish(Message::Zoom {
                        lines,
                        anchor,
                        size,
                    })
                    .and_capture(),
                )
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
        let mut layers = self.layers(pointer, renderer, bounds);
        if let Some(marker) = self.selected.and_then(|id| self.model.marker(id)) {
            let mut frame = Frame::new(renderer, size);
            self.draw_selection(&mut frame, size, marker);
            layers.push(frame.into_geometry());
        }
        if pointer.drag_from.is_none() {
            if let Some(marker) = pointer
                .hover
                .as_deref()
                .and_then(|id| self.model.marker(id))
            {
                let mut frame = Frame::new(renderer, size);
                self.draw_tooltip(&mut frame, size, marker);
                layers.push(frame.into_geometry());
            }
        }
        layers
    }

    fn mouse_interaction(
        &self,
        pointer: &Pointer,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> mouse::Interaction {
        if pointer.drag_from.is_some() {
            mouse::Interaction::Grabbing
        } else if pointer.hover.is_some() && cursor.is_over(bounds) {
            mouse::Interaction::Pointer
        } else if cursor.is_over(bounds) {
            mouse::Interaction::Grab
        } else {
            mouse::Interaction::default()
        }
    }
}

/// Status line, home-location notice and the zoom/reset controls above the map.
pub fn toolbar<'a>(
    viewport: Viewport,
    model: &MapModel,
    home_set: bool,
    p: Palette,
) -> Element<'a, Message> {
    let caption = match (model.endpoint_count, model.clustered) {
        (0, _) => "No remote servers to plot - local addresses and servers with no known \
                   location are not shown"
            .to_owned(),
        (count, true) => format!(
            "{count} remote servers grouped into {} regions",
            model.markers.len()
        ),
        (1, false) => "1 remote server".to_owned(),
        (count, false) => format!("{count} remote servers"),
    };
    let mut status = row![text(caption).size(13).color(p.text_secondary)]
        .spacing(10)
        .align_y(Alignment::Center);
    if !home_set {
        status = status.push(
            Badge::new("No home location set - arcs are hidden")
                .tone(Tone::Info)
                .view(p),
        );
    }

    let control = |label: &'a str, hint: &'a str, message: Option<Message>| {
        let button = focus_button(p, text(label).size(13))
            .padding([4, 10])
            .style(p.button(ButtonKind::Ghost))
            .on_press_maybe(message);
        Tooltip::new(button, hint).view(p)
    };
    let zoom = viewport.zoom();
    let controls = row![
        control(
            "+",
            "Zoom in",
            (zoom < super::projection::MAX_ZOOM).then_some(Message::ZoomIn)
        ),
        control(
            "-",
            "Zoom out",
            (zoom > super::projection::MIN_ZOOM).then_some(Message::ZoomOut)
        ),
        control(
            "Reset view",
            "Show the whole map",
            (!viewport.is_home()).then_some(Message::ResetView)
        ),
    ]
    .spacing(6);

    row![status, space().width(Length::Fill), controls]
        .spacing(12)
        .align_y(Alignment::Center)
        .into()
}

/// The canvas inside a bordered frame matching the app's panels.
pub fn framed<'a>(map: Element<'a, Message>, p: Palette) -> Element<'a, Message> {
    container(map)
        .padding(1)
        .width(Length::Fill)
        .style(p.card())
        .into()
}

#[cfg(test)]
mod tests {
    use super::super::projection::GeoBounds;
    use super::*;

    #[test]
    fn colors_follow_the_palette() {
        let p = Palette::default();
        let colors = MapColors::from_palette(&p);
        assert_eq!(colors.marker, p.accent);
        assert_eq!(colors.home, p.success);
        assert_ne!(colors.land, p.raised);
    }

    #[test]
    fn map_colors_use_the_shared_alpha_tokens() {
        let p = Palette::default();
        let colors = MapColors::from_palette(&p);
        assert_eq!(colors.ocean, with_alpha(p.accent, alpha::MAP_OCEAN));
        assert_eq!(
            colors.outline,
            with_alpha(p.border_strong, alpha::MAP_OUTLINE)
        );
        assert_eq!(colors.arc_from, with_alpha(p.accent2, alpha::MAP_ARC));
        assert_eq!(colors.arc_to, with_alpha(p.accent, alpha::MAP_ARC));
        assert_eq!(
            colors.tooltip_background,
            with_alpha(p.panel, alpha::MAP_TOOLTIP)
        );
    }

    #[test]
    fn marks_scale_down_with_the_canvas_within_bounds() {
        assert_eq!(mark_scale(FULL_SCALE_SIZE), 1.0);
        assert_eq!(mark_scale(Size::new(1600.0, 900.0)), 1.0, "never enlarged");
        assert_eq!(mark_scale(Size::new(200.0, 110.0)), MIN_MARK_SCALE);
        assert_eq!(mark_scale(Size::ZERO), MIN_MARK_SCALE);
        let mid = mark_scale(Size::new(540.0, 400.0));
        assert!((mid - 0.6).abs() < 1e-6, "{mid}");
        assert_eq!(
            mark_scale(Size::new(1600.0, 230.0)),
            0.5,
            "a wide, short canvas follows its height"
        );
        let mut last = 0.0;
        for step in 0..=40 {
            let width = 100.0 + step as f32 * 30.0;
            let scale = mark_scale(Size::new(width, width / 2.0));
            assert!(scale >= last, "monotonic at {width}");
            last = scale;
        }
    }

    #[test]
    fn a_small_canvas_keeps_dots_visible_and_settles_arcs_at_once() {
        let marker = Marker {
            id: "a".into(),
            position: GeoPoint::new(0.0, 0.0),
            region_label: String::new(),
            endpoints: 1,
            clustered: false,
            flows: vec![],
            bytes: None,
            connections: 0,
        };
        let full = MapCanvas::radius(&marker, FULL_SCALE_SIZE);
        let small = MapCanvas::radius(&marker, Size::new(200.0, 110.0));
        assert_eq!(full, marker.radius());
        assert!(small < full && small >= MIN_SCALED_RADIUS);

        let caches = MapCaches::default();
        let flows = [super::super::located_flow("1.1.1.1", 59.0, 18.0)];
        let model = MapModel::build(&flows, None);
        let canvas = MapCanvas::embedded(&caches, &model, test_colors(), false, None).0;
        let tiny = Size::new(300.0, 80.0);
        let mut pointer = Pointer::default();
        let start = Instant::now();
        let action: Option<Action<()>> = canvas.on_frame(&mut pointer, start, tiny);
        assert!(action.is_none(), "a tiny map requests no frame");
        assert!(!canvas.animating(&pointer, tiny));
        let visuals = canvas.visuals(&pointer, tiny);
        assert_eq!(visuals.len(), 1);
        assert_eq!(visuals[0].presence, 1.0);
    }

    fn test_colors() -> MapColors {
        MapColors::from_palette(&Palette::default())
    }

    const ROOMY: Size = Size::new(300.0, 160.0);

    fn flow_with(ip: &str, connections: u64) -> FlowStat {
        let mut flow = super::super::located_flow(ip, 59.0, 18.0);
        flow.connection_count = connections;
        flow
    }

    /// Runs one frame of `canvas` at `at` and reports whether it asked for another.
    fn frame(canvas: &MapCanvas, pointer: &mut Pointer, at: Instant) -> bool {
        let action: Option<Action<()>> = canvas.on_frame(pointer, at, ROOMY);
        action.is_some()
    }

    fn presence_of(canvas: &MapCanvas, pointer: &Pointer, id: &str) -> Option<f32> {
        canvas
            .visuals(pointer, ROOMY)
            .iter()
            .find(|visual| visual.marker.id == id)
            .map(|visual| visual.presence)
    }

    #[test]
    fn a_removed_marker_stays_drawn_and_fades_before_it_drops() {
        let caches = MapCaches::default();
        let present = MapModel::build(&[flow_with("1.1.1.1", 1)], None);
        let gone = MapModel::build(&[], None);
        let with = MapCanvas::embedded(&caches, &present, test_colors(), false, None).0;
        let without = MapCanvas::embedded(&caches, &gone, test_colors(), false, None).0;
        let id = present.markers[0].id.clone();
        let mut pointer = Pointer::default();
        let t0 = Instant::now();
        frame(&with, &mut pointer, t0);
        let settled = t0 + APPEAR + Duration::from_millis(1);
        assert!(!frame(&with, &mut pointer, settled));
        assert_eq!(presence_of(&with, &pointer, &id), Some(1.0));

        assert!(
            frame(&without, &mut pointer, settled),
            "a fade needs frames"
        );
        let mid = settled + APPEAR / 2;
        assert!(frame(&without, &mut pointer, mid));
        let faded = presence_of(&without, &pointer, &id).expect("still drawn while fading");
        assert!(faded > 0.0 && faded < 1.0, "{faded}");

        let end = settled + APPEAR + Duration::from_millis(1);
        assert!(!frame(&without, &mut pointer, end), "settled fade is idle");
        assert_eq!(presence_of(&without, &pointer, &id), None, "dropped");
    }

    #[test]
    fn a_returning_marker_fades_back_in_from_where_it_was() {
        let caches = MapCaches::default();
        let present = MapModel::build(&[flow_with("1.1.1.1", 1)], None);
        let gone = MapModel::build(&[], None);
        let with = MapCanvas::embedded(&caches, &present, test_colors(), false, None).0;
        let without = MapCanvas::embedded(&caches, &gone, test_colors(), false, None).0;
        let id = present.markers[0].id.clone();
        let mut pointer = Pointer::default();
        let t0 = Instant::now();
        frame(&with, &mut pointer, t0);
        let settled = t0 + APPEAR + Duration::from_millis(1);
        frame(&with, &mut pointer, settled);
        frame(&without, &mut pointer, settled);
        let mid = settled + APPEAR / 4;
        frame(&without, &mut pointer, mid);
        let low = presence_of(&without, &pointer, &id).expect("fading");
        assert!(frame(&with, &mut pointer, mid));
        let back = presence_of(&with, &pointer, &id).expect("kept");
        assert!((back - low).abs() < 1e-3, "no jump: {low} vs {back}");
        assert_eq!(pointer.tracks.len(), 1);
    }

    #[test]
    fn dot_radius_eases_to_a_new_size_then_settles() {
        let caches = MapCaches::default();
        let small = MapModel::build(&[flow_with("1.1.1.1", 1)], None);
        let big = MapModel::build(&[flow_with("1.1.1.1", 200)], None);
        assert!(big.markers[0].radius() > small.markers[0].radius());
        let before = MapCanvas::embedded(&caches, &small, test_colors(), false, None).0;
        let after = MapCanvas::embedded(&caches, &big, test_colors(), false, None).0;
        let mut pointer = Pointer::default();
        let t0 = Instant::now();
        frame(&before, &mut pointer, t0);
        let settled = t0 + APPEAR + Duration::from_millis(1);
        assert!(!frame(&before, &mut pointer, settled));

        assert!(frame(&after, &mut pointer, settled), "resize needs frames");
        let radius = |at: Instant| pointer.tracks[0].radius.at(at);
        let (from, to) = (small.markers[0].radius(), big.markers[0].radius());
        let glide = before.resize.duration;
        let mid = radius(settled + glide / 2);
        assert!(mid > from && mid < to, "{from} < {mid} < {to}");

        let end = settled + glide + Duration::from_millis(1);
        assert!(!frame(&after, &mut pointer, end));
        assert_eq!(pointer.tracks[0].radius.at(end), to);
        assert!(
            !frame(&after, &mut pointer, end + glide),
            "idle once settled"
        );
    }

    #[test]
    fn arc_width_eases_when_the_count_changes() {
        let now = Instant::now();
        let resize = Resize {
            duration: APPEAR,
            easing: Easing::EaseOutCubic,
        };
        let marker = Marker {
            id: "a".into(),
            position: GeoPoint::new(0.0, 0.0),
            region_label: String::new(),
            endpoints: 1,
            clustered: false,
            flows: vec![],
            bytes: None,
            connections: 0,
        };
        let arc = |count| arcs::ArcDatum {
            id: "a".into(),
            source_lat: 0.0,
            source_lon: 0.0,
            target_lat: 10.0,
            target_lon: 10.0,
            label: String::new(),
            count,
        };
        let mut track = Track::new(&marker, Some(&arc(1)), now, false, resize);
        assert!(!track.moving(now));
        track.update(&marker, Some(&arc(16)), now);
        assert!(track.moving(now));
        let (from, to) = (arc_width(1), arc_width(16));
        let mid = track.width.at(now + APPEAR / 2);
        assert!(mid > from && mid < to, "{from} < {mid} < {to}");
        let end = now + APPEAR;
        assert_eq!(track.width.at(end), to);
        assert!(!track.moving(end));
    }

    #[test]
    fn reduced_motion_snaps_and_requests_no_frame() {
        let caches = MapCaches::default();
        let small = MapModel::build(&[flow_with("1.1.1.1", 1)], None);
        let big = MapModel::build(&[flow_with("1.1.1.1", 200), flow_with("2.2.2.2", 1)], None);
        let gone = MapModel::build(&[], None);
        let canvas = |model| MapCanvas::embedded(&caches, model, test_colors(), true, None).0;
        let mut pointer = Pointer::default();
        let t0 = Instant::now();
        assert!(!frame(&canvas(&small), &mut pointer, t0));
        assert_eq!(pointer.tracks.len(), 1);
        assert!(!frame(&canvas(&big), &mut pointer, t0));
        assert!(!canvas(&big).animating(&pointer, ROOMY));
        let big_canvas = canvas(&big);
        let visuals = big_canvas.visuals(&pointer, ROOMY);
        assert_eq!(visuals.len(), 2);
        assert!(visuals.iter().all(|visual| visual.presence == 1.0));
        assert!(!frame(&canvas(&gone), &mut pointer, t0));
        assert!(canvas(&gone).visuals(&pointer, ROOMY).is_empty());
        assert!(pointer.tracks.is_empty());
    }

    #[test]
    fn turning_reduced_motion_on_mid_fade_settles_at_once() {
        let caches = MapCaches::default();
        let model = MapModel::build(&[flow_with("1.1.1.1", 1)], None);
        let animated = MapCanvas::embedded(&caches, &model, test_colors(), false, None).0;
        let reduced = MapCanvas::embedded(&caches, &model, test_colors(), true, None).0;
        let mut pointer = Pointer::default();
        let t0 = Instant::now();
        assert!(frame(&animated, &mut pointer, t0), "growing in");
        assert!(!frame(
            &reduced,
            &mut pointer,
            t0 + Duration::from_millis(50)
        ));
        assert!(!reduced.animating(&pointer, ROOMY));
        assert!(!pointer.tracks[0].moving(t0 + Duration::from_millis(50)));
    }

    #[test]
    fn a_widget_map_glides_over_the_feed_interval() {
        let caches = MapCaches::default();
        let model = MapModel::build(&[], None);
        let widget = MapCanvas::embedded(&caches, &model, test_colors(), false, None).0;
        assert_eq!(
            widget.resize.duration,
            MotionDuration::WidgetGlide.as_duration()
        );
        assert_eq!(widget.resize.easing, Easing::Linear);
    }

    #[test]
    fn an_embedded_map_leaves_every_mouse_event_to_the_window() {
        let caches = MapCaches::default();
        let model = MapModel::build(&[], None);
        let canvas = MapCanvas::embedded(
            &caches,
            &model,
            MapColors::from_palette(&Palette::default()),
            false,
            None,
        );
        let bounds = Rectangle::new(Point::ORIGIN, Size::new(360.0, 180.0));
        let inside = Cursor::Available(Point::new(180.0, 90.0));
        let mut pointer = Pointer::default();
        let events = [
            mouse::Event::ButtonPressed(Button::Left),
            mouse::Event::CursorMoved {
                position: Point::new(200.0, 100.0),
            },
            mouse::Event::ButtonReleased(Button::Left),
            mouse::Event::ButtonPressed(Button::Right),
            mouse::Event::WheelScrolled {
                delta: ScrollDelta::Lines { x: 0.0, y: 2.0 },
            },
        ];
        for event in events {
            let action: Option<Action<()>> = canvas::Program::update(
                &canvas,
                &mut pointer,
                &Event::Mouse(event),
                bounds,
                inside,
            );
            assert!(action.is_none(), "{event:?} was taken");
        }
        assert!(pointer.drag_from.is_none() && pointer.hover.is_none());
        assert_eq!(
            canvas::Program::<()>::mouse_interaction(&canvas, &pointer, bounds, inside),
            mouse::Interaction::default()
        );
    }

    #[test]
    fn a_right_press_names_the_marker_under_it_or_none() {
        let flows = [super::super::located_flow("1.1.1.1", 59.0, 18.0)];
        let caches = MapCaches::default();
        let model = MapModel::build(&flows, None);
        let colors = MapColors::from_palette(&Palette::default());
        let canvas = MapCanvas::embedded(&caches, &model, colors, false, None).0;
        let size = Size::new(900.0, MAP_HEIGHT);
        let bounds = Rectangle::new(Point::new(40.0, 30.0), size);
        let marker = Viewport::home()
            .project(model.markers[0].position, size)
            .to_point();
        let press = |local: Point| {
            let window = Point::new(bounds.x + local.x, bounds.y + local.y);
            let mut pointer = Pointer::default();
            canvas::Program::update(
                &canvas,
                &mut pointer,
                &Event::Mouse(mouse::Event::ButtonPressed(Button::Right)),
                bounds,
                Cursor::Available(window),
            )
        };
        let Some(action) = press(marker) else {
            panic!("a right press over the marker is taken");
        };
        let (message, _, _) = action.into_inner();
        let Some(Message::MarkerMenu { id, position, geo }) = message else {
            panic!("a right press publishes the marker menu");
        };
        assert_eq!(id.as_deref(), Some("1.1.1.1:443"));
        assert_eq!(
            position,
            Point::new(bounds.x + marker.x, bounds.y + marker.y)
        );
        assert_eq!(geo, Some(model.markers[0].position));

        let empty = press(Point::new(2.0, 2.0)).and_then(|action| action.into_inner().0);
        assert!(matches!(empty, Some(Message::MarkerMenu { id: None, .. })));
    }

    #[test]
    fn a_click_hits_the_marker_and_a_drag_does_not() {
        let flows = [super::super::located_flow("1.1.1.1", 59.0, 18.0)];
        let caches = MapCaches::default();
        let model = MapModel::build(&flows, None);
        let colors = MapColors::from_palette(&Palette::default());
        let canvas = MapCanvas::embedded(&caches, &model, colors, false, None);
        let size = Size::new(900.0, MAP_HEIGHT);
        let at = Viewport::home()
            .project(model.markers[0].position, size)
            .to_point();
        let nudge = Point::new(at.x + 2.0, at.y);
        assert_eq!(
            canvas.0.clicked(at, nudge, size),
            Some(Some("1.1.1.1:443".to_owned()))
        );
        let far = Point::new(at.x + 40.0, at.y);
        assert_eq!(canvas.0.clicked(at, far, size), None, "a drag is a pan");
        let empty = Point::new(5.0, 5.0);
        assert_eq!(canvas.0.clicked(empty, empty, size), Some(None));
    }

    #[test]
    fn culling_box_covers_the_world_at_home() {
        let visible = Viewport::home().visible(Size::new(900.0, MAP_HEIGHT));
        assert!(visible.intersects(&GeoBounds::WORLD));
        assert!(visible.west <= -180.0 && visible.east >= 180.0);
    }
}
