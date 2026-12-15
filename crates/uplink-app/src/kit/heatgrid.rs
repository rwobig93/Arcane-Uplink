//! Per-core load grid: each cell is tinted success -> warning -> danger by its eased load.

use std::time::Instant;

use iced::alignment::Vertical;
use iced::mouse::Cursor;
use iced::widget::canvas::{self, Action, Event, Frame, Geometry, Path, Text};
use iced::widget::text::Alignment as TextAlign;
use iced::widget::Canvas;
use iced::{Color, Element, Length, Point, Rectangle, Renderer, Size, Theme};

use crate::kit::chart::{mix, EasedPoints, KeyedCache, CHART_DURATION, CHART_EASING};
use crate::motion::{Animate, Easing, FramePace, MotionClock, MotionDuration, PacedFrame};
use crate::theme::Palette;

/// Interpolates a 0-100 load across the palette's success, warning and danger colours.
pub fn heatmap_color(pct: f32, palette: &Palette) -> Color {
    let pct = if pct.is_finite() {
        pct.clamp(0.0, 100.0)
    } else {
        0.0
    };
    if pct < 50.0 {
        mix(palette.success, palette.warning, pct / 50.0)
    } else {
        mix(palette.warning, palette.danger, (pct - 50.0) / 50.0)
    }
}

/// Black or white, whichever reads better on `background` (BT.601 luma).
pub fn heatmap_text_color(background: Color) -> Color {
    let luma = 0.299 * background.r + 0.587 * background.g + 0.114 * background.b;
    if luma > 0.6 {
        Color::BLACK
    } else {
        Color::WHITE
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct FillKey {
    revision: u64,
    moving: Option<Instant>,
    palette: Palette,
    columns: usize,
}

/// Text only changes with the reading itself or a light/dark flip of its cell, so labels sit in
/// their own layer and are not reshaped on every eased frame.
#[derive(Debug, Clone, PartialEq)]
struct LabelKey {
    cells: Vec<(Option<i32>, Color)>,
    columns: usize,
}

/// Owned heat grid state: one eased load per cell, `None` for an unknown reading.
///
/// Cell colours ease; the percentage text shows the latest reading.
#[derive(Debug)]
pub struct HeatGridState {
    loads: EasedPoints,
    revision: u64,
    fills: KeyedCache<FillKey>,
    labels: KeyedCache<LabelKey>,
}

impl Default for HeatGridState {
    fn default() -> Self {
        Self::with_motion(CHART_DURATION, CHART_EASING)
    }
}

impl HeatGridState {
    /// A grid whose cells ease over `duration` with `easing`.
    pub fn with_motion(duration: MotionDuration, easing: Easing) -> Self {
        Self {
            loads: EasedPoints::new(duration, easing),
            revision: 0,
            fills: KeyedCache::default(),
            labels: KeyedCache::default(),
        }
    }
}

impl HeatGridState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.loads.len()
    }

    pub fn is_empty(&self) -> bool {
        self.loads.is_empty()
    }

    /// Eases each cell to its new load (0-100); new cells and cells returning from an unknown
    /// reading appear at their value.
    pub fn set(&mut self, loads: &[Option<f32>], clock: &MotionClock) {
        let loads: Vec<Option<f32>> = loads
            .iter()
            .map(|v| v.filter(|x| x.is_finite()).map(|x| x.clamp(0.0, 100.0)))
            .collect();
        let shown = self.loads.shown(clock);
        self.loads.rebuild(&shown, &loads, clock);
        self.revision += 1;
    }

    /// Eased load on screen.
    pub fn load(&self, index: usize, clock: &MotionClock) -> Option<f32> {
        self.loads.shown_at(index, clock)
    }

    pub fn view(&self, clock: &MotionClock, palette: &Palette) -> HeatGrid<'_> {
        HeatGrid {
            state: self,
            clock: *clock,
            palette: *palette,
            columns: 8,
            cell_height: 34.0,
            gap: 4.0,
            pace: None,
        }
    }
}

impl Animate for HeatGridState {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.loads.is_animating(clock)
    }
}

/// Canvas view of a [`HeatGridState`]; height follows the row count.
#[derive(Clone, Copy)]
pub struct HeatGrid<'a> {
    state: &'a HeatGridState,
    clock: MotionClock,
    palette: Palette,
    columns: usize,
    cell_height: f32,
    gap: f32,
    pace: Option<FramePace>,
}

