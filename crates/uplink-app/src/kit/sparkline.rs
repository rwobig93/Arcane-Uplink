//! Compact filled line over a sliding window of recent samples.

use std::cell::Cell;
use std::time::{Duration, Instant};

use iced::mouse::Cursor;
use iced::widget::canvas::{self, Action, Event, Frame, Geometry, Path, Stroke};
use iced::widget::Canvas;
use iced::{Color, Element, Length, Point, Rectangle, Renderer, Theme};

use crate::kit::chart::{
    is_moving, EasedPoints, KeyedCache, NiceScale, CHART_DURATION, CHART_EASING,
};
use crate::motion::{Animate, Animated, FramePace, MotionClock, PacedFrame, ScrollGate};
use crate::theme::color::with_alpha;

/// Below this many pixels between samples a push moves the line by less than a pixel, so the
/// slide and the new point's growth are not eased.
const DENSE_SLOT_WIDTH: f32 = 1.0;

/// Pixels the continuous scroll advances between two rasters.
const SCROLL_STEP: f32 = 0.25;

/// Vertical range of a sparkline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SparkRange {
    Fixed {
        min: f32,
        max: f32,
    },
    /// Eased nice bounds around the samples, always including zero.
    AutoFromZero,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SparkKey {
    revision: u64,
    moving: Option<Instant>,
    /// The continuous scroll's remaining offset in [`SCROLL_STEP`]s; zero when not scrolling.
    scroll_step: u32,
    color: Color,
}

/// Owned sparkline state.
///
/// Holds one sample more than `capacity` so the oldest point can slide out past the left edge
/// instead of vanishing. A push slides the window one step left and grows the new point out of
/// the previous last value, unless the last draw put samples under a pixel apart;
/// [`SparklineState::replace`] eases every point by index instead.
#[derive(Debug)]
pub struct SparklineState {
    capacity: usize,
    points: EasedPoints,
    slide: Animated,
    range: SparkRange,
    lo: Animated,
    hi: Animated,
    revision: u64,
    cache: KeyedCache<SparkKey>,
    /// Width of the last draw; zero until drawn.
    drawn_width: Cell<f32>,
    /// Time between samples when the window scrolls continuously instead of sliding per push.
    scroll: Option<Duration>,
    /// When the last push began its scroll; `None` while dense or before the first push.
    pushed_at: Option<Instant>,
}

impl SparklineState {
    pub fn new(capacity: usize, range: SparkRange) -> Self {
        let duration = CHART_DURATION.as_duration();
        let (lo, hi) = match range {
            SparkRange::Fixed { min, max } => (min, max),
            SparkRange::AutoFromZero => (0.0, 1.0),
        };
        Self {
            capacity: capacity.max(2),
            points: EasedPoints::new(duration, CHART_EASING),
            slide: Animated::new(1.0, duration, CHART_EASING),
            range,
            lo: Animated::new(lo, duration, CHART_EASING),
            hi: Animated::new(hi, duration, CHART_EASING),
            revision: 0,
            cache: KeyedCache::default(),
            drawn_width: Cell::new(0.0),
            scroll: None,
            pushed_at: None,
        }
    }

    /// Scrolls the window linearly across one `sample_interval` after each push, drawn by a
    /// [`Sparkline::paced`] canvas on its own redraws. The scroll never counts as animating, so
    /// it asks the app for no frames; without a paced canvas that may scroll, a push shows the
    /// window already in place.
    pub fn scrolling(mut self, sample_interval: Duration) -> Self {
        self.scroll = Some(sample_interval).filter(|d| !d.is_zero());
        self
    }

