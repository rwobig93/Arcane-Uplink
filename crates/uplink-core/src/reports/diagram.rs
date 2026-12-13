//! Path diagram geometry shared by the HTML (SVG) and PDF reports.
//!
//! [`PathDiagram::layout`] places one circle per hop on a grid of fixed-width
//! cells that wraps into rows, so the width is bounded however long the path
//! is. Each node carries at most two label lines (operator, address) centred
//! under it and truncated with an ellipsis to its cell, which makes labels
//! unable to overlap by construction: a label never leaves its cell, cells do
//! not overlap, and the connectors run along the circle centre line, the cell
//! edges and the gap between rows. The full operator and address belong in a
//! legend table next to the diagram, so truncation loses nothing.
//!
//! Coordinates are in points (PDF) or CSS pixels (SVG) with the origin at the
//! top left and y growing downward. Layout is plain `f32` arithmetic without
//! transcendental functions, so it is identical on every platform.

use std::fmt::Write as _;

use super::escape;
use super::metrics::Face;
use super::theme::ReportPalette;
use super::ReportHop;

const PAD: f32 = 4.0;
const RADIUS: f32 = 12.0;
const MIN_CELL: f32 = 84.0;
const MAX_CELL: f32 = 128.0;
/// Horizontal space kept between a label and its cell edge.
const LABEL_INSET: f32 = 4.0;
/// Vertical space between a circle and its first label line.
const LABEL_GAP: f32 = 4.0;
const OPERATOR_SIZE: f32 = 8.0;
const ADDRESS_SIZE: f32 = 7.0;
const TTL_SIZE: f32 = 9.0;
/// Label line height as a multiple of its font size.
const LINE_FACTOR: f32 = 1.25;
const ROW_GAP: f32 = 14.0;
const CORNER: f32 = 5.0;
/// Cubic Bezier control distance for a quarter circle of radius 1.
pub const KAPPA: f32 = 0.552_284_8;
pub const CONNECTOR_WIDTH: f32 = 1.25;

const ROW_HEIGHT: f32 =
    2.0 * RADIUS + LABEL_GAP + OPERATOR_SIZE * LINE_FACTOR + ADDRESS_SIZE * LINE_FACTOR;

/// A point in diagram coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// An axis-aligned box in diagram coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Bounds {
    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    /// Whether the two boxes share any interior area (touching edges do not).
    pub fn intersects(&self, other: &Bounds) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    /// The smallest box holding every point.
    pub fn around(points: &[Point]) -> Bounds {
        let fold = |pick: fn(&Point) -> f32, start: f32, keep: fn(f32, f32) -> f32| {
            points.iter().map(pick).fold(start, keep)
        };
        let left = fold(|p| p.x, f32::INFINITY, f32::min);
        let right = fold(|p| p.x, f32::NEG_INFINITY, f32::max);
        let top = fold(|p| p.y, f32::INFINITY, f32::min);
        let bottom = fold(|p| p.y, f32::NEG_INFINITY, f32::max);
        Bounds {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        }
    }

    /// Grown by `by` on every side.
    pub fn inflate(&self, by: f32) -> Bounds {
        Bounds {
            x: self.x - by,
            y: self.y - by,
            width: self.width + 2.0 * by,
            height: self.height + 2.0 * by,
        }
    }
}

/// How a hop fared, which decides how its node is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeState {
    Replied,
    /// Never replied to a probe.
    Silent,
    /// The hop the incident blames.
    Blamed,
    /// A hop that differs between two routes.
    Changed,
}

/// One hop as the diagram sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct DiagramNode {
    pub ttl: u8,
    /// First label line; may be empty.
    pub operator: String,
    /// Second label line, drawn in the fixed-pitch face.
    pub address: Option<String>,
    pub state: NodeState,
}

