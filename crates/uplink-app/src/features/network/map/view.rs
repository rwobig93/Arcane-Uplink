//! Map canvas: cached basemap, endpoint and arc layer, hover tooltip, drag pan and wheel zoom.
//! The embedded form draws the same layers at the home view and leaves every mouse event to
//! whatever contains it.
//!
//! The basemap and the data layer each sit in a [`KeyedCache`], so an idle map reuses its
//! tessellated geometry and redraws nothing. Arcs grow in when an endpoint first appears; that
//! animation is driven from the canvas's own redraw events and stops requesting frames as soon
//! as the last arc settles.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use iced::mouse::{self, Button, Cursor, ScrollDelta};
use iced::widget::canvas::{
    self, fill::Rule, gradient::Linear, Action, Event, Fill, Frame, Geometry, Gradient, Path,
    Stroke, Style, Text,
};
use iced::widget::{container, row, space, text, Canvas};
use iced::{
    window, Alignment, Color, Element, Length, Point, Rectangle, Renderer, Size, Theme, Vector,
};
use uplink_proto::network::FlowStat;

use super::basemap::Basemap;
use super::edge_fade::{EdgeFade, FadeColors};
use super::model::{MapModel, Marker};
use super::projection::{GeoBounds, GeoPoint, ScreenPoint, Viewport};
use super::{arcs, Message, State};
use crate::kit::badge::{Badge, Tone};
use crate::kit::chart::{tooltip_origin, KeyedCache};
use crate::kit::focus_button::focus_button;
use crate::kit::tooltip::Tooltip;
use crate::motion::{frame_interval, Easing, FramePace};
use crate::platform::renderer::RendererInfo;
use crate::theme::color::{lerp_color, with_alpha};
use crate::theme::style::alpha;
use crate::theme::{ButtonKind, Palette};

pub const MAP_HEIGHT: f32 = 460.0;
const APPEAR: Duration = Duration::from_millis(700);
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
    /// Frame time while arcs are still growing; `None` once everything settled.
    moving: Option<Instant>,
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
    /// Time of the latest redraw, the clock for appearance animation.
    now: Option<Instant>,
    revision: Option<u64>,
    /// When each marker first appeared.
    appeared: HashMap<String, Instant>,
}