    /// Whether the last draw put samples under [`DENSE_SLOT_WIDTH`] apart.
    fn is_dense(&self) -> bool {
        let width = self.drawn_width.get();
        width > 0.0 && width / ((self.capacity - 1) as f32) < DENSE_SLOT_WIDTH
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    fn shown(&self, clock: &MotionClock) -> Vec<Option<f32>> {
        self.points.shown(clock)
    }

    /// Appends a sample (`None` is a gap) and slides the window.
    pub fn push(&mut self, value: Option<f32>, clock: &MotionClock) {
        let value = value.filter(|v| v.is_finite());
        let dense = self.is_dense();
        let mut shown = self.shown(clock);
        let previous_last = shown.last().copied().flatten();
        let mut goals = self.points.goals();
        goals.push(value);
        shown.push(if dense { value } else { previous_last });
        let excess = goals.len().saturating_sub(self.capacity + 1);
        goals.drain(..excess);
        shown.drain(..excess);
        self.rebuild(&shown, &goals, clock);
        if dense {
            self.slide.snap(1.0, clock.now());
            self.pushed_at = None;
        } else if self.scroll.is_some() {
            self.slide.snap(1.0, clock.now());
            self.pushed_at = Some(clock.now());
        } else {
            self.slide.snap(0.0, clock.now());
            self.slide.set(1.0, clock);
        }
    }

    /// Replaces the whole series, easing each point from its value at the same index.
    pub fn replace(&mut self, values: &[Option<f32>], clock: &MotionClock) {
        let skip = values.len().saturating_sub(self.capacity + 1);
        let goals: Vec<Option<f32>> = values[skip..]
            .iter()
            .map(|v| v.filter(|x| x.is_finite()))
            .collect();
        let shown = self.shown(clock);
        self.rebuild(&shown, &goals, clock);
    }

    fn rebuild(&mut self, shown: &[Option<f32>], goals: &[Option<f32>], clock: &MotionClock) {
        self.points.rebuild(shown, goals, clock);
        if self.range == SparkRange::AutoFromZero {
            let (lo, hi) = goals
                .iter()
                .flatten()
                .fold((0.0_f32, 0.0_f32), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
            let nice = NiceScale::new(lo, hi, 4);
            self.lo.set(nice.min, clock);
            self.hi.set(nice.max, clock);
        }
        self.revision += 1;
    }

    pub fn view(&self, clock: &MotionClock, color: Color) -> Sparkline<'_> {
        Sparkline {
            state: self,
            clock: *clock,
            color,
            height: Length::Fixed(28.0),
            pace: None,
        }
    }
}

impl Animate for SparklineState {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.points.is_animating(clock)
            || is_moving(&self.slide, clock)
            || is_moving(&self.lo, clock)
            || is_moving(&self.hi, clock)
    }
}

/// Canvas view of a [`SparklineState`].
pub struct Sparkline<'a> {
    state: &'a SparklineState,
    clock: MotionClock,
    color: Color,
    height: Length,
    pace: Option<FramePace>,
}