impl From<&ReportHop> for DiagramNode {
    fn from(hop: &ReportHop) -> Self {
        let operator = hop.operator();
        let address = hop.address.clone().filter(|address| *address != operator);
        let state = if hop.blamed {
            NodeState::Blamed
        } else if hop.received == 0 {
            NodeState::Silent
        } else {
            NodeState::Replied
        };
        Self {
            ttl: hop.ttl,
            operator,
            address,
            state,
        }
    }
}

/// A node with its circle resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedNode {
    pub ttl: u8,
    pub state: NodeState,
    pub center: Point,
    pub radius: f32,
    pub row: usize,
}

impl PlacedNode {
    pub fn bounds(&self) -> Bounds {
        Bounds {
            x: self.center.x - self.radius,
            y: self.center.y - self.radius,
            width: 2.0 * self.radius,
            height: 2.0 * self.radius,
        }
    }

    /// The TTL drawn centred inside the circle.
    pub fn ttl_label(&self) -> PlacedText {
        let text = self.ttl.to_string();
        let width = Face::Bold.text_width(TTL_SIZE, &text);
        PlacedText {
            text,
            face: Face::Bold,
            size: TTL_SIZE,
            // Optically centred: the digits' cap height is about 0.72 em.
            baseline: Point::new(self.center.x, self.center.y + TTL_SIZE * 0.36),
            width,
        }
    }
}

/// Which label line a [`PlacedLabel`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LabelKind {
    Operator,
    Address,
}

/// A run of text centred on `baseline.x`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedText {
    pub text: String,
    pub face: Face,
    pub size: f32,
    pub baseline: Point,
    /// Measured width of `text`.
    pub width: f32,
}

impl PlacedText {
    /// Left edge of the text.
    pub fn left(&self) -> f32 {
        self.baseline.x - self.width / 2.0
    }
}

/// A label line under a node.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedLabel {
    /// Index into [`DiagramLayout::nodes`].
    pub node: usize,
    pub kind: LabelKind,
    pub text: PlacedText,
    /// The space the line occupies: measured width by one line height.
    pub bounds: Bounds,
}

/// One piece of a connector path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Segment {
    MoveTo(Point),
    LineTo(Point),
    /// Two control points, then the end point.
    CubicTo(Point, Point, Point),
}

/// What a connector joins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConnectorKind {
    /// Two neighbours in one row.
    Link,
    /// The last node of a row to the first node of the next.
    Wrap,
    /// The path continues in the next part of a split diagram.
    ContinuesOut,
    /// The path continues from the previous part of a split diagram.
    ContinuesIn,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Connector {
    pub kind: ConnectorKind,
    pub segments: Vec<Segment>,
}

impl Connector {
    /// Every point the path passes through or is pulled toward. A cubic
    /// Bezier lies inside the hull of its control points, so these bound the
    /// drawn path.
    pub fn hull_points(&self) -> Vec<Point> {
        self.segments
            .iter()
            .flat_map(|segment| match *segment {
                Segment::MoveTo(point) | Segment::LineTo(point) => vec![point],
                Segment::CubicTo(a, b, end) => vec![a, b, end],
            })
            .collect()
    }

    /// Boxes covering each piece of the path, for collision checks.
    pub fn piece_bounds(&self) -> Vec<Bounds> {
        let mut pieces = Vec::new();
        let mut cursor: Option<Point> = None;
        for segment in &self.segments {
            match *segment {
                Segment::MoveTo(point) => cursor = Some(point),
                Segment::LineTo(point) => {
                    if let Some(from) = cursor {
                        pieces.push(Bounds::around(&[from, point]));
                    }
                    cursor = Some(point);
                }
                Segment::CubicTo(a, b, end) => {
                    if let Some(from) = cursor {
                        pieces.push(Bounds::around(&[from, a, b, end]));
                    }
                    cursor = Some(end);
                }
            }
        }
        pieces
    }
}

/// Pure diagram geometry, ready for either renderer.
#[derive(Debug, Clone, PartialEq)]
pub struct DiagramLayout {
    pub width: f32,
    pub height: f32,
    /// Nodes per full row.
    pub columns: usize,
    pub rows: usize,
    pub nodes: Vec<PlacedNode>,
    pub labels: Vec<PlacedLabel>,
    pub connectors: Vec<Connector>,
}

