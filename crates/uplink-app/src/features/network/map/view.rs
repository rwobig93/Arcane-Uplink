//! Map canvas: cached basemap, endpoint and arc layer, hover tooltip, drag pan and wheel zoom.
//!
//! The basemap and the data layer each sit in a [`KeyedCache`], so an idle map reuses its
//! tessellated geometry and redraws nothing. Arcs grow in when an endpoint first appears; that
//! animation is driven from the canvas's own redraw events and stops requesting frames as soon
//! as the last arc settles.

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
use super::model::{MapModel, Marker};
use super::projection::{GeoBounds, GeoPoint, ScreenPoint, Viewport};
use super::{arcs, Message, State};
use crate::kit::badge::{Badge, Tone};
use crate::kit::chart::{tooltip_origin, KeyedCache};
use crate::kit::focus_button::focus_button;
use crate::kit::tooltip::Tooltip;
use crate::motion::{frame_interval, Easing};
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
const LABEL_SIZE: f32 = 12.0;
/// Rough advance of a 12 px glyph; canvas text cannot be measured before drawing.
const CHAR_WIDTH: f32 = LABEL_SIZE * 0.6;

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
    /// Time of the latest redraw, the clock for appearance animation.
    now: Option<Instant>,
    revision: Option<u64>,
    /// When each marker first appeared.
    appeared: HashMap<String, Instant>,
}

pub struct MapCanvas<'a> {
    viewport: Viewport,
    caches: &'a MapCaches,
    model: MapModel,
    flows: &'a [FlowStat],
    colors: MapColors,
    reduced_motion: bool,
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
            model,
            flows,
            colors,
            reduced_motion,
        }
    }

    pub fn view(self) -> Element<'a, Message> {
        Canvas::new(self)
            .width(Length::Fill)
            .height(Length::Fixed(MAP_HEIGHT))
            .into()
    }

    /// Eased 0..=1 appearance of the marker `id`.
    fn progress(&self, pointer: &Pointer, id: &str) -> f32 {
        if self.reduced_motion {
            return 1.0;
        }
        match (pointer.now, pointer.appeared.get(id)) {
            (Some(now), Some(start)) => Easing::EaseOutCubic
                .apply(now.saturating_duration_since(*start).as_secs_f32() / APPEAR.as_secs_f32()),
            _ => 1.0,
        }
    }

    fn animating(&self, pointer: &Pointer) -> bool {
        let Some(now) = pointer.now else {
            return false;
        };
        !self.reduced_motion
            && pointer
                .appeared
                .values()
                .any(|start| now.saturating_duration_since(*start) < APPEAR)
    }

    fn on_frame(&self, pointer: &mut Pointer, now: Instant) -> Option<Action<Message>> {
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
        self.animating(pointer).then(|| next_frame(now))
    }

    fn hit(&self, at: Point, size: Size) -> Option<String> {
        let at = ScreenPoint::from(at);
        self.model
            .markers
            .iter()
            .filter_map(|marker| {
                let distance = self.viewport.project(marker.position, size).distance(at);
                (distance <= f64::from(marker.radius()) + HIT_SLOP_PX).then_some((distance, marker))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, marker)| marker.id.clone())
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

        let visible = viewport.visible(size);
        let min_step = OUTLINE_MIN_STEP_PX;
        let outlines = Path::new(|builder| {
            for country in Basemap::world().countries() {
                if !country.bounds.intersects(&visible) {
                    continue;
                }
                for ring in &country.rings {
                    let mut points = ring.iter().map(|p| {
                        viewport.project(GeoPoint::new(f64::from(p[0]), f64::from(p[1])), size)
                    });
                    let Some(first) = points.next() else {
                        continue;
                    };
                    builder.move_to(first.to_point());
                    let mut last = first;
                    for point in points {
                        if (point.x - last.x).abs() + (point.y - last.y).abs() >= min_step {
                            builder.line_to(point.to_point());
                            last = point;
                        }
                    }
                    builder.close();
                }
            }
        });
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
                .with_width(0.6),
        );
    }

    fn draw_layer(&self, frame: &mut Frame, size: Size, pointer: &Pointer) {
        let viewport = self.viewport;
        let project = |geo: GeoPoint| viewport.project(geo, size).to_point();

        for arc in &self.model.arcs {
            let progress = self.progress(pointer, &arc.id);
            if progress <= 0.0 {
                continue;
            }
            let start = project(arc.source());
            let end = project(arc.target());
            let width = (1.2 + 0.6 * (arc.count.max(1) as f32).log2()).min(4.0);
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
            let progress = self.progress(pointer, &marker.id);
            let center = project(marker.position);
            let radius = marker.radius() * (0.35 + 0.65 * progress);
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
                    .with_width(1.0),
            );
        }

        if let Some(home) = self.model.home {
            let center = project(home);
            frame.fill(&Path::circle(center, 4.5), self.colors.home);
            frame.stroke(
                &Path::circle(center, 8.0),
                Stroke::default()
                    .with_color(with_alpha(self.colors.home, alpha::MAP_HOME_RING))
                    .with_width(1.5),
            );
        }
    }

    fn draw_tooltip(&self, frame: &mut Frame, size: Size, marker: &Marker) {
        let center = self.viewport.project(marker.position, size).to_point();
        frame.stroke(
            &Path::circle(center, marker.radius() + 3.0),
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
}

fn next_frame(now: Instant) -> Action<Message> {
    match frame_interval(RendererInfo::current().backend) {
        Some(interval) => Action::request_redraw_at(now + interval),
        None => Action::request_redraw(),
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
                return self.on_frame(pointer, *now);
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
                pointer.hover = None;
                Some(Action::request_redraw().and_capture())
            }
            mouse::Event::ButtonReleased(Button::Left) => {
                pointer.drag_from.take()?;
                pointer.hover = cursor.position_in(bounds).and_then(|p| self.hit(p, size));
                Some(Action::request_redraw().and_capture())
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
            moving: pointer.now.filter(|_| self.animating(pointer)),
        };
        let mut layers = vec![
            self.caches
                .basemap
                .draw(renderer, size, basemap_key, |f| self.draw_basemap(f, size)),
            self.caches.layer.draw(renderer, size, layer_key, |f| {
                self.draw_layer(f, size, pointer)
            }),
        ];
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
    fn culling_box_covers_the_world_at_home() {
        let visible = Viewport::home().visible(Size::new(900.0, MAP_HEIGHT));
        assert!(visible.intersects(&GeoBounds::WORLD));
        assert!(visible.west <= -180.0 && visible.east >= 180.0);
    }
}
