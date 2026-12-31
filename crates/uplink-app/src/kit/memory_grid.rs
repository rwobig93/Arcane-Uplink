//! Memory allocation grid: rounded squares that each stand for an equal slice of total memory,
//! coloured by the category that uses it and faded towards the grid's edge.
//!
//! The number of squares adapts to the canvas. Squares are handed to the categories by the
//! largest-remainder method, so the counts always add up to the grid and each category is within
//! one square of its true share. Shares ease between readings, so squares sweep from one
//! category to the next.

use std::cell::RefCell;
use std::ops::Range;

use iced::mouse::{self, Cursor};
use iced::widget::canvas::{self, Action, Event, Frame, Geometry, Path, Stroke, Text};
use iced::widget::{container, row, space, text, Canvas, Row};
use iced::{Alignment, Color, Element, Length, Point, Rectangle, Renderer, Size, Theme};

use crate::format::units::format_size;
use crate::kit::chart::{ChartColors, EasedPoints, KeyedCache, CHART_DURATION, CHART_EASING};
use crate::kit::reserved_width::ReservedWidth;
use crate::motion::{Animate, FramePace, MotionClock, PacedFrame, ScrollGate};
use crate::theme::color::with_alpha;
use crate::theme::Palette;

/// The grid holds about this many squares, never outside [`MIN_CELLS`] and [`MAX_CELLS`] while
/// the canvas is large enough for them.
const TARGET_CELLS: f32 = 640.0;
pub const MIN_CELLS: usize = 256;
pub const MAX_CELLS: usize = 1024;
const MIN_PITCH: f32 = 4.0;
const MAX_PITCH: f32 = 48.0;
/// Squares from the edge over which the fade ramps up to full strength.
const FALLOFF_CELLS: f32 = 3.0;
/// Strength of the outermost squares; high enough that the faintest category still shows the
/// grid's full outline.
const EDGE_ALPHA: f32 = 0.7;
const TOOLTIP_TEXT: f32 = 12.0;
const TOOLTIP_LINE: f32 = 17.0;
const TOOLTIP_CHAR: f32 = 6.8;
const TOP_CONTRIBUTORS: usize = 3;
const LEGEND_GAP: f32 = 16.0;

/// One category of the grid.
#[derive(Debug, Clone)]
pub struct Slice {
    pub label: String,
    pub bytes: u64,
    /// Resolves the square colour against the live palette.
    pub color: fn(&Palette) -> Color,
    /// Processes behind the slice; `None` when it is not made of processes.
    pub processes: Option<u32>,
    /// Largest members, shown in the tooltip.
    pub top: Vec<(String, u64)>,
}

impl Slice {
    pub fn new(label: impl Into<String>, bytes: u64, color: fn(&Palette) -> Color) -> Self {
        Self {
            label: label.into(),
            bytes,
            color,
            processes: None,
            top: Vec::new(),
        }
    }

    pub fn processes(mut self, processes: Option<u32>) -> Self {
        self.processes = processes;
        self
    }

    pub fn top(mut self, top: Vec<(String, u64)>) -> Self {
        self.top = top;
        self
    }
}

/// Splits `n` squares over `weights` by the largest-remainder method. Equal remainders go to
/// the earlier slice, so the result is stable. Weights that are negative or not finite count as
/// nothing; with no weight at all every count is zero.
pub fn allocate_cells(weights: &[f64], n: usize) -> Vec<usize> {
    let clean: Vec<f64> = weights
        .iter()
        .map(|w| if w.is_finite() && *w > 0.0 { *w } else { 0.0 })
        .collect();
    let sum: f64 = clean.iter().sum();
    if sum <= 0.0 {
        return vec![0; weights.len()];
    }
    let quotas: Vec<f64> = clean.iter().map(|w| w / sum * n as f64).collect();
    let mut counts: Vec<usize> = quotas.iter().map(|q| q.floor() as usize).collect();
    let mut leftover = n.saturating_sub(counts.iter().sum());
    let mut order: Vec<usize> = (0..quotas.len()).filter(|&i| clean[i] > 0.0).collect();
    order.sort_by(|&a, &b| {
        let (ra, rb) = (quotas[a].fract(), quotas[b].fract());
        rb.total_cmp(&ra).then(a.cmp(&b))
    });
    for &i in order.iter().cycle().take(order.len() * 2) {
        if leftover == 0 {
            break;
        }
        counts[i] += 1;
        leftover -= 1;
    }
    counts
}

/// Index of the slice owning square `cell`, given each slice's square count in order.
pub fn slice_of_cell(counts: &[usize], cell: usize) -> Option<usize> {
    let mut end = 0;
    counts.iter().position(|count| {
        end += count;
        cell < end
    })
}

/// How the squares sit in a canvas: row-major, centred, square pitch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    cols: usize,
    rows: usize,
    pitch: f32,
    origin: Point,
}

impl Layout {
    /// The grid for a canvas of `size`.
    pub fn fit(size: Size) -> Self {
        let (width, height) = (size.width.max(1.0), size.height.max(1.0));
        let count =
            |pitch: f32| ((width / pitch) as usize).max(1) * ((height / pitch) as usize).max(1);
        let mut pitch = (width * height / TARGET_CELLS)
            .sqrt()
            .clamp(MIN_PITCH, MAX_PITCH);
        for _ in 0..64 {
            let n = count(pitch);
            if n > MAX_CELLS && pitch < MAX_PITCH {
                pitch = (pitch * 1.04).min(MAX_PITCH);
            } else if n < MIN_CELLS && pitch > MIN_PITCH {
                pitch = (pitch / 1.04).max(MIN_PITCH);
            } else {
                break;
            }
        }
        let cols = ((width / pitch) as usize).max(1);
        let rows = ((height / pitch) as usize).max(1);
        Self {
            cols,
            rows,
            pitch,
            origin: Point::new(
                (width - cols as f32 * pitch) / 2.0,
                (height - rows as f32 * pitch) / 2.0,
            ),
        }
    }