impl DiagramLayout {
    pub fn label_boxes(&self) -> Vec<Bounds> {
        self.labels.iter().map(|label| label.bounds).collect()
    }

    /// A static inline SVG of the layout in `palette`'s colours. Elements also
    /// carry class names so a stylesheet (the HTML print rules) can recolour
    /// them.
    pub fn to_svg(&self, palette: &ReportPalette) -> String {
        let mut svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" class=\"path-diagram\" viewBox=\"0 0 {w} {h}\" width=\"{w}\" height=\"{h}\" role=\"img\" aria-label=\"Path snapshot\"><title>Path snapshot</title>",
            w = num(self.width),
            h = num(self.height),
        );
        for connector in &self.connectors {
            let _ = write!(
                svg,
                "<path class=\"link\" d=\"{}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{}\" />",
                svg_path(&connector.segments),
                palette.text_muted.hex(),
                num(CONNECTOR_WIDTH),
            );
        }
        for node in &self.nodes {
            let style = NodeStyle::of(node.state, palette);
            let dash = if style.dashed {
                " stroke-dasharray=\"3 2\""
            } else {
                ""
            };
            let _ = write!(
                svg,
                "<circle class=\"node {class}\" cx=\"{cx}\" cy=\"{cy}\" r=\"{r}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{sw}\"{dash} />",
                class = style.class,
                cx = num(node.center.x),
                cy = num(node.center.y),
                r = num(node.radius),
                fill = style.fill.hex(),
                stroke = style.stroke.hex(),
                sw = num(style.stroke_width),
            );
            svg_text(
                &mut svg,
                "ttl",
                &node.ttl_label(),
                &palette.text.hex(),
                false,
            );
        }
        for label in &self.labels {
            let (class, color) = match label.kind {
                LabelKind::Operator => ("operator", palette.text),
                LabelKind::Address => ("address", palette.text_muted),
            };
            svg_text(&mut svg, class, &label.text, &color.hex(), true);
        }
        svg.push_str("</svg>");
        svg
    }
}

/// How a node is painted in one palette.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodeStyle {
    pub class: &'static str,
    pub fill: super::theme::Rgb,
    pub stroke: super::theme::Rgb,
    pub stroke_width: f32,
    pub dashed: bool,
}

impl NodeStyle {
    pub fn of(state: NodeState, palette: &ReportPalette) -> Self {
        match state {
            NodeState::Replied => Self {
                class: "replied",
                fill: palette.tint(palette.success),
                stroke: palette.success,
                stroke_width: 1.5,
                dashed: false,
            },
            NodeState::Silent => Self {
                class: "silent",
                fill: palette.panel,
                stroke: palette.text_muted,
                stroke_width: 1.5,
                dashed: true,
            },
            NodeState::Blamed => Self {
                class: "blamed",
                fill: palette.tint(palette.danger),
                stroke: palette.danger,
                stroke_width: 2.5,
                dashed: false,
            },
            NodeState::Changed => Self {
                class: "changed",
                fill: palette.tint(palette.warning),
                stroke: palette.warning,
                stroke_width: 2.5,
                dashed: false,
            },
        }
    }
}

/// CSS rules that repaint a [`DiagramLayout::to_svg`] diagram in `palette`
/// (CSS outranks SVG presentation attributes), for the HTML print rules.
pub(super) fn diagram_css(palette: &ReportPalette) -> String {
    let mut css = format!(
        ".path-diagram .link{{stroke:{muted}}}\n.path-diagram .ttl,.path-diagram .operator{{fill:{text}}}\n.path-diagram .address{{fill:{muted}}}",
        muted = palette.text_muted.hex(),
        text = palette.text.hex(),
    );
    for state in [
        NodeState::Replied,
        NodeState::Silent,
        NodeState::Blamed,
        NodeState::Changed,
    ] {
        let style = NodeStyle::of(state, palette);
        let _ = write!(
            css,
            "\n.path-diagram .node.{}{{fill:{};stroke:{}}}",
            style.class,
            style.fill.hex(),
            style.stroke.hex()
        );
    }
    css
}