impl HeatGrid<'_> {
    pub fn columns(mut self, columns: usize) -> Self {
        self.columns = columns.max(1);
        self
    }

    /// Eases by redrawing its own window at `pace` instead of waiting for app frames.
    pub fn paced(mut self, pace: Option<FramePace>) -> Self {
        self.pace = pace;
        self
    }

    pub fn cell_height(mut self, height: f32) -> Self {
        self.cell_height = height;
        self
    }

    fn rows(&self) -> usize {
        self.state.len().div_ceil(self.columns)
    }

    fn total_height(&self) -> f32 {
        let rows = self.rows() as f32;
        (rows * self.cell_height + (rows - 1.0).max(0.0) * self.gap).max(1.0)
    }

    /// Top-left corner and width of cell `i`.
    fn cell(&self, i: usize, width: f32) -> (Point, f32) {
        let cols = self.columns as f32;
        let cell_w = ((width - (cols - 1.0) * self.gap) / cols).max(1.0);
        let (row, col) = (i / self.columns, i % self.columns);
        let origin = Point::new(
            col as f32 * (cell_w + self.gap),
            row as f32 * (self.cell_height + self.gap),
        );
        (origin, cell_w)
    }

    fn background(&self, i: usize) -> Color {
        self.state
            .load(i, &self.clock)
            .map_or(self.palette.panel, |v| heatmap_color(v, &self.palette))
    }

    fn label_key(&self) -> LabelKey {
        let goals = self.state.loads.goals();
        let cells = goals
            .iter()
            .enumerate()
            .map(|(i, goal)| match goal {
                Some(v) => (
                    Some(v.round() as i32),
                    heatmap_text_color(self.background(i)),
                ),
                None => (None, self.palette.text_muted),
            })
            .collect();
        LabelKey {
            cells,
            columns: self.columns,
        }
    }

    fn paint_fills(&self, frame: &mut Frame) {
        let width = frame.width();
        for i in 0..self.state.len() {
            let (origin, cell_w) = self.cell(i, width);
            frame.fill(
                &Path::rounded_rectangle(origin, Size::new(cell_w, self.cell_height), 4.0.into()),
                self.background(i),
            );
        }
    }

    fn paint_labels(&self, frame: &mut Frame, key: &LabelKey) {
        let width = frame.width();
        let small = (self.cell_height * 0.3).clamp(8.0, 11.0);
        let large = (self.cell_height * 0.38).clamp(9.0, 14.0);
        for (i, (value, color)) in key.cells.iter().enumerate() {
            let (origin, cell_w) = self.cell(i, width);
            let mid_y = origin.y + self.cell_height / 2.0;
            frame.fill_text(Text {
                content: format!("C{i}"),
                position: Point::new(origin.x + 6.0, mid_y),
                color: *color,
                size: small.into(),
                align_y: Vertical::Center,
                ..Text::default()
            });
            frame.fill_text(Text {
                content: value.map_or_else(|| "-".to_owned(), |v| format!("{v}%")),
                position: Point::new(origin.x + cell_w - 6.0, mid_y),
                color: *color,
                size: large.into(),
                align_x: TextAlign::Right,
                align_y: Vertical::Center,
                ..Text::default()
            });
        }
    }
}

impl<M> canvas::Program<M> for HeatGrid<'_> {
    type State = PacedFrame;

    fn update(
        &self,
        state: &mut PacedFrame,
        event: &Event,
        _bounds: Rectangle,
        _cursor: Cursor,
    ) -> Option<Action<M>> {
        state.on_event(self.pace, event, &self.clock, |clock| {
            self.state.is_animating(clock)
        })
    }

    fn draw(
        &self,
        state: &PacedFrame,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<Geometry> {
        let grid = HeatGrid {
            clock: state.clock(&self.clock),
            ..*self
        };
        let fill_key = FillKey {
            revision: grid.state.revision,
            moving: grid
                .state
                .is_animating(&grid.clock)
                .then(|| grid.clock.now()),
            palette: grid.palette,
            columns: grid.columns,
        };
        let label_key = grid.label_key();
        let labels = label_key.clone();
        vec![
            grid.state
                .fills
                .draw(renderer, bounds.size(), fill_key, |f| grid.paint_fills(f)),
            grid.state
                .labels
                .draw(renderer, bounds.size(), label_key, |f| {
                    grid.paint_labels(f, &labels)
                }),
        ]
    }
}

impl<'a, M: 'a> From<HeatGrid<'a>> for Element<'a, M> {
    fn from(grid: HeatGrid<'a>) -> Self {
        let height = grid.total_height();
        Canvas::new(grid).width(Length::Fill).height(height).into()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn heatmap_color_spans_status_colours() {
        let p = Palette::default();
        let close = |a: Color, b: Color| {
            [(a.r, b.r), (a.g, b.g), (a.b, b.b)]
                .iter()
                .all(|(x, y)| (x - y).abs() < 1e-5)
        };
        assert_eq!(heatmap_color(0.0, &p), p.success);
        assert_eq!(heatmap_color(50.0, &p), p.warning);
        assert!(close(heatmap_color(100.0, &p), p.danger));
        assert_eq!(heatmap_color(-20.0, &p), p.success);
        assert!(close(heatmap_color(250.0, &p), p.danger));
        assert_eq!(heatmap_color(25.0, &p), mix(p.success, p.warning, 0.5));
    }

    #[test]
    fn text_color_contrasts() {
        assert_eq!(
            heatmap_text_color(Color::from_rgb(1.0, 1.0, 0.6)),
            Color::BLACK
        );
        assert_eq!(
            heatmap_text_color(Color::from_rgb(0.2, 0.1, 0.4)),
            Color::WHITE
        );
    }

    #[test]
    fn cells_ease_and_unknown_stays_unknown() {
        let t0 = Instant::now();
        let c0 = MotionClock::new(t0, false);
        let mut grid = HeatGridState::new();
        grid.set(&[Some(10.0), Some(20.0)], &c0);
        assert!(
            !grid.is_animating(&c0),
            "first reading appears at its value"
        );
        grid.set(&[Some(90.0), None, Some(40.0)], &c0);
        let mid = MotionClock::new(t0 + Duration::from_millis(100), false);
        let first = grid.load(0, &mid).unwrap();
        assert!(first > 10.0 && first < 90.0);
        assert_eq!(grid.load(1, &mid), None);
        assert_eq!(grid.load(2, &mid), Some(40.0));
        let end = MotionClock::new(t0 + CHART_DURATION.as_duration(), false);
        assert_eq!(grid.load(0, &end), Some(90.0));
        assert!(!grid.is_animating(&end));
    }
}