    pub fn len(&self) -> usize {
        self.cols * self.rows
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn columns(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    /// The squares of `row`.
    fn row_cells(&self, row: usize) -> Range<usize> {
        row * self.cols..(row + 1) * self.cols
    }

    /// The band `row` takes across a canvas `width` wide.
    fn row_bounds(&self, row: usize, width: f32) -> Rectangle {
        Rectangle::new(
            Point::new(0.0, self.origin.y + row as f32 * self.pitch),
            Size::new(width, self.pitch),
        )
    }

    /// The square drawn for `cell`, inset from its slot by the gap.
    pub fn cell_rect(&self, cell: usize) -> Rectangle {
        let gap = (self.pitch * 0.12).max(1.0);
        let (col, row) = (cell % self.cols, cell / self.cols);
        Rectangle::new(
            Point::new(
                self.origin.x + col as f32 * self.pitch + gap / 2.0,
                self.origin.y + row as f32 * self.pitch + gap / 2.0,
            ),
            Size::new(self.pitch - gap, self.pitch - gap),
        )
    }

    /// The square whose slot holds `point`.
    pub fn cell_at(&self, point: Point) -> Option<usize> {
        let x = (point.x - self.origin.x) / self.pitch;
        let y = (point.y - self.origin.y) / self.pitch;
        if x < 0.0 || y < 0.0 {
            return None;
        }
        let (col, row) = (x as usize, y as usize);
        (col < self.cols && row < self.rows).then_some(row * self.cols + col)
    }

    /// Strength of `cell`, 1 in the middle of the grid and [`EDGE_ALPHA`] on its border.
    pub fn falloff(&self, cell: usize) -> f32 {
        let (col, row) = (cell % self.cols, cell / self.cols);
        let depth = col
            .min(self.cols - 1 - col)
            .min(row.min(self.rows - 1 - row)) as f32;
        let deepest = (self.cols.min(self.rows) - 1) as f32 / 2.0;
        let reach = FALLOFF_CELLS.min(deepest).max(1.0);
        let t = (depth / reach).min(1.0);
        EDGE_ALPHA + (1.0 - EDGE_ALPHA) * t * t * (3.0 - 2.0 * t)
    }
}

/// What each legend entry shows after the name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegendOptions {
    /// Share of the grid's total.
    pub percent: bool,
    /// Size of the slice.
    pub value: bool,
}

impl Default for LegendOptions {
    fn default() -> Self {
        Self {
            percent: false,
            value: true,
        }
    }
}

/// Percentage of `total` that the slice takes; 0 when there is no total.
fn share_percent(slice: &Slice, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        slice.bytes as f64 / total as f64 * 100.0
    }
}

/// One legend entry: the name, then the size and the share as chosen. Shares are rounded one by
/// one, so they need not add up to 100.
pub fn legend_text(slice: &Slice, total: u64, options: LegendOptions) -> String {
    let size = options.value.then(|| format_size(Some(slice.bytes)));
    let share = options
        .percent
        .then(|| format!("{:.1}%", share_percent(slice, total)));
    legend_line(&slice.label, size.as_deref(), share.as_deref())
}

/// Texts at least as wide as any [`legend_text`] can be for this name. The longest size is just
/// under the next unit (1023.9 MiB) and the longest share 100.0%; each digit in turn fills the
/// free places, because the font's digits differ in width.
fn widest_legend_texts(slice: &Slice, options: LegendOptions) -> Vec<String> {
    if !options.value && !options.percent {
        return Vec::new();
    }
    ('0'..='9')
        .map(|digit| {
            let size = format!("10{digit}{digit}.{digit} MiB");
            legend_line(
                &slice.label,
                options.value.then_some(size.as_str()),
                options.percent.then_some("100.0%"),
            )
        })
        .collect()
}

fn legend_line(label: &str, size: Option<&str>, share: Option<&str>) -> String {
    let mut line = label.to_owned();
    for part in [size, share].into_iter().flatten() {
        line.push_str("  ");
        line.push_str(part);
    }
    line
}

/// The tooltip text for a slice: name, size and share, process count and the largest members.
pub fn tooltip_lines(slice: &Slice, total: u64) -> Vec<String> {
    let share = share_percent(slice, total);
    let mut lines = vec![
        slice.label.clone(),
        format!("{} ({share:.1}% of total)", format_size(Some(slice.bytes))),
    ];
    if let Some(processes) = slice.processes {
        lines.push(format!("Processes: {processes}"));
    }
    if !slice.top.is_empty() {
        lines.push("Top:".to_owned());
        for (name, bytes) in slice.top.iter().take(TOP_CONTRIBUTORS) {
            lines.push(format!("  {name}  {}", format_size(Some(*bytes))));
        }
    }
    lines
}