/// The diagram layout engine.
pub struct PathDiagram;

impl PathDiagram {
    /// Lays `nodes` out in rows that fit `width`.
    pub fn layout(nodes: &[DiagramNode], width: f32) -> DiagramLayout {
        let grid = Grid::new(nodes.len(), width);
        grid.build(nodes, false, false)
    }

    /// Like [`PathDiagram::layout`], split into parts no taller than
    /// `max_height` (at least one row each) so a long path can span pages.
    /// Every part uses the same grid; split points get continuation stubs.
    pub fn layout_parts(nodes: &[DiagramNode], width: f32, max_height: f32) -> Vec<DiagramLayout> {
        let grid = Grid::new(nodes.len(), width);
        let rows_per_part =
            (((max_height - 2.0 * PAD + ROW_GAP) / (ROW_HEIGHT + ROW_GAP)).floor() as usize).max(1);
        let per_part = rows_per_part * grid.columns;
        if nodes.len() <= per_part {
            return vec![grid.build(nodes, false, false)];
        }
        let parts = nodes.len().div_ceil(per_part);
        nodes
            .chunks(per_part)
            .enumerate()
            .map(|(index, chunk)| grid.build(chunk, index > 0, index + 1 < parts))
            .collect()
    }
}

/// Cell grid for one diagram width.
#[derive(Debug, Clone, Copy)]
struct Grid {
    width: f32,
    columns: usize,
    cell: f32,
    left: f32,
}

impl Grid {
    fn new(count: usize, width: f32) -> Self {
        // Never narrower than one cell, so a node and its labels always fit.
        let width = width.max(MIN_CELL + 2.0 * PAD);
        let available = width - 2.0 * PAD;
        let columns = ((available / MIN_CELL).floor() as usize).clamp(1, count.max(1));
        let cell = (available / columns as f32).min(MAX_CELL);
        let left = PAD + (available - cell * columns as f32) / 2.0;
        Self {
            width,
            columns,
            cell,
            left,
        }
    }

    fn right(&self) -> f32 {
        self.left + self.cell * self.columns as f32
    }

    fn row_top(&self, row: usize) -> f32 {
        PAD + row as f32 * (ROW_HEIGHT + ROW_GAP)
    }

    fn center(&self, index: usize) -> Point {
        let row = index / self.columns;
        let column = index % self.columns;
        Point::new(
            self.left + (column as f32 + 0.5) * self.cell,
            self.row_top(row) + RADIUS,
        )
    }