impl Sparkline<'_> {
    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.height = height.into();
        self
    }

    /// Eases by redrawing its own window at `pace` instead of waiting for app frames.
    pub fn paced(mut self, pace: Option<FramePace>) -> Self {
        self.pace = pace;
        self
    }

    /// The part of one sample step the continuous scroll still has to travel, from 1 right
    /// after a push to 0 one sample interval later. Zero when not scrolling or gated off.
    fn scroll_left(&self, clock: &MotionClock, gate: ScrollGate) -> f32 {
        let state = self.state;
        let (Some(pace), Some(interval), Some(at)) = (self.pace, state.scroll, state.pushed_at)
        else {
            return 0.0;
        };
        if !pace.scroll_allowed(gate, clock.reduced()) {
            return 0.0;
        }
        let elapsed = clock.now().saturating_duration_since(at);
        (1.0 - elapsed.as_secs_f32() / interval.as_secs_f32()).clamp(0.0, 1.0)
    }

    /// The cache key for a draw at `clock` and the scroll offset to paint with. While only the
    /// continuous scroll moves, the offset snaps to [`SCROLL_STEP`] pixels so redraws between two
    /// steps reuse the cached raster; eased values still rebuild on every frame.
    fn frame_key(&self, clock: &MotionClock, gate: ScrollGate, width: f32) -> (SparkKey, f32) {
        let scroll_left = self.scroll_left(clock, gate);
        let dx = width / (self.state.capacity - 1) as f32;
        let (scroll_step, scroll_left) = if scroll_left > 0.0 && dx > 0.0 {
            let step = (scroll_left * dx / SCROLL_STEP).round();
            (step as u32, step * SCROLL_STEP / dx)
        } else {
            (0, scroll_left)
        };
        let key = SparkKey {
            revision: self.state.revision,
            moving: self.state.is_animating(clock).then(|| clock.now()),
            scroll_step,
            color: self.color,
        };
        (key, scroll_left)
    }

    /// Whether the window needs another redraw: eased values move or the scroll is under way.
    fn wants_redraw(&self, clock: &MotionClock, gate: ScrollGate) -> bool {
        self.state.is_animating(clock) || self.scroll_left(clock, gate) > 0.0
    }

    fn paint(&self, frame: &mut Frame, clock: &MotionClock, scroll_left: f32) {
        let size = frame.size();
        let (w, h) = (size.width, size.height);
        let state = self.state;
        let values = state.shown(clock);
        let n = values.len();
        if n == 0 {
            return;
        }
        let (lo, hi) = (state.lo.value(clock), state.hi.value(clock));
        let span = (hi - lo).max(f32::EPSILON);
        let dx = w / (state.capacity - 1) as f32;
        let slide = state.slide.value(clock) - scroll_left;
        let point = |i: usize, v: f32| {
            let x = w - (n - 1 - i) as f32 * dx + (1.0 - slide) * dx;
            let y = h - 2.0 - (v - lo) / span * (h - 4.0);
            Point::new(x, y.clamp(1.0, h - 1.0))
        };

        let mut runs: Vec<Vec<Point>> = vec![Vec::new()];
        for (i, v) in values.iter().enumerate() {
            match v {
                Some(v) => runs
                    .last_mut()
                    .into_iter()
                    .for_each(|r| r.push(point(i, *v))),
                None => runs.push(Vec::new()),
            }
        }
        let fill = with_alpha(self.color, self.color.a * 0.16);
        let stroke = Stroke::default().with_color(self.color).with_width(1.6);
        for run in runs {
            let run = clip_to_width(&run, w);
            let [first, .., last] = run.as_slice() else {
                continue;
            };
            let area = Path::new(|b| {
                b.move_to(Point::new(first.x, h));
                for p in &run {
                    b.line_to(*p);
                }
                b.line_to(Point::new(last.x, h));
                b.close();
            });
            frame.fill(&area, fill);
            let line = Path::new(|b| {
                b.move_to(*first);
                for p in &run[1..] {
                    b.line_to(*p);
                }
            });
            frame.stroke(&line, stroke);
        }
    }
}

/// Trims a left-to-right polyline to `0..=w`, interpolating the crossing points.
fn clip_to_width(points: &[Point], w: f32) -> Vec<Point> {
    let cross = |a: Point, b: Point, x: f32| {
        let t = (x - a.x) / (b.x - a.x);
        Point::new(x, a.y + (b.y - a.y) * t)
    };
    let mut out = Vec::with_capacity(points.len());
    for (i, &p) in points.iter().enumerate() {
        let prev = i.checked_sub(1).map(|j| points[j]);
        if (0.0..=w).contains(&p.x) {
            if let Some(prev) = prev.filter(|q| q.x < 0.0) {
                out.push(cross(prev, p, 0.0));
            }
            out.push(p);
        } else if p.x > w {
            if let Some(prev) = prev.filter(|q| q.x <= w) {
                out.push(cross(prev, p, w.max(prev.x)));
            }
            break;
        }
    }
    out
}