/// The empty square drawn under every category.
pub(crate) fn well_color(palette: &Palette) -> Color {
    with_alpha(palette.text_muted, 0.14)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct WellKey {
    size: Size,
    palette: Palette,
}

/// A number of neighbouring squares and the colour they share.
type Run = (usize, Color);

/// What one row of squares shows. It holds neither the reading nor the time, so a row whose
/// squares keep their colours is not painted again.
#[derive(Debug, Clone, PartialEq)]
struct RowKey {
    size: Size,
    runs: Vec<Run>,
}

/// Owned grid state: the categories and their eased shares of memory.
#[derive(Debug)]
pub struct MemoryGridState {
    slices: Vec<Slice>,
    total: u64,
    shares: EasedPoints,
    wells: KeyedCache<WellKey>,
    rows: RefCell<Vec<KeyedCache<RowKey>>>,
}

impl Default for MemoryGridState {
    fn default() -> Self {
        Self {
            slices: Vec::new(),
            total: 0,
            shares: EasedPoints::new(CHART_DURATION, CHART_EASING),
            wells: KeyedCache::default(),
            rows: RefCell::default(),
        }
    }
}

impl MemoryGridState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.slices.is_empty()
    }

    /// Eases the grid to `slices`; the first reading appears as it is and reduced motion snaps.
    pub fn set(&mut self, slices: Vec<Slice>, total: u64, clock: &MotionClock) {
        let goals: Vec<Option<f32>> = slices
            .iter()
            .map(|slice| {
                let share = if total == 0 {
                    0.0
                } else {
                    slice.bytes as f64 / total as f64
                };
                Some(share as f32)
            })
            .collect();
        let shown = self.shares.shown(clock);
        self.shares.rebuild(&shown, &goals, clock);
        self.slices = slices;
        self.total = total;
    }

    /// Squares per slice on screen when the grid holds `n`.
    pub fn counts(&self, n: usize, clock: &MotionClock) -> Vec<usize> {
        Self::counts_of(&self.shares.shown(clock), n)
    }

    /// Squares per slice once the shares have settled.
    fn settled_counts(&self, n: usize) -> Vec<usize> {
        Self::counts_of(&self.shares.goals(), n)
    }

    fn counts_of(shares: &[Option<f32>], n: usize) -> Vec<usize> {
        let weights: Vec<f64> = shares
            .iter()
            .map(|share| f64::from(share.unwrap_or(0.0)))
            .collect();
        allocate_cells(&weights, n)
    }

    /// Whether a square of a grid of `n` still has to change colour. Shares keep easing long
    /// after the last square they are worth has changed.
    fn squares_move(&self, n: usize, clock: &MotionClock) -> bool {
        self.is_animating(clock) && self.counts(n, clock) != self.settled_counts(n)
    }

    /// Swatch, name and size of every slice, wrapped over as many lines as the width needs.
    pub fn legend<'a, M: 'a>(&'a self, palette: &Palette) -> Element<'a, M> {
        self.legend_with(palette, LegendOptions::default())
    }

    /// [`Self::legend`] with a choice of what follows each name.
    pub fn legend_with<'a, M: 'a>(
        &'a self,
        palette: &Palette,
        options: LegendOptions,
    ) -> Element<'a, M> {
        self.legend_spaced(palette, options, LEGEND_GAP, LEGEND_GAP)
    }

    /// [`Self::legend_with`] with the gap between entries and between lines, for containers too
    /// small for the roomy default. Entries keep one width whatever the reading, so the legend
    /// never rewraps and moves the grid when values change.
    pub fn legend_spaced<'a, M: 'a>(
        &'a self,
        palette: &Palette,
        options: LegendOptions,
        entry_gap: f32,
        line_gap: f32,
    ) -> Element<'a, M> {
        let palette = *palette;
        Row::with_children(self.slices.iter().map(|slice| {
            let swatch = container(space().width(10).height(10))
                .style(palette.fill((slice.color)(&palette), 2.0));
            let line = |content| text(content).size(12).color(palette.text_secondary);
            let label = ReservedWidth::new(
                line(legend_text(slice, self.total, options)),
                widest_legend_texts(slice, options).into_iter().map(line),
            );
            row![swatch, label]
                .spacing(6)
                .align_y(Alignment::Center)
                .into()
        }))
        .spacing(entry_gap)
        .wrap()
        .vertical_spacing(line_gap)
        .into()
    }

    pub fn view(&self, clock: &MotionClock, palette: &Palette) -> MemoryGrid<'_> {
        MemoryGrid {
            state: self,
            clock: *clock,
            palette: *palette,
            pace: None,
            height: Length::Fixed(150.0),
            hover_tooltip: true,
        }
    }
}

impl Animate for MemoryGridState {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.shares.is_animating(clock)
    }
}

/// Canvas view of a [`MemoryGridState`].
#[derive(Clone, Copy)]
pub struct MemoryGrid<'a> {
    state: &'a MemoryGridState,
    clock: MotionClock,
    palette: Palette,
    pace: Option<FramePace>,
    height: Length,
    hover_tooltip: bool,
}

/// Canvas state: the redraw being drawn and where the cursor is over the grid.
#[derive(Debug, Default)]
pub struct GridPointer {
    frame: PacedFrame,
    hover: Option<Point>,
}