pub struct MapCanvas<'a> {
    viewport: Viewport,
    caches: &'a MapCaches,
    model: Cow<'a, MapModel>,
    flows: &'a [FlowStat],
    colors: MapColors,
    reduced_motion: bool,
    /// Redraw interval while arcs grow; `None` follows the renderer's own frame rate.
    pace: Option<FramePace>,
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
            pace: None,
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
            selected: None,
        })
    }

    pub fn view(self) -> Element<'a, Message> {
        Canvas::new(self)
            .width(Length::Fill)
            .height(Length::Fixed(MAP_HEIGHT))
            .into()
    }

    /// Whether arcs grow in on a canvas of `size`; a tiny map shows them settled.
    fn animates(&self, size: Size) -> bool {
        !self.reduced_motion && size.height >= MIN_ANIMATED_HEIGHT
    }

    /// Eased 0..=1 appearance of the marker `id`.
    fn progress(&self, pointer: &Pointer, id: &str, size: Size) -> f32 {
        if !self.animates(size) {
            return 1.0;
        }
        match (pointer.now, pointer.appeared.get(id)) {
            (Some(now), Some(start)) => Easing::EaseOutCubic
                .apply(now.saturating_duration_since(*start).as_secs_f32() / APPEAR.as_secs_f32()),
            _ => 1.0,
        }
    }

    fn animating(&self, pointer: &Pointer, size: Size) -> bool {
        let Some(now) = pointer.now else {
            return false;
        };
        self.animates(size)
            && pointer
                .appeared
                .values()
                .any(|start| now.saturating_duration_since(*start) < APPEAR)
    }

    /// Dot radius of `marker` on a canvas of `size`.
    fn radius(marker: &Marker, size: Size) -> f32 {
        (marker.radius() * mark_scale(size)).max(MIN_SCALED_RADIUS)
    }

    fn on_frame<M>(&self, pointer: &mut Pointer, now: Instant, size: Size) -> Option<Action<M>> {
        pointer.now = Some(now);
        if pointer.revision != Some(self.model.revision) {
            pointer.revision = Some(self.model.revision);
            let current: HashSet<&str> = self.model.markers.iter().map(|m| m.id.as_str()).collect();
            pointer
                .appeared
                .retain(|id, _| current.contains(id.as_str()));
            for marker in &self.model.markers {
                pointer.appeared.entry(marker.id.clone()).or_insert(now);
            }
        }
        self.animating(pointer, size)
            .then(|| next_frame(now, self.pace))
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
        let viewport = self.viewport;
        let corner = |lon, lat| viewport.project(GeoPoint::new(lon, lat), size).to_point();
        let world = GeoBounds::WORLD;
        let north_west = corner(world.west, world.north);
        let south_east = corner(world.east, world.south);
        frame.fill_rectangle(
            north_west,
            Size::new(south_east.x - north_west.x, south_east.y - north_west.y),
            self.colors.ocean,
        );

        let scale = mark_scale(size);
        EdgeFade::for_canvas(size, scale).draw(
            frame,
            &viewport,
            size,
            &FadeColors {
                ocean: self.colors.ocean,
                land: self.colors.land,
                outline: self.colors.outline,
            },
            0.6 * scale,
            OUTLINE_MIN_STEP_PX,
        );

        let visible = viewport.visible(size);
        let outlines =
            Basemap::world().outline_path(&viewport, size, &visible, 0.0, OUTLINE_MIN_STEP_PX);
        frame.fill(
            &outlines,
            Fill {
                style: Style::Solid(self.colors.land),
                rule: Rule::EvenOdd,
            },
        );
        frame.stroke(
            &outlines,
            Stroke::default()
                .with_color(self.colors.outline)
                .with_width(0.6 * mark_scale(size)),
        );
    }

    fn draw_layer(&self, frame: &mut Frame, size: Size, pointer: &Pointer) {
        let viewport = self.viewport;
        let project = |geo: GeoPoint| viewport.project(geo, size).to_point();
        let scale = mark_scale(size);

        for arc in &self.model.arcs {
            let progress = self.progress(pointer, &arc.id, size);
            if progress <= 0.0 {
                continue;
            }
            let start = project(arc.source());
            let end = project(arc.target());
            let width = (1.2 + 0.6 * (arc.count.max(1) as f32).log2()).min(4.0) * scale;
            let style = if start.distance(end) >= 1.0 {
                Style::Gradient(Gradient::Linear(
                    Linear::new(start, end)
                        .add_stop(0.0, self.colors.arc_from)
                        .add_stop(1.0, self.colors.arc_to),
                ))
            } else {
                Style::Solid(self.colors.arc_to)
            };
            let path = arcs::great_circle(arc.source(), arc.target(), f64::from(progress));
            for run in arcs::split_at_antimeridian(&path) {
                if run.len() < 2 {
                    continue;
                }
                let line = Path::new(|builder| {
                    builder.move_to(project(run[0]));
                    for &point in &run[1..] {
                        builder.line_to(project(point));
                    }
                });
                frame.stroke(
                    &line,
                    Stroke {
                        style,
                        width,
                        ..Stroke::default()
                    },
                );
            }
        }

        for marker in &self.model.markers {
            let progress = self.progress(pointer, &marker.id, size);
            let center = project(marker.position);
            let radius = Self::radius(marker, size) * (0.35 + 0.65 * progress);
            let color = if marker.clustered {
                self.colors.cluster
            } else {
                self.colors.marker
            };
            let dot = Path::circle(center, radius);
            frame.fill(&dot, with_alpha(color, alpha::MAP_MARKER * progress));
            frame.stroke(
                &dot,
                Stroke::default()
                    .with_color(with_alpha(
                        self.colors.marker_edge,
                        alpha::MAP_MARKER_EDGE * progress,
                    ))
                    .with_width(scale),
            );
        }

        if let Some(home) = self.model.home {
            let center = project(home);
            frame.fill(&Path::circle(center, 4.5 * scale), self.colors.home);
            frame.stroke(
                &Path::circle(center, 8.0 * scale),
                Stroke::default()
                    .with_color(with_alpha(self.colors.home, alpha::MAP_HOME_RING))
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
        let model = MapModel::build(&[], None);
        let canvas = MapCanvas::embedded(
            &caches,
            &model,
            MapColors::from_palette(&Palette::default()),
            false,
            None,
        );
        let mut pointer = Pointer::default();
        let start = Instant::now();
        pointer.now = Some(start);
        pointer.appeared.insert("a".into(), start);
        assert!(canvas.0.animating(&pointer, Size::new(300.0, 160.0)));
        assert!(!canvas.0.animating(&pointer, Size::new(300.0, 80.0)));
        assert_eq!(
            canvas.0.progress(&pointer, "a", Size::new(300.0, 80.0)),
            1.0
        );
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