impl<M> canvas::Program<M> for Sparkline<'_> {
    type State = PacedFrame;

    fn update(
        &self,
        state: &mut PacedFrame,
        event: &Event,
        _bounds: Rectangle,
        _cursor: Cursor,
    ) -> Option<Action<M>> {
        let gate = ScrollGate::current();
        state.on_event(self.pace, event, &self.clock, |clock| {
            self.wants_redraw(clock, gate)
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
        let clock = state.clock(&self.clock);
        self.state.drawn_width.set(bounds.width);
        let (key, scroll_left) = self.frame_key(&clock, ScrollGate::current(), bounds.width);
        vec![self.state.cache.draw(renderer, bounds.size(), key, |f| {
            self.paint(f, &clock, scroll_left)
        })]
    }
}

impl<'a, M: 'a> From<Sparkline<'a>> for Element<'a, M> {
    fn from(spark: Sparkline<'a>) -> Self {
        let height = spark.height;
        Canvas::new(spark).width(Length::Fill).height(height).into()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn push_grows_new_point_from_previous_last() {
        let t0 = Instant::now();
        let c0 = MotionClock::new(t0, false);
        let mut s = SparklineState::new(
            4,
            SparkRange::Fixed {
                min: 0.0,
                max: 100.0,
            },
        );
        s.push(Some(10.0), &c0);
        s.push(Some(20.0), &c0);
        let mid = MotionClock::new(t0 + Duration::from_millis(1), false);
        let shown = s.shown(&mid);
        assert_eq!(shown[0], Some(10.0));
        assert!(shown[1].unwrap() > 10.0 && shown[1].unwrap() < 20.0);
        let end = MotionClock::new(t0 + CHART_DURATION.as_duration(), false);
        assert_eq!(s.shown(&end), vec![Some(10.0), Some(20.0)]);
        assert!(!s.is_animating(&end));
    }

    #[test]
    fn push_keeps_capacity_plus_one_and_gaps() {
        let clock = MotionClock::new(Instant::now(), true);
        let mut s = SparklineState::new(3, SparkRange::AutoFromZero);
        for v in [Some(1.0), None, Some(3.0), Some(4.0), Some(5.0)] {
            s.push(v, &clock);
        }
        assert_eq!(s.shown(&clock), vec![None, Some(3.0), Some(4.0), Some(5.0)]);
        assert!(!s.is_animating(&clock));
        assert_eq!(s.hi.target(), 6.0);
    }

    #[test]
    fn samples_under_a_pixel_apart_push_without_easing() {
        let t0 = Instant::now();
        let c0 = MotionClock::new(t0, false);
        let mut s = SparklineState::new(
            300,
            SparkRange::Fixed {
                min: 0.0,
                max: 100.0,
            },
        );
        s.push(Some(10.0), &c0);
        s.drawn_width.set(40.0);
        s.push(Some(80.0), &c0);
        let mid = MotionClock::new(t0 + Duration::from_millis(1), false);
        assert!(!s.is_animating(&mid));
        assert_eq!(s.shown(&mid), vec![Some(10.0), Some(80.0)]);

        s.drawn_width.set(600.0);
        s.push(Some(20.0), &c0);
        assert!(s.is_animating(&mid), "two pixels apart still slides");
    }

    /// The redraw a sparkline asks its window for when redrawn at `at`.
    fn redraw_at(
        spark: &Sparkline<'_>,
        frame: &mut PacedFrame,
        at: Instant,
    ) -> Option<iced::window::RedrawRequest> {
        let event = Event::Window(iced::window::Event::RedrawRequested(at));
        let bounds = Rectangle::with_size(iced::Size::new(100.0, 28.0));
        canvas::Program::<()>::update(spark, frame, &event, bounds, Cursor::Unavailable)
            .map(|action| action.into_inner().1)
    }

    #[test]
    fn a_paced_sparkline_redraws_its_window_only_while_it_moves() {
        let t0 = Instant::now();
        let c0 = MotionClock::new(t0, false);
        let mut s = SparklineState::new(
            4,
            SparkRange::Fixed {
                min: 0.0,
                max: 100.0,
            },
        );
        s.push(Some(10.0), &c0);
        s.push(Some(60.0), &c0);
        let pace = FramePace::new(Duration::from_millis(66));
        let spark = s.view(&c0, Color::WHITE).paced(Some(pace));
        let mut frame = PacedFrame::default();

        let mid = t0 + Duration::from_millis(100);
        assert_eq!(
            redraw_at(&spark, &mut frame, mid),
            Some(iced::window::RedrawRequest::At(mid + pace.interval()))
        );
        let settled = t0 + CHART_DURATION.as_duration();
        assert_eq!(redraw_at(&spark, &mut frame, settled), None);

        let unpaced = s.view(&c0, Color::WHITE);
        assert_eq!(
            redraw_at(&unpaced, &mut PacedFrame::default(), mid),
            None,
            "the main window keeps its own frames"
        );
    }

    const OPEN: ScrollGate = ScrollGate {
        main_shown: true,
        focused: true,
        effects_off: false,
        smooth_scroll: true,
    };

    fn scrolling_state(t0: Instant) -> SparklineState {
        let mut s = SparklineState::new(
            4,
            SparkRange::Fixed {
                min: 0.0,
                max: 100.0,
            },
        )
        .scrolling(Duration::from_secs(1));
        let c0 = MotionClock::new(t0, false);
        s.push(Some(10.0), &c0);
        s.push(Some(60.0), &c0);
        s
    }

    fn at(t0: Instant, ms: u64) -> MotionClock {
        MotionClock::new(t0 + Duration::from_millis(ms), false)
    }

    #[test]
    fn the_scroll_after_a_push_is_linear_over_the_sample_interval() {
        let t0 = Instant::now();
        let s = scrolling_state(t0);
        let spark = s
            .view(&at(t0, 0), Color::WHITE)
            .paced(Some(FramePace::for_chart()));
        let left = |ms| spark.scroll_left(&at(t0, ms), OPEN);
        assert_eq!(left(0), 1.0);
        assert_eq!(left(250), 0.75);
        assert_eq!(left(500), 0.5);
        assert_eq!(left(1000), 0.0);
        assert_eq!(left(5000), 0.0);
    }

    #[test]
    fn the_scroll_never_counts_as_app_animation() {
        let t0 = Instant::now();
        let s = scrolling_state(t0);
        let settled = at(t0, CHART_DURATION.as_duration().as_millis() as u64);
        assert!(!s.is_animating(&settled), "scroll leaked into app frames");
        let spark = s
            .view(&at(t0, 0), Color::WHITE)
            .paced(Some(FramePace::for_chart()));
        assert!(
            spark.wants_redraw(&settled, OPEN),
            "the canvas still redraws"
        );
    }

    #[test]
    fn every_gate_stops_the_scroll_redraws() {
        let t0 = Instant::now();
        let s = scrolling_state(t0);
        let mid = at(t0, 600);
        let spark = s
            .view(&at(t0, 0), Color::WHITE)
            .paced(Some(FramePace::for_chart()));
        assert!(spark.wants_redraw(&mid, OPEN));
        for gate in [
            ScrollGate {
                main_shown: false,
                ..OPEN
            },
            ScrollGate {
                focused: false,
                ..OPEN
            },
            ScrollGate {
                effects_off: true,
                ..OPEN
            },
        ] {
            assert!(!spark.wants_redraw(&mid, gate), "{gate:?}");
        }
        let reduced = MotionClock::new(mid.now(), true);
        assert!(!spark.wants_redraw(&reduced, OPEN));
        let unpaced = s.view(&at(t0, 0), Color::WHITE);
        assert!(!unpaced.wants_redraw(&mid, OPEN));
    }

    #[test]
    fn dense_scrolling_lines_still_snap() {
        let t0 = Instant::now();
        let c0 = MotionClock::new(t0, false);
        let mut s = SparklineState::new(
            300,
            SparkRange::Fixed {
                min: 0.0,
                max: 100.0,
            },
        )
        .scrolling(Duration::from_secs(1));
        s.push(Some(10.0), &c0);
        s.drawn_width.set(40.0);
        s.push(Some(80.0), &c0);
        let spark = s
            .view(&c0, Color::WHITE)
            .paced(Some(FramePace::for_chart()));
        assert_eq!(spark.scroll_left(&c0, OPEN), 0.0);
        assert!(!spark.wants_redraw(&at(t0, 1), OPEN));
    }

    #[test]
    fn the_new_point_keeps_its_eased_growth_while_scrolling() {
        let t0 = Instant::now();
        let s = scrolling_state(t0);
        let shown = s.shown(&at(t0, 1));
        assert!(shown[1].unwrap() > 10.0 && shown[1].unwrap() < 60.0);
        assert!(s.is_animating(&at(t0, 100)));
        let end = at(t0, CHART_DURATION.as_duration().as_millis() as u64);
        assert_eq!(s.shown(&end), vec![Some(10.0), Some(60.0)]);
    }

    fn settled_key(spark: &Sparkline<'_>, t0: Instant, ms: u64, width: f32) -> (SparkKey, f32) {
        spark.frame_key(&at(t0, ms), OPEN, width)
    }

    #[test]
    fn redraws_inside_one_scroll_step_reuse_the_raster() {
        let t0 = Instant::now();
        let s = scrolling_state(t0);
        let spark = s
            .view(&at(t0, 0), Color::WHITE)
            .paced(Some(FramePace::for_chart()));
        // Capacity 4 over 90 px: 30 px per sample, so one 0.25 px step is 1/120 of the interval.
        let eased = CHART_DURATION.as_duration().as_millis() as u64;
        let base = eased + 100;
        let (a, scroll_a) = settled_key(&spark, t0, base, 90.0);
        let (b, scroll_b) = settled_key(&spark, t0, base + 2, 90.0);
        assert_eq!(a, b);
        assert_eq!(scroll_a, scroll_b);
        let (c, scroll_c) = settled_key(&spark, t0, base + 300, 90.0);
        assert_ne!(a, c, "a visible scroll must rebuild");
        assert!(scroll_c < scroll_a);
    }

    #[test]
    fn a_narrow_tile_rasters_far_less_than_a_frame_per_redraw() {
        let t0 = Instant::now();
        let c0 = MotionClock::new(t0, false);
        let mut s =
            SparklineState::new(300, SparkRange::AutoFromZero).scrolling(Duration::from_secs(1));
        s.push(Some(10.0), &c0);
        s.push(Some(60.0), &c0);
        let spark = s
            .view(&c0, Color::WHITE)
            .paced(Some(FramePace::for_chart()));
        let start = CHART_DURATION.as_duration().as_millis() as u64;
        let mut rasters = 0;
        let mut last = None;
        for ms in (start..1_000).step_by(66) {
            let (key, _) = settled_key(&spark, t0, ms, 90.0);
            if last != Some(key) {
                rasters += 1;
                last = Some(key);
            }
        }
        let frames = (1_000 - start).div_ceil(66);
        assert!(
            rasters * 2 < frames,
            "{rasters} rasters for {frames} frames"
        );
    }

    #[test]
    fn a_new_sample_a_colour_change_or_easing_rebuilds() {
        let t0 = Instant::now();
        let mut s = scrolling_state(t0);
        let eased = CHART_DURATION.as_duration().as_millis() as u64 + 100;
        let before = {
            let spark = s.view(&at(t0, 0), Color::WHITE);
            settled_key(&spark, t0, eased, 90.0).0
        };
        let recolored = {
            let spark = s.view(&at(t0, 0), Color::BLACK);
            settled_key(&spark, t0, eased, 90.0).0
        };
        assert_ne!(before, recolored);
        let easing = {
            let spark = s.view(&at(t0, 0), Color::WHITE);
            let (first, _) = settled_key(&spark, t0, 10, 90.0);
            let (second, _) = settled_key(&spark, t0, 20, 90.0);
            (first, second)
        };
        assert_ne!(easing.0, easing.1, "easing frames are never reused");
        s.push(Some(30.0), &at(t0, eased));
        let spark = s.view(&at(t0, eased), Color::WHITE);
        let after = spark.frame_key(&at(t0, eased + 1_500), OPEN, 90.0).0;
        assert_ne!(before.revision, after.revision);
    }

    #[test]
    fn a_settled_unscrolled_sparkline_has_a_constant_key() {
        let t0 = Instant::now();
        let c0 = MotionClock::new(t0, false);
        let mut s = SparklineState::new(
            4,
            SparkRange::Fixed {
                min: 0.0,
                max: 100.0,
            },
        );
        s.push(Some(10.0), &c0);
        let spark = s.view(&c0, Color::WHITE);
        let a = settled_key(&spark, t0, 5_000, 90.0);
        let b = settled_key(&spark, t0, 9_000, 90.0);
        assert_eq!(a, b);
    }

    #[test]
    fn clip_trims_both_edges() {
        let pts = [
            Point::new(-5.0, 0.0),
            Point::new(5.0, 10.0),
            Point::new(15.0, 0.0),
        ];
        let out = clip_to_width(&pts, 10.0);
        assert_eq!(
            out,
            vec![
                Point::new(0.0, 5.0),
                Point::new(5.0, 10.0),
                Point::new(10.0, 5.0)
            ]
        );
    }
}
