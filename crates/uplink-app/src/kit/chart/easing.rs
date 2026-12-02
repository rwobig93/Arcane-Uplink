use std::time::Duration;

use uplink_proto::query::UnixMs;

use crate::motion::{Animate, Animated, Easing, MotionClock};

/// True while `value` still visibly moves.
///
/// Same as [`Animate::is_animating`]; kept as the chart module's name for the check.
pub fn is_moving(value: &Animated, clock: &MotionClock) -> bool {
    value.is_animating(clock)
}

/// Eased points with gaps, rebuilt from explicit start and goal values.
///
/// Gaps are tracked beside the eased values: a gap shows at once, and a point with nothing on
/// screen starts at its goal instead of easing in from a stale number.
#[derive(Debug, Clone)]
pub struct EasedPoints {
    items: Vec<Animated>,
    present: Vec<bool>,
    duration: Duration,
    easing: Easing,
}

impl EasedPoints {
    pub fn new(duration: impl Into<Duration>, easing: Easing) -> Self {
        Self {
            items: Vec::new(),
            present: Vec::new(),
            duration: duration.into(),
            easing,
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Values on screen; `None` marks a gap.
    pub fn shown(&self, clock: &MotionClock) -> Vec<Option<f32>> {
        self.items
            .iter()
            .zip(&self.present)
            .map(|(item, &present)| present.then(|| item.value(clock)))
            .collect()
    }

    /// Values the points are heading to; `None` marks a gap.
    pub fn goals(&self) -> Vec<Option<f32>> {
        self.items
            .iter()
            .zip(&self.present)
            .map(|(item, &present)| present.then(|| item.target()))
            .collect()
    }

    pub fn shown_at(&self, index: usize, clock: &MotionClock) -> Option<f32> {
        if *self.present.get(index)? {
            Some(self.items[index].value(clock))
        } else {
            None
        }
    }

    /// Eases each point from `start` (or its goal when `start` is `None`) to `goals`.
    pub fn rebuild(&mut self, start: &[Option<f32>], goals: &[Option<f32>], clock: &MotionClock) {
        self.items = goals
            .iter()
            .enumerate()
            .map(|(i, goal)| {
                let goal = goal.unwrap_or(0.0);
                let from = start.get(i).copied().flatten().unwrap_or(goal);
                let mut item = Animated::new(from, self.duration, self.easing);
                item.snap(from, clock.now());
                item.set(goal, clock);
                item
            })
            .collect();
        self.present = goals.iter().map(Option::is_some).collect();
    }
}

impl Animate for EasedPoints {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.items
            .iter()
            .zip(&self.present)
            .any(|(item, &present)| present && is_moving(item, clock))
    }
}

/// On-screen values of one chart series.
#[derive(Debug, Clone)]
pub(crate) struct EasedSeries {
    pub(crate) label: String,
    points: EasedPoints,
}

impl EasedSeries {
    pub(crate) fn new(label: String, duration: Duration, easing: Easing) -> Self {
        Self {
            label,
            points: EasedPoints::new(duration, easing),
        }
    }

    pub(crate) fn current(&self, clock: &MotionClock) -> Vec<Option<f32>> {
        self.points.shown(clock)
    }

    pub(crate) fn current_at(&self, index: usize, clock: &MotionClock) -> Option<f32> {
        self.points.shown_at(index, clock)
    }

    /// Eases to `targets` at `xs`. Each point starts from the previous on-screen curve
    /// resampled at its own timestamp, so a sliding window keeps old points still while the
    /// newest point grows out of the previous last value, and a changed window morphs rather
    /// than jumping.
    pub(crate) fn retarget(
        &mut self,
        old_xs: &[UnixMs],
        xs: &[UnixMs],
        targets: &[Option<f32>],
        clock: &MotionClock,
    ) {
        let old = self.current(clock);
        let start: Vec<Option<f32>> = xs.iter().map(|&x| resample(old_xs, &old, x)).collect();
        self.points.rebuild(&start, targets, clock);
    }
}

impl Animate for EasedSeries {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.points.is_animating(clock)
    }
}