impl MemoryGrid<'_> {
    /// Eases by redrawing its own window at `pace` instead of waiting for app frames.
    pub fn paced(mut self, pace: Option<FramePace>) -> Self {
        self.pace = pace;
        self
    }

    /// A fixed height, or [`Length::Fill`] to take what the container leaves.
    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.height = height.into();
        self
    }

    /// Off for containers too small to hold the tooltip, which is drawn inside the canvas.
    pub fn hover_tooltip(mut self, hover_tooltip: bool) -> Self {
        self.hover_tooltip = hover_tooltip;
        self
    }

    /// Whether the window needs another redraw: squares are moving and motion is allowed.
    fn wants_redraw(&self, clock: &MotionClock, gate: ScrollGate, size: Size) -> bool {
        self.pace.is_some_and(|pace| {
            pace.scroll_allowed(gate, clock.reduced())
                && self.state.squares_move(Layout::fit(size).len(), clock)
        })
    }

    fn paint_wells(&self, frame: &mut Frame, layout: &Layout) {
        let well = well_color(&self.palette);
        for cell in 0..layout.len() {
            let rect = layout.cell_rect(cell);
            frame.fill(
                &Path::rounded_rectangle(rect.position(), rect.size(), (rect.width * 0.25).into()),
                with_alpha(well, well.a * layout.falloff(cell)),
            );
        }
    }

    /// The colours of `cells`, in runs, when the slices take `counts` squares.
    fn runs(&self, counts: &[usize], cells: Range<usize>) -> Vec<Run> {
        let mut start = 0;
        counts
            .iter()
            .zip(&self.state.slices)
            .filter_map(|(&count, slice)| {
                let end = start + count;
                let inside = end.min(cells.end).saturating_sub(start.max(cells.start));
                start = end;
                (inside > 0).then(|| (inside, (slice.color)(&self.palette)))
            })
            .collect()
    }

    fn paint_runs(frame: &mut Frame, layout: &Layout, first: usize, runs: &[Run]) {
        #[cfg(test)]
        tests::ROW_PAINTS.with(|paints| paints.set(paints.get() + 1));
        let colors = runs
            .iter()
            .flat_map(|&(count, color)| std::iter::repeat_n(color, count));
        for (cell, color) in (first..).zip(colors) {
            let rect = layout.cell_rect(cell);
            frame.fill(
                &Path::rounded_rectangle(rect.position(), rect.size(), (rect.width * 0.25).into()),
                with_alpha(color, color.a * layout.falloff(cell)),
            );
        }
    }

    fn paint_tooltip(
        &self,
        renderer: &Renderer,
        size: Size,
        layout: &Layout,
        counts: &[usize],
        cursor: Point,
    ) -> Option<Geometry> {
        let cell = layout.cell_at(cursor)?;
        let slice = self.state.slices.get(slice_of_cell(counts, cell)?)?;
        let colors = ChartColors::from_palette(&self.palette);
        let mut frame = Frame::new(renderer, size);

        let rect = layout.cell_rect(cell);
        frame.stroke(
            &Path::rounded_rectangle(rect.position(), rect.size(), (rect.width * 0.25).into()),
            Stroke::default()
                .with_color(colors.tooltip_text)
                .with_width(1.5),
        );

        let lines = tooltip_lines(slice, self.state.total);
        let widest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
        let box_size = Size::new(
            widest as f32 * TOOLTIP_CHAR + 18.0,
            lines.len() as f32 * TOOLTIP_LINE + 10.0,
        );
        let area = Rectangle::new(Point::ORIGIN, size);
        let origin = crate::kit::chart::tooltip_origin(cursor, box_size, area);
        let panel = Path::rounded_rectangle(origin, box_size, 6.0.into());
        frame.fill(&panel, colors.tooltip_background);
        frame.stroke(
            &panel,
            Stroke::default()
                .with_color(colors.tooltip_border)
                .with_width(1.0),
        );
        for (row, content) in lines.into_iter().enumerate() {
            frame.fill_text(Text {
                content,
                position: Point::new(origin.x + 9.0, origin.y + 5.0 + row as f32 * TOOLTIP_LINE),
                color: if row == 0 {
                    (slice.color)(&self.palette)
                } else {
                    colors.tooltip_text
                },
                size: TOOLTIP_TEXT.into(),
                ..Text::default()
            });
        }
        Some(frame.into_geometry())
    }
}