    fn build(
        &self,
        nodes: &[DiagramNode],
        continues_in: bool,
        continues_out: bool,
    ) -> DiagramLayout {
        let rows = nodes.len().div_ceil(self.columns);
        let height = if rows == 0 {
            2.0 * PAD
        } else {
            2.0 * PAD + rows as f32 * ROW_HEIGHT + (rows - 1) as f32 * ROW_GAP
        };
        let max_label = self.cell - 2.0 * LABEL_INSET;

        let mut placed = Vec::with_capacity(nodes.len());
        let mut labels = Vec::new();
        for (index, node) in nodes.iter().enumerate() {
            let center = self.center(index);
            placed.push(PlacedNode {
                ttl: node.ttl,
                state: node.state,
                center,
                radius: RADIUS,
                row: index / self.columns,
            });
            let mut top = center.y + RADIUS + LABEL_GAP;
            let lines = [
                (
                    LabelKind::Operator,
                    Face::Regular,
                    OPERATOR_SIZE,
                    Some(&node.operator),
                ),
                (
                    LabelKind::Address,
                    Face::Mono,
                    ADDRESS_SIZE,
                    node.address.as_ref(),
                ),
            ];
            for (kind, face, size, text) in lines {
                let line_height = size * LINE_FACTOR;
                let text = face.truncate(size, text.map_or("", String::as_str), max_label);
                if !text.trim().is_empty() {
                    let width = face.text_width(size, &text);
                    labels.push(PlacedLabel {
                        node: index,
                        kind,
                        bounds: Bounds {
                            x: center.x - width / 2.0,
                            y: top,
                            width,
                            height: line_height,
                        },
                        text: PlacedText {
                            text,
                            face,
                            size,
                            baseline: Point::new(center.x, top + size),
                            width,
                        },
                    });
                }
                top += line_height;
            }
        }

        let mut connectors = Vec::new();
        for pair in placed.windows(2) {
            let (from, to) = (&pair[0], &pair[1]);
            let segments = if from.row == to.row {
                vec![
                    Segment::MoveTo(Point::new(from.center.x + RADIUS, from.center.y)),
                    Segment::LineTo(Point::new(to.center.x - RADIUS, to.center.y)),
                ]
            } else {
                // Out to the cell edge, down into the row gap, back to the
                // grid's left edge, down to the next row and in.
                let gap = self.row_top(from.row) + ROW_HEIGHT + ROW_GAP / 2.0;
                rounded(&[
                    Point::new(from.center.x + RADIUS, from.center.y),
                    Point::new(self.right(), from.center.y),
                    Point::new(self.right(), gap),
                    Point::new(self.left, gap),
                    Point::new(self.left, to.center.y),
                    Point::new(to.center.x - RADIUS, to.center.y),
                ])
            };
            let kind = if from.row == to.row {
                ConnectorKind::Link
            } else {
                ConnectorKind::Wrap
            };
            connectors.push(Connector { kind, segments });
        }
        if let (true, Some(first)) = (continues_in, placed.first()) {
            connectors.push(Connector {
                kind: ConnectorKind::ContinuesIn,
                segments: vec![
                    Segment::MoveTo(Point::new(self.left, first.center.y)),
                    Segment::LineTo(Point::new(first.center.x - RADIUS, first.center.y)),
                ],
            });
        }
        if let (true, Some(last)) = (continues_out, placed.last()) {
            connectors.push(Connector {
                kind: ConnectorKind::ContinuesOut,
                segments: vec![
                    Segment::MoveTo(Point::new(last.center.x + RADIUS, last.center.y)),
                    Segment::LineTo(Point::new(self.right(), last.center.y)),
                ],
            });
        }

        DiagramLayout {
            width: self.width,
            height,
            columns: self.columns,
            rows,
            nodes: placed,
            labels,
            connectors,
        }
    }
}

/// A polyline of axis-aligned legs with each inner corner rounded by a
/// quarter circle (as a cubic Bezier).
fn rounded(points: &[Point]) -> Vec<Segment> {
    let mut segments = Vec::with_capacity(points.len() * 2);
    let Some(first) = points.first() else {
        return segments;
    };
    segments.push(Segment::MoveTo(*first));
    for index in 1..points.len() {
        let corner = points[index];
        let Some(next) = points.get(index + 1) else {
            segments.push(Segment::LineTo(corner));
            break;
        };
        let previous = points[index - 1];
        let into = length(previous, corner);
        let out = length(corner, *next);
        let radius = CORNER.min(into / 2.0).min(out / 2.0);
        if radius <= 0.0 {
            segments.push(Segment::LineTo(corner));
            continue;
        }
        let entry = toward(corner, previous, radius);
        let exit = toward(corner, *next, radius);
        let pull = radius * (1.0 - KAPPA);
        segments.push(Segment::LineTo(entry));
        segments.push(Segment::CubicTo(
            toward(corner, previous, pull),
            toward(corner, *next, pull),
            exit,
        ));
    }
    segments
}

/// Length of an axis-aligned leg.
fn length(a: Point, b: Point) -> f32 {
    (a.x - b.x).abs() + (a.y - b.y).abs()
}