/// Value of a sampled curve at `x`: linear between neighbours, flat beyond either end, and
/// `None` when either neighbour is a gap.
pub(crate) fn resample(xs: &[UnixMs], values: &[Option<f32>], x: UnixMs) -> Option<f32> {
    if xs.is_empty() || values.len() != xs.len() {
        return None;
    }
    let i = xs.partition_point(|&v| v < x);
    if i < xs.len() && xs[i] == x {
        return values[i];
    }
    if i == 0 {
        return values[0];
    }
    if i == xs.len() {
        return values[i - 1];
    }
    let (a, b) = (values[i - 1]?, values[i]?);
    let t = (x - xs[i - 1]) as f32 / (xs[i] - xs[i - 1]) as f32;
    Some(a + (b - a) * t)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    const D: Duration = Duration::from_millis(100);

    #[test]
    fn resample_interpolates_and_respects_gaps() {
        let xs = [0, 10, 20];
        let values = [Some(0.0), Some(10.0), None];
        assert_eq!(resample(&xs, &values, 5), Some(5.0));
        assert_eq!(resample(&xs, &values, 10), Some(10.0));
        assert_eq!(resample(&xs, &values, 15), None);
        assert_eq!(resample(&xs, &values, -5), Some(0.0));
        assert_eq!(
            resample(&xs, &[Some(1.0), Some(2.0), Some(3.0)], 99),
            Some(3.0)
        );
    }

    #[test]
    fn sliding_window_eases_only_the_new_point() {
        let t0 = Instant::now();
        let c0 = MotionClock::new(t0, false);
        let mut s = EasedSeries::new("cpu".into(), D, Easing::Linear);
        s.retarget(&[], &[0, 1, 2], &[Some(1.0), Some(2.0), Some(3.0)], &c0);
        assert_eq!(s.current(&c0), vec![Some(1.0), Some(2.0), Some(3.0)]);
        assert!(!s.is_animating(&c0), "first data snaps");

        s.retarget(
            &[0, 1, 2],
            &[1, 2, 3],
            &[Some(2.0), Some(3.0), Some(9.0)],
            &c0,
        );
        let mid = MotionClock::new(t0 + D / 2, false);
        let now = s.current(&mid);
        assert_eq!(now[0], Some(2.0));
        assert_eq!(now[1], Some(3.0));
        assert!(
            (now[2].unwrap() - 6.0).abs() < 1e-3,
            "new point grows from the last value"
        );
        let end = MotionClock::new(t0 + D, false);
        assert_eq!(s.current(&end)[2], Some(9.0));
        assert!(!s.is_animating(&end));
    }

    #[test]
    fn point_returning_from_gap_snaps() {
        let c = MotionClock::new(Instant::now(), false);
        let mut s = EasedSeries::new("a".into(), D, Easing::Linear);
        s.retarget(&[], &[0, 1], &[Some(1.0), None], &c);
        s.retarget(&[0, 1], &[0, 1], &[Some(1.0), Some(5.0)], &c);
        assert_eq!(s.current(&c)[1], Some(5.0));
        assert!(!s.is_animating(&c));
    }

    #[test]
    fn reduced_motion_snaps_every_point() {
        let c = MotionClock::new(Instant::now(), true);
        let mut s = EasedSeries::new("a".into(), D, Easing::Linear);
        s.retarget(&[], &[0, 1], &[Some(1.0), Some(1.0)], &c);
        s.retarget(&[0, 1], &[0, 1], &[Some(4.0), Some(8.0)], &c);
        assert_eq!(s.current(&c), vec![Some(4.0), Some(8.0)]);
        assert!(!s.is_animating(&c));
    }

    #[test]
    fn snapped_value_is_not_moving() {
        let t0 = Instant::now();
        let clock = MotionClock::new(t0, false);
        let mut a = Animated::new(3.0, D, Easing::Linear);
        a.snap(3.0, t0);
        assert!(!is_moving(&a, &clock));
        a.set(4.0, &clock);
        assert!(is_moving(&a, &MotionClock::new(t0 + D / 2, false)));
    }
}