impl<M> canvas::Program<M> for MemoryGrid<'_> {
    type State = GridPointer;

    fn update(
        &self,
        pointer: &mut GridPointer,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<Action<M>> {
        match event {
            Event::Mouse(mouse::Event::CursorMoved { .. }) if self.hover_tooltip => {
                let at = cursor.position_in(bounds);
                if at == pointer.hover {
                    return None;
                }
                pointer.hover = at;
                Some(Action::request_redraw())
            }
            Event::Mouse(mouse::Event::CursorLeft) => {
                pointer.hover.take().map(|_| Action::request_redraw())
            }
            _ => {
                let gate = ScrollGate::current();
                pointer
                    .frame
                    .on_event(self.pace, event, &self.clock, |clock| {
                        self.wants_redraw(clock, gate, bounds.size())
                    })
            }
        }
    }

    fn draw(
        &self,
        pointer: &GridPointer,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<Geometry> {
        let clock = pointer.frame.clock(&self.clock);
        let size = bounds.size();
        let layout = Layout::fit(size);
        let counts = self.state.counts(layout.len(), &clock);
        let wells_key = WellKey {
            size,
            palette: self.palette,
        };
        let mut layers = Vec::with_capacity(layout.rows() + 2);
        layers.push(
            self.state
                .wells
                .draw(renderer, size, wells_key, |f| self.paint_wells(f, &layout)),
        );
        let mut rows = self.state.rows.borrow_mut();
        rows.resize_with(layout.rows(), KeyedCache::default);
        layers.extend(rows.iter().enumerate().map(|(row, cache)| {
            let cells = layout.row_cells(row);
            let key = RowKey {
                size,
                runs: self.runs(&counts, cells.clone()),
            };
            cache.draw_in(renderer, layout.row_bounds(row, size.width), key, |f| {
                Self::paint_runs(f, &layout, cells.start, &self.runs(&counts, cells));
            })
        }));
        if let Some(cursor) = pointer.hover.filter(|_| self.hover_tooltip) {
            layers.extend(self.paint_tooltip(renderer, size, &layout, &counts, cursor));
        }
        layers
    }
}

impl<'a, M: 'a> From<MemoryGrid<'a>> for Element<'a, M> {
    fn from(grid: MemoryGrid<'a>) -> Self {
        let height = grid.height;
        Canvas::new(grid).width(Length::Fill).height(height).into()
    }
}

/// Readings of a 32 GiB machine that cross every change of legend text length: MiB to GiB,
/// 9.9% to 10.0% and 99.9% to 100.0%, with narrow and wide digits.
#[cfg(test)]
pub(crate) fn test_readings(slices: &[Slice]) -> Vec<(Vec<Slice>, u64)> {
    const MIB: u64 = 1 << 20;
    const TOTAL: u64 = 32 << 30;
    let values = [
        0,
        999 * MIB,
        10_239 * MIB / 10,
        1024 * MIB,
        TOTAL * 99 / 1000,
        TOTAL / 10,
        11_377 * MIB / 10,
        4_549 * MIB,
        TOTAL * 999 / 1000,
        TOTAL,
    ];
    (0..values.len())
        .map(|shift| {
            let mut reading = slices.to_vec();
            for (index, slice) in reading.iter_mut().enumerate() {
                slice.bytes = values[(shift + index) % values.len()];
            }
            (reading, TOTAL)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    use iced::advanced::graphics::geometry::Renderer as _;
    use iced::advanced::renderer::{Headless, Renderer as _};

    use uplink_proto::resources::{allocate, MemoryBreakdown, MemoryCategory, ProcessMemory};

    use super::*;
    use crate::kit::modal::test_layout::Layouter;

    fn red(_: &Palette) -> Color {
        Color::from_rgb(1.0, 0.0, 0.0)
    }

    fn slice(label: &str, bytes: u64) -> Slice {
        Slice::new(label, bytes, red)
    }

    fn clock_at(t0: Instant, millis: u64, reduced: bool) -> MotionClock {
        MotionClock::new(t0 + Duration::from_millis(millis), reduced)
    }

    #[test]
    fn counts_add_up_to_the_grid() {
        for n in [1, 7, 256, 640, 1024] {
            for weights in [
                vec![1.0, 1.0, 1.0],
                vec![0.5, 0.3, 0.2],
                vec![0.001, 0.4995, 0.4995],
                vec![0.0, 1.0],
            ] {
                let counts = allocate_cells(&weights, n);
                assert_eq!(counts.iter().sum::<usize>(), n, "{weights:?} over {n}");
            }
        }
        assert_eq!(allocate_cells(&[0.0, 0.0], 10), vec![0, 0]);
        assert_eq!(allocate_cells(&[f64::NAN, -1.0, 2.0], 4), vec![0, 0, 4]);
    }

    #[test]
    fn a_slice_under_one_cell_gets_a_cell_only_with_the_largest_remainder() {
        assert_eq!(
            allocate_cells(&[0.06, 0.94], 10),
            vec![1, 9],
            "0.6 of a cell"
        );
        assert_eq!(
            allocate_cells(&[0.04, 0.96], 10),
            vec![0, 10],
            "0.4 of a cell"
        );
        assert_eq!(
            allocate_cells(&[1.0, 1.0, 1.0], 10),
            vec![4, 3, 3],
            "ties go to the earlier slice"
        );
    }

    #[test]
    fn counts_stay_within_one_cell_of_the_share_for_the_allocation_formula() {
        let breakdown = MemoryBreakdown {
            total: 17_179_869_184,
            free: Some(3_221_225_472),
            cache_standby: Some(4_831_838_208),
            kernel_paged: Some(402_653_184),
            kernel_nonpaged: Some(251_658_240),
            ..MemoryBreakdown::default()
        };
        let allocation = allocate(
            &breakdown,
            ProcessMemory {
                apps: 5_000_000_000,
                services: 600_000_000,
                system: 900_000_000,
                kernel: 700_000_000,
            },
        );
        let bytes = allocation.categories().map(|(_, bytes)| bytes);
        assert_eq!(bytes.iter().sum::<u64>(), breakdown.total);
        let weights: Vec<f64> = bytes.iter().map(|&b| b as f64).collect();
        for n in [256, 333, 640, 1000, 1024] {
            let counts = allocate_cells(&weights, n);
            assert_eq!(counts.iter().sum::<usize>(), n);
            for (count, byte) in counts.iter().zip(bytes) {
                let quota = byte as f64 / breakdown.total as f64 * n as f64;
                assert!(
                    (*count as f64 - quota).abs() < 1.0,
                    "{count} cells for a quota of {quota} of {n}"
                );
            }
        }
        assert_eq!(allocation.get(MemoryCategory::Free), 3_221_225_472);
    }

    #[test]
    fn the_grid_adapts_to_the_canvas_within_the_cell_range() {
        for (w, h) in [
            (400.0, 150.0),
            (900.0, 150.0),
            (1600.0, 220.0),
            (1200.0, 400.0),
        ] {
            let layout = Layout::fit(Size::new(w, h));
            assert!(
                (MIN_CELLS..=MAX_CELLS).contains(&layout.len()),
                "{} cells in {w}x{h}",
                layout.len()
            );
            let last = layout.cell_rect(layout.len() - 1);
            assert!(last.x + last.width <= w && last.y + last.height <= h);
        }
    }

    #[test]
    fn falloff_is_full_in_the_middle_and_weaker_at_the_edge() {
        let layout = Layout::fit(Size::new(900.0, 150.0));
        let (cols, rows) = (layout.columns(), layout.rows());
        let centre = (rows / 2) * cols + cols / 2;
        assert_eq!(layout.falloff(centre), 1.0);
        assert_eq!(layout.falloff(0), EDGE_ALPHA);
        assert_eq!(layout.falloff(cols * rows - 1), EDGE_ALPHA);
        let along: Vec<f32> = (0..4)
            .map(|d| layout.falloff((rows / 2) * cols + d))
            .collect();
        assert!(along.windows(2).all(|pair| pair[0] < pair[1]), "{along:?}");
        assert!(layout.falloff(1) < layout.falloff(centre));
    }

    #[test]
    fn a_point_maps_to_the_cell_under_it() {
        let layout = Layout::fit(Size::new(900.0, 150.0));
        for cell in [0, 1, layout.columns(), layout.len() / 2, layout.len() - 1] {
            assert_eq!(layout.cell_at(layout.cell_rect(cell).center()), Some(cell));
        }
        assert_eq!(layout.cell_at(Point::new(-1.0, 5.0)), None);
        assert_eq!(layout.cell_at(Point::new(5.0, -1.0)), None);
        assert_eq!(layout.cell_at(Point::new(5000.0, 5.0)), None);
        assert_eq!(layout.cell_at(Point::new(5.0, 5000.0)), None);
    }

    #[test]
    fn a_cell_belongs_to_the_slice_whose_run_covers_it() {
        let counts = [3, 0, 2, 5];
        let owners: Vec<_> = (0..10).map(|cell| slice_of_cell(&counts, cell)).collect();
        assert_eq!(owners, [0, 0, 0, 2, 2, 3, 3, 3, 3, 3].map(Some).to_vec());
        assert_eq!(slice_of_cell(&counts, 10), None);
    }

    #[test]
    fn reduced_motion_shows_the_target_after_one_update() {
        let t0 = Instant::now();
        let clock = clock_at(t0, 0, true);
        let mut grid = MemoryGridState::new();
        grid.set(vec![slice("a", 75), slice("b", 25)], 100, &clock);
        assert_eq!(grid.counts(100, &clock), vec![75, 25]);
        grid.set(vec![slice("a", 20), slice("b", 80)], 100, &clock);
        assert_eq!(grid.counts(100, &clock), vec![20, 80]);
        assert!(!grid.is_animating(&clock));
    }

    #[test]
    fn counts_sweep_between_readings_and_settle() {
        let t0 = Instant::now();
        let start = clock_at(t0, 0, false);
        let mut grid = MemoryGridState::new();
        grid.set(vec![slice("a", 75), slice("b", 25)], 100, &start);
        assert!(
            !grid.is_animating(&start),
            "the first reading appears as it is"
        );
        assert_eq!(grid.counts(100, &start), vec![75, 25]);

        grid.set(vec![slice("a", 20), slice("b", 80)], 100, &start);
        assert!(grid.is_animating(&start));
        let mid = clock_at(t0, 150, false);
        let counts = grid.counts(100, &mid);
        assert!(counts[0] < 75 && counts[0] > 20, "{counts:?}");
        assert_eq!(counts.iter().sum::<usize>(), 100);

        let end = MotionClock::new(t0 + CHART_DURATION.as_duration(), false);
        assert_eq!(grid.counts(100, &end), vec![20, 80]);
        assert!(
            !grid.is_animating(&end),
            "no frames once the easing settles"
        );
    }

    #[test]
    fn the_grid_asks_for_frames_only_while_moving_and_allowed() {
        let t0 = Instant::now();
        let start = clock_at(t0, 0, false);
        let mut state = MemoryGridState::new();
        state.set(vec![slice("a", 75), slice("b", 25)], 100, &start);
        state.set(vec![slice("a", 20), slice("b", 80)], 100, &start);
        let open = ScrollGate {
            main_shown: true,
            focused: true,
            effects_off: false,
            smooth_scroll: true,
        };
        let palette = Palette::default();
        let paced = state
            .view(&start, &palette)
            .paced(Some(FramePace::for_chart()));
        let size = Size::new(420.0, 170.0);
        assert!(paced.wants_redraw(&start, open, size));
        assert!(!paced.wants_redraw(
            &start,
            ScrollGate {
                focused: false,
                ..open
            },
            size
        ));
        assert!(!paced.wants_redraw(
            &start,
            ScrollGate {
                effects_off: true,
                ..open
            },
            size
        ));
        let settled = MotionClock::new(t0 + CHART_DURATION.as_duration(), false);
        assert!(!paced.wants_redraw(&settled, open, size));
        assert!(
            !state
                .view(&start, &palette)
                .wants_redraw(&start, open, size),
            "unpaced"
        );
    }

    #[test]
    fn a_change_too_small_to_move_a_square_asks_for_no_frames() {
        let start = clock_at(Instant::now(), 0, false);
        let mut state = MemoryGridState::new();
        state.set(vec![slice("a", 5000), slice("b", 5000)], 10_000, &start);
        state.set(vec![slice("a", 5002), slice("b", 4998)], 10_000, &start);
        assert!(state.is_animating(&start));
        assert!(!state.squares_move(640, &start));
        state.set(vec![slice("a", 5100), slice("b", 4900)], 10_000, &start);
        assert!(state.squares_move(640, &start));
    }

    thread_local! {
        pub(super) static ROW_PAINTS: Cell<usize> = const { Cell::new(0) };
    }

    const CANVAS: Size = Size::new(420.0, 170.0);

    fn muted(palette: &Palette) -> Color {
        palette.text_muted
    }

    fn accent(palette: &Palette) -> Color {
        palette.accent
    }

    fn reading(parts: &[u64]) -> (Vec<Slice>, u64) {
        let colors: [fn(&Palette) -> Color; 3] = [red, accent, muted];
        let slices = parts
            .iter()
            .zip(colors)
            .map(|(&bytes, color)| Slice::new("s", bytes, color))
            .collect();
        (slices, parts.iter().sum())
    }

    /// The pixels of the grid as `state` draws it on a canvas of `size`.
    fn picture(
        renderer: &mut Renderer,
        state: &MemoryGridState,
        palette: &Palette,
        size: Size,
        scale: f32,
    ) -> Vec<u8> {
        let clock = clock_at(Instant::now(), 0, true);
        let layers = canvas::Program::<()>::draw(
            &state.view(&clock, palette),
            &GridPointer::default(),
            renderer,
            &Theme::Dark,
            Rectangle::new(Point::ORIGIN, size),
            Cursor::Unavailable,
        );
        renderer.reset(Rectangle::with_size(size));
        for layer in layers {
            renderer.draw_geometry(layer);
        }
        let pixels = |length: f32| (length * scale).ceil() as u32;
        renderer.screenshot(
            iced::Size::new(pixels(size.width), pixels(size.height)),
            scale,
            Color::BLACK,
        )
    }

    #[test]
    fn cached_rows_never_show_what_is_no_longer_there() {
        let mut renderer = Layouter::new().0;
        let clock = clock_at(Instant::now(), 0, true);
        let dark = Palette::default();
        let recoloured = Palette {
            accent: dark.accent2,
            text_muted: dark.success,
            ..dark
        };
        let large = Size::new(900.0, 300.0);
        let small = Size::new(200.0, 60.0);
        let steps: [(&[u64], &Palette, Size, f32); 10] = [
            (&[50, 30, 20], &dark, CANVAS, 1.0),
            (&[20, 30, 50], &dark, CANVAS, 1.0),
            (&[20, 30, 50], &dark, large, 1.0),
            (&[20, 30, 50], &dark, small, 1.0),
            (&[20, 30, 50], &dark, CANVAS, 1.0),
            (&[20, 30, 50], &dark, CANVAS, 1.5),
            (&[20, 30, 50], &recoloured, CANVAS, 1.0),
            (&[60, 40], &recoloured, CANVAS, 1.0),
            (&[0, 0], &recoloured, CANVAS, 1.0),
            (&[50, 30, 20], &dark, CANVAS, 1.0),
        ];
        let mut before = Vec::new();
        let mut kept = MemoryGridState::new();
        for (step, (parts, palette, size, scale)) in steps.into_iter().enumerate() {
            let (slices, total) = reading(parts);
            kept.set(slices.clone(), total, &clock);
            let mut fresh = MemoryGridState::new();
            fresh.set(slices, total, &clock);
            let shown = picture(&mut renderer, &kept, palette, size, scale);
            let wanted = picture(&mut renderer, &fresh, palette, size, scale);
            assert!(shown == wanted, "stale squares at step {step}");
            assert!(
                step != 1 || shown != before,
                "the pictures tell readings apart"
            );
            before = shown;
            assert_eq!(kept.rows.borrow().len(), Layout::fit(size).rows());
        }
    }

    #[test]
    fn a_reading_repaints_only_the_rows_whose_squares_change() {
        let mut renderer = Layouter::new().0;
        let clock = clock_at(Instant::now(), 0, true);
        let palette = Palette::default();
        let cells = Layout::fit(CANVAS).len() as u64;
        let rows = Layout::fit(CANVAS).rows();
        let mut state = MemoryGridState::new();
        let mut painted = |first: u64| {
            let (slices, total) = reading(&[first, cells - first]);
            state.set(slices, total, &clock);
            ROW_PAINTS.with(|paints| paints.set(0));
            picture(&mut renderer, &state, &palette, CANVAS, 1.0);
            ROW_PAINTS.with(Cell::get)
        };
        assert_eq!(painted(1), rows);
        assert_eq!(painted(1), 0, "the same reading again");
        assert_eq!(painted(2), 1, "one square of the first row");
    }

    #[test]
    fn a_row_takes_its_part_of_every_slice() {
        let clock = clock_at(Instant::now(), 0, true);
        let mut state = MemoryGridState::new();
        state.set(vec![slice("a", 1), slice("b", 0), slice("c", 1)], 2, &clock);
        let palette = Palette::default();
        let grid = state.view(&clock, &palette);
        let color = red(&palette);
        let counts = [7, 0, 8];
        assert_eq!(grid.runs(&counts, 0..5), vec![(5, color)]);
        assert_eq!(grid.runs(&counts, 5..10), vec![(2, color), (3, color)]);
        assert_eq!(grid.runs(&counts, 10..15), vec![(5, color)]);
        assert!(grid.runs(&[0, 0, 0], 0..5).is_empty(), "nothing to show");
    }

    #[test]
    fn a_settled_grid_does_not_schedule_redraws_and_the_cursor_does() {
        let t0 = Instant::now();
        let clock = clock_at(t0, 0, false);
        let mut state = MemoryGridState::new();
        state.set(vec![slice("a", 75), slice("b", 25)], 100, &clock);
        let palette = Palette::default();
        let grid = state
            .view(&clock, &palette)
            .paced(Some(FramePace::for_chart()));
        let bounds = Rectangle::new(Point::ORIGIN, Size::new(900.0, 150.0));
        let mut pointer = GridPointer::default();

        let redraw = Event::Window(iced::window::Event::RedrawRequested(t0));
        let action = canvas::Program::<()>::update(
            &grid,
            &mut pointer,
            &redraw,
            bounds,
            Cursor::Unavailable,
        );
        assert!(action.is_none());

        let at = Point::new(100.0, 50.0);
        let moved = Event::Mouse(mouse::Event::CursorMoved { position: at });
        let first = canvas::Program::<()>::update(
            &grid,
            &mut pointer,
            &moved,
            bounds,
            Cursor::Available(at),
        );
        assert!(first.is_some());
        assert_eq!(pointer.hover, Some(at));
        let again = canvas::Program::<()>::update(
            &grid,
            &mut pointer,
            &moved,
            bounds,
            Cursor::Available(at),
        );
        assert!(again.is_none(), "an unchanged position needs no redraw");
        let left = Event::Mouse(mouse::Event::CursorLeft);
        let gone =
            canvas::Program::<()>::update(&grid, &mut pointer, &left, bounds, Cursor::Unavailable);
        assert!(gone.is_some());
        assert_eq!(pointer.hover, None);
    }

    #[test]
    fn legend_text_follows_the_value_and_percent_options() {
        let apps = slice("Apps", 2_147_483_648);
        let text =
            |percent, value| legend_text(&apps, 8_589_934_592, LegendOptions { percent, value });
        assert_eq!(text(false, false), "Apps");
        assert_eq!(text(false, true), "Apps  2.0 GiB");
        assert_eq!(text(true, false), "Apps  25.0%");
        assert_eq!(text(true, true), "Apps  2.0 GiB  25.0%");
    }

    #[test]
    fn a_zero_total_reads_as_zero_percent() {
        let options = LegendOptions {
            percent: true,
            value: false,
        };
        assert_eq!(legend_text(&slice("Free", 0), 0, options), "Free  0.0%");
    }

    #[test]
    fn a_filling_grid_fits_its_squares_into_whatever_height_is_left() {
        let state = MemoryGridState::new();
        let clock = clock_at(Instant::now(), 0, false);
        let palette = Palette::default();
        let grid = state.view(&clock, &palette).height(Length::Fill);
        let element: Element<'_, ()> = grid.into();
        assert_eq!(element.as_widget().size().height, Length::Fill);
        for (w, h) in [(190.0, 24.0), (200.0, 60.0), (320.0, 180.0), (800.0, 600.0)] {
            let layout = Layout::fit(Size::new(w, h));
            let first = layout.cell_rect(0);
            let last = layout.cell_rect(layout.len() - 1);
            assert!(first.x >= 0.0 && first.y >= 0.0, "{w}x{h}");
            assert!(
                last.x + last.width <= w && last.y + last.height <= h,
                "{w}x{h}"
            );
        }
    }

    #[test]
    fn the_defaults_keep_a_fixed_height_a_tooltip_and_sizes_only() {
        let state = MemoryGridState::new();
        let clock = clock_at(Instant::now(), 0, false);
        let palette = Palette::default();
        let grid = state.view(&clock, &palette);
        assert_eq!(grid.height, Length::Fixed(150.0));
        assert!(grid.hover_tooltip);
        assert_eq!(
            LegendOptions::default(),
            LegendOptions {
                percent: false,
                value: true
            }
        );
    }

    #[test]
    fn without_the_tooltip_the_cursor_schedules_no_redraw() {
        let state = MemoryGridState::new();
        let clock = clock_at(Instant::now(), 0, false);
        let palette = Palette::default();
        let grid = state.view(&clock, &palette).hover_tooltip(false);
        let bounds = Rectangle::new(Point::ORIGIN, Size::new(200.0, 80.0));
        let at = Point::new(50.0, 40.0);
        let moved = Event::Mouse(mouse::Event::CursorMoved { position: at });
        let mut pointer = GridPointer::default();
        let action = canvas::Program::<()>::update(
            &grid,
            &mut pointer,
            &moved,
            bounds,
            Cursor::Available(at),
        );
        assert!(action.is_none());
        assert_eq!(pointer.hover, None);
    }

    #[test]
    fn the_tooltip_names_size_share_processes_and_three_contributors() {
        let slice = Slice::new("Apps", 2_147_483_648, red)
            .processes(Some(42))
            .top(vec![
                ("one.exe".into(), 1_073_741_824),
                ("two.exe".into(), 536_870_912),
                ("three.exe".into(), 268_435_456),
                ("four.exe".into(), 134_217_728),
            ]);
        let lines = tooltip_lines(&slice, 8_589_934_592);
        assert_eq!(lines[0], "Apps");
        assert!(
            lines[1].contains("2.0 GiB") && lines[1].contains("25.0%"),
            "{}",
            lines[1]
        );
        assert_eq!(lines[2], "Processes: 42");
        assert_eq!(lines[3], "Top:");
        assert_eq!(lines.len(), 7, "{lines:?}");
        assert!(lines[4].contains("one.exe") && lines[6].contains("three.exe"));
        assert!(lines.iter().all(|l| !l.contains("four.exe")));

        let plain = tooltip_lines(&Slice::new("Free", 0, red), 0);
        assert_eq!(plain.len(), 2, "no process line, no contributors");
        assert!(plain[1].contains("0.0%"));
    }
}