/// The point `distance` from `from` toward `to` along an axis-aligned leg.
fn toward(from: Point, to: Point, distance: f32) -> Point {
    let step = |a: f32, b: f32| {
        if b > a {
            a + distance
        } else if b < a {
            a - distance
        } else {
            a
        }
    };
    Point::new(step(from.x, to.x), step(from.y, to.y))
}

/// A number for SVG output: at most two decimals, no trailing zeros.
fn num(value: f32) -> String {
    let fixed = format!("{value:.2}");
    let trimmed = fixed.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn svg_path(segments: &[Segment]) -> String {
    let mut d = String::new();
    for segment in segments {
        if !d.is_empty() {
            d.push(' ');
        }
        let _ = match *segment {
            Segment::MoveTo(p) => write!(d, "M{} {}", num(p.x), num(p.y)),
            Segment::LineTo(p) => write!(d, "L{} {}", num(p.x), num(p.y)),
            Segment::CubicTo(a, b, p) => write!(
                d,
                "C{} {} {} {} {} {}",
                num(a.x),
                num(a.y),
                num(b.x),
                num(b.y),
                num(p.x),
                num(p.y)
            ),
        };
    }
    d
}

/// One centred `<text>`. `fit` pins the drawn width to the measured one, so a
/// fallback font with wider glyphs is squeezed instead of spilling out of its
/// cell.
fn svg_text(svg: &mut String, class: &str, text: &PlacedText, color: &str, fit: bool) {
    let weight = match text.face {
        Face::Bold => " font-weight=\"bold\"",
        Face::Italic => " font-style=\"italic\"",
        Face::Regular | Face::Mono => "",
    };
    let length = if fit {
        format!(
            " textLength=\"{}\" lengthAdjust=\"spacingAndGlyphs\"",
            num(text.width)
        )
    } else {
        String::new()
    };
    let _ = write!(
        svg,
        "<text class=\"{class}\" x=\"{x}\" y=\"{y}\" text-anchor=\"middle\" font-family=\"{family}\" font-size=\"{size}\"{weight} fill=\"{color}\"{length}>{body}</text>",
        x = num(text.baseline.x),
        y = num(text.baseline.y),
        family = text.face.css_family(),
        size = num(text.size),
        body = escape(&text.text),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTHS: [f32; 5] = [40.0, 120.0, 499.0, 640.0, 960.0];

    fn node(ttl: usize, operator: &str, address: Option<&str>) -> DiagramNode {
        DiagramNode {
            ttl: (ttl % 256) as u8,
            operator: operator.to_string(),
            address: address.map(str::to_string),
            state: match ttl % 3 {
                0 => NodeState::Replied,
                1 => NodeState::Silent,
                _ => NodeState::Blamed,
            },
        }
    }

    /// Short, long, wide-glyph and empty labels, IPv4 and IPv6 addresses.
    fn nodes(count: usize, variant: usize) -> Vec<DiagramNode> {
        (1..=count)
            .map(|ttl| match (ttl + variant) % 4 {
                0 => node(ttl, "AS1", Some("10.0.0.1")),
                1 => node(
                    ttl,
                    "AS64500 Example Transit Networks International Holdings",
                    Some("2001:db8:ffff:ffff:ffff:ffff:ffff:ffff"),
                ),
                2 => node(ttl, &"W".repeat(40), None),
                _ => node(ttl, "", Some("192.0.2.254")),
            })
            .collect()
    }

    fn assert_no_overlap(layout: &DiagramLayout, context: &str) {
        let canvas = Bounds {
            x: 0.0,
            y: 0.0,
            width: layout.width,
            height: layout.height,
        };
        let inside = |bounds: &Bounds| {
            bounds.x >= canvas.x
                && bounds.y >= canvas.y
                && bounds.right() <= canvas.right()
                && bounds.bottom() <= canvas.bottom()
        };
        let labels = layout.label_boxes();
        let circles: Vec<Bounds> = layout.nodes.iter().map(PlacedNode::bounds).collect();
        for (index, label) in labels.iter().enumerate() {
            assert!(inside(label), "{context}: label {index} leaves the canvas");
            for other in &labels[index + 1..] {
                assert!(!label.intersects(other), "{context}: labels overlap");
            }
            for circle in &circles {
                assert!(!label.intersects(circle), "{context}: label covers a node");
            }
            for connector in &layout.connectors {
                for piece in connector.piece_bounds() {
                    assert!(
                        !piece.inflate(CONNECTOR_WIDTH / 2.0).intersects(label),
                        "{context}: a {:?} connector crosses label {index}",
                        connector.kind
                    );
                }
            }
        }
        for (index, circle) in circles.iter().enumerate() {
            assert!(inside(circle), "{context}: node {index} leaves the canvas");
            for other in &circles[index + 1..] {
                assert!(!circle.intersects(other), "{context}: nodes overlap");
            }
        }
        for connector in &layout.connectors {
            for point in connector.hull_points() {
                assert!(
                    point.x >= 0.0
                        && point.x <= layout.width
                        && point.y >= 0.0
                        && point.y <= layout.height,
                    "{context}: connector leaves the canvas"
                );
            }
        }
    }

    #[test]
    fn labels_and_nodes_never_overlap_for_any_hop_count_or_width() {
        for width in WIDTHS {
            for count in 1..=64 {
                for variant in 0..4 {
                    let layout = PathDiagram::layout(&nodes(count, variant), width);
                    assert_no_overlap(&layout, &format!("{count} hops, width {width}"));
                    assert_eq!(layout.nodes.len(), count);
                    assert_eq!(layout.rows, count.div_ceil(layout.columns));
                    assert_eq!(
                        layout
                            .connectors
                            .iter()
                            .filter(|c| c.kind == ConnectorKind::Wrap)
                            .count(),
                        layout.rows - 1
                    );
                }
            }
        }
    }

    #[test]
    fn labels_fit_their_cell_and_are_truncated_with_an_ellipsis() {
        let layout = PathDiagram::layout(&nodes(8, 1), 499.0);
        let cell_room = layout.width / layout.columns as f32;
        for label in &layout.labels {
            assert!(label.bounds.width <= cell_room - 2.0 * LABEL_INSET);
            assert_eq!(
                label
                    .text
                    .face
                    .text_width(label.text.size, &label.text.text),
                label.bounds.width
            );
        }
        let long = layout
            .labels
            .iter()
            .find(|label| {
                label.kind == LabelKind::Operator && label.text.text.starts_with("AS64500")
            })
            .expect("long operator label");
        assert!(long.text.text.ends_with(super::super::metrics::ELLIPSIS));
        let short = layout
            .labels
            .iter()
            .find(|label| label.text.text == "AS1")
            .expect("short labels stay whole");
        assert_eq!(short.kind, LabelKind::Operator);
    }

    #[test]
    fn the_width_is_bounded_and_rows_wrap() {
        let layout = PathDiagram::layout(&nodes(30, 0), 640.0);
        assert_eq!(layout.width, 640.0);
        assert!(layout.rows <= 5, "30 hops took {} rows", layout.rows);
        let a4 = PathDiagram::layout(&nodes(30, 0), 499.0);
        assert!(a4.rows <= 6, "30 hops took {} rows", a4.rows);
        // Every node of a row shares one centre line.
        for node in &layout.nodes {
            let first = &layout.nodes[node.row * layout.columns];
            assert_eq!(node.center.y, first.center.y);
        }
    }

    #[test]
    fn layout_is_deterministic() {
        let input = nodes(37, 2);
        assert_eq!(
            PathDiagram::layout(&input, 499.0),
            PathDiagram::layout(&input, 499.0)
        );
        let palette = ReportPalette::GLASS;
        assert_eq!(
            PathDiagram::layout(&input, 499.0).to_svg(&palette),
            PathDiagram::layout(&input, 499.0).to_svg(&palette)
        );
    }

    #[test]
    fn an_empty_path_lays_out_an_empty_canvas() {
        let layout = PathDiagram::layout(&[], 499.0);
        assert!(layout.nodes.is_empty() && layout.labels.is_empty());
        assert_eq!(layout.rows, 0);
        assert!(layout.height > 0.0);
        assert!(layout.to_svg(&ReportPalette::GLASS).ends_with("</svg>"));
    }

    #[test]
    fn a_split_diagram_keeps_every_node_in_order_within_the_height() {
        let input = nodes(64, 3);
        let parts = PathDiagram::layout_parts(&input, 499.0, 200.0);
        assert!(parts.len() > 1);
        let ttls: Vec<u8> = parts
            .iter()
            .flat_map(|part| part.nodes.iter().map(|node| node.ttl))
            .collect();
        assert_eq!(ttls, input.iter().map(|node| node.ttl).collect::<Vec<_>>());
        for (index, part) in parts.iter().enumerate() {
            assert!(part.height <= 200.0, "part {index} is {} tall", part.height);
            assert_no_overlap(part, &format!("part {index}"));
            let has = |kind| part.connectors.iter().any(|c| c.kind == kind);
            assert_eq!(has(ConnectorKind::ContinuesIn), index > 0);
            assert_eq!(has(ConnectorKind::ContinuesOut), index + 1 < parts.len());
        }
        // A height below one row still places one row per part.
        let tiny = PathDiagram::layout_parts(&input, 499.0, 1.0);
        assert!(tiny.iter().all(|part| part.rows == 1));
        // A diagram that fits is not split.
        assert_eq!(
            PathDiagram::layout_parts(&input[..4], 499.0, 800.0).len(),
            1
        );
    }

    #[test]
    fn the_svg_is_static_escaped_and_marks_the_blamed_hop() {
        let mut input = nodes(3, 0);
        input[0].operator = "<script>alert(1)</script>".into();
        input[1].state = NodeState::Blamed;
        let palette = ReportPalette::GLASS;
        let svg = PathDiagram::layout(&input, 499.0).to_svg(&palette);
        assert!(!svg.contains("<script"));
        assert!(svg.contains("&lt;script&gt;"));
        assert!(svg.contains(&palette.danger.hex()));
        assert!(svg.contains("class=\"node blamed\""));
        assert_eq!(svg.matches("<circle").count(), 3);
        assert_eq!(svg.matches("class=\"link\"").count(), 2);
        assert!(svg.contains("<title>Path snapshot</title>"));
    }

    #[test]
    fn svg_numbers_have_fixed_precision() {
        assert_eq!(num(1.0), "1");
        assert_eq!(num(1.255), "1.25");
        assert_eq!(num(-0.001), "0");
        assert_eq!(num(12.5), "12.5");
        let svg = PathDiagram::layout(&nodes(20, 1), 499.0).to_svg(&ReportPalette::GLASS);
        let numbers = svg
            .split(|ch: char| !(ch.is_ascii_digit() || ch == '.'))
            .filter(|token| token.parse::<f32>().is_ok());
        for token in numbers {
            if let Some((_, decimals)) = token.split_once('.') {
                assert!(decimals.len() <= 2, "{token} has too many decimals");
            }
        }
    }

    #[test]
    fn a_hop_maps_to_a_node_without_repeating_its_address() {
        let named = ReportHop {
            ttl: 3,
            address: Some("192.0.2.1".into()),
            asn: Some(64500),
            as_name: Some("Example".into()),
            received: 1,
            ..ReportHop::default()
        };
        let node = DiagramNode::from(&named);
        assert_eq!(node.operator, "AS64500 Example");
        assert_eq!(node.address.as_deref(), Some("192.0.2.1"));
        assert_eq!(node.state, NodeState::Replied);
        let bare = ReportHop {
            address: Some("192.0.2.1".into()),
            received: 1,
            ..ReportHop::default()
        };
        assert_eq!(DiagramNode::from(&bare).address, None);
        let silent = DiagramNode::from(&ReportHop::default());
        assert_eq!(silent.operator, "no reply");
        assert_eq!(silent.state, NodeState::Silent);
    }
}
