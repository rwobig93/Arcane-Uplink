use std::time::{Duration, Instant};

use iced::Color;

use super::clock::{Animate, MotionClock};
use super::tokens::Easing;

/// Retargetable eased scalar.
#[derive(Debug, Clone, Copy)]
pub struct Animated {
    from: f32,
    to: f32,
    start: Instant,
    duration: Duration,
    easing: Easing,
}

impl Animated {
    pub fn new(value: f32, duration: impl Into<Duration>, easing: Easing) -> Self {
        Self {
            from: value,
            to: value,
            start: Instant::now(),
            duration: duration.into(),
            easing,
        }
    }

    /// A value at rest from `now`. Unlike [`Animated::new`] it does not read the system clock,
    /// which matters for series that rebuild hundreds of points per update: on some machines
    /// (virtualised timers) each clock read costs microseconds.
    pub fn at_rest(
        value: f32,
        duration: impl Into<Duration>,
        easing: Easing,
        now: Instant,
    ) -> Self {
        Self {
            from: value,
            to: value,
            start: now,
            duration: duration.into(),
            easing,
        }
    }

    fn progress(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return 1.0;
        }
        let elapsed = now.saturating_duration_since(self.start);
        (elapsed.as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0)
    }

    fn raw(&self, now: Instant) -> f32 {
        self.from + (self.to - self.from) * self.easing.apply(self.progress(now))
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    pub fn value(&self, clock: &MotionClock) -> f32 {
        if clock.reduced() {
            self.to
        } else {
            self.raw(clock.now())
        }
    }

    /// Retargets from the value currently shown; reduced motion snaps.
    pub fn set(&mut self, to: f32, clock: &MotionClock) {
        if clock.reduced() {
            self.snap(to, clock.now());
            return;
        }
        if (to - self.to).abs() < f32::EPSILON {
            return;
        }
        self.from = self.raw(clock.now());
        self.to = to;
        self.start = clock.now();
    }

    /// Jumps to `to` with no motion.
    pub fn snap(&mut self, to: f32, now: Instant) {
        self.from = to;
        self.to = to;
        self.start = now;
    }
}

impl Animate for Animated {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        let now = clock.now();
        !clock.reduced() && self.progress(now) < 1.0 && self.raw(now) != self.to
    }
}

/// Per-index eased series for bar groups and chart y-values.
///
/// Existing indices retarget from their current value; indices that appear
/// when the series grows snap straight to their target.
#[derive(Debug, Clone)]
pub struct AnimatedVec {
    items: Vec<Animated>,
    duration: Duration,
    easing: Easing,
}

impl AnimatedVec {
    pub fn new(duration: impl Into<Duration>, easing: Easing) -> Self {
        Self {
            items: Vec::new(),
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

    pub fn set(&mut self, targets: &[f32], clock: &MotionClock) {
        self.items.truncate(targets.len());
        for (item, &to) in self.items.iter_mut().zip(targets) {
            item.set(to, clock);
        }
        for &to in &targets[self.items.len()..] {
            self.items.push(Animated::at_rest(
                to,
                self.duration,
                self.easing,
                clock.now(),
            ));
        }
    }

    pub fn values(&self, clock: &MotionClock) -> Vec<f32> {
        self.items.iter().map(|item| item.value(clock)).collect()
    }

    pub fn value(&self, index: usize, clock: &MotionClock) -> Option<f32> {
        self.items.get(index).map(|item| item.value(clock))
    }
}

impl Animate for AnimatedVec {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.items.iter().any(|item| item.is_animating(clock))
    }
}

/// Eased colour, interpolated per channel in sRGB.
#[derive(Debug, Clone, Copy)]
pub struct AnimatedColor {
    from: Color,
    to: Color,
    progress: Animated,
}

impl AnimatedColor {
    pub fn new(color: Color, duration: impl Into<Duration>, easing: Easing) -> Self {
        Self {
            from: color,
            to: color,
            progress: Animated::new(1.0, duration, easing),
        }
    }

    pub fn target(&self) -> Color {
        self.to
    }

    pub fn value(&self, clock: &MotionClock) -> Color {
        mix(self.from, self.to, self.progress.value(clock))
    }

    pub fn set(&mut self, to: Color, clock: &MotionClock) {
        if to == self.to {
            return;
        }
        self.from = self.value(clock);
        self.to = to;
        self.progress.snap(0.0, clock.now());
        self.progress.set(1.0, clock);
    }
}

impl Animate for AnimatedColor {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.progress.is_animating(clock)
    }
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    Color {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::MotionDuration;

    const D: Duration = Duration::from_millis(200);

    fn clock_at(t0: Instant, ms: u64, reduced: bool) -> MotionClock {
        MotionClock::new(t0 + Duration::from_millis(ms), reduced)
    }

    #[test]
    fn retarget_continues_from_current_value() {
        let t0 = Instant::now();
        let mut a = Animated::new(0.0, D, Easing::Linear);
        a.snap(0.0, t0);
        a.set(10.0, &clock_at(t0, 0, false));
        let mid = a.value(&clock_at(t0, 100, false));
        assert!((mid - 5.0).abs() < 1e-3);
        a.set(0.0, &clock_at(t0, 100, false));
        let after = a.value(&clock_at(t0, 100, false));
        assert!((after - mid).abs() < 1e-3);
        assert!(a.value(&clock_at(t0, 200, false)) < mid);
    }

    #[test]
    fn a_value_at_rest_times_its_next_ease_from_the_given_instant() {
        let t0 = Instant::now() + Duration::from_secs(3600);
        let mut a = Animated::at_rest(2.0, D, Easing::Linear, t0);
        assert!(!a.is_animating(&clock_at(t0, 0, false)));
        assert_eq!(a.value(&clock_at(t0, 0, false)), 2.0);
        a.set(4.0, &clock_at(t0, 0, false));
        assert!((a.value(&clock_at(t0, 100, false)) - 3.0).abs() < 1e-3);
    }

    #[test]
    fn reduced_snaps_immediately() {
        let t0 = Instant::now();
        let mut a = Animated::new(0.0, D, Easing::Standard);
        let c = clock_at(t0, 0, true);
        a.set(7.0, &c);
        assert_eq!(a.value(&c), 7.0);
        assert!(!a.is_animating(&c));
    }

    #[test]
    fn growing_vec_snaps_new_points() {
        let t0 = Instant::now();
        let mut v = AnimatedVec::new(D, Easing::Linear);
        let c0 = clock_at(t0, 0, false);
        v.set(&[0.0, 0.0, 0.0], &c0);
        v.set(&[10.0, 10.0, 10.0, 4.0, 6.0], &c0);
        let c = clock_at(t0, 100, false);
        let vals = v.values(&c);
        assert_eq!(vals.len(), 5);
        assert!(vals[..3].iter().all(|x| (x - 5.0).abs() < 0.5));
        assert_eq!(vals[3], 4.0);
        assert_eq!(vals[4], 6.0);
    }

    #[test]
    fn shrinking_vec_truncates() {
        let c = MotionClock::new(Instant::now(), false);
        let mut v = AnimatedVec::new(D, Easing::Linear);
        v.set(&[1.0, 2.0, 3.0], &c);
        v.set(&[1.0], &c);
        assert_eq!(v.len(), 1);
    }

    #[test]
    fn idle_and_snapped_values_are_not_animating() {
        let t0 = Instant::now();
        let c = clock_at(t0, 0, false);
        let mut a = Animated::new(3.0, D, Easing::Linear);
        a.snap(3.0, t0);
        assert!(!a.is_animating(&c));
        a.set(8.0, &c);
        assert!(a.is_animating(&clock_at(t0, 50, false)));
        a.snap(2.0, t0);
        assert!(!a.is_animating(&c));
        a.set(2.0, &c);
        assert!(!a.is_animating(&c));
    }

    #[test]
    fn inactive_after_duration() {
        let t0 = Instant::now();
        let mut a = Animated::new(0.0, MotionDuration::Base, Easing::Standard);
        a.snap(0.0, t0);
        a.set(1.0, &clock_at(t0, 0, false));
        let items: [&dyn Animate; 1] = [&a];
        assert!(clock_at(t0, 100, false).any_active(items));
        let items: [&dyn Animate; 1] = [&a];
        assert!(!clock_at(t0, 250, false).any_active(items));
    }

    #[test]
    fn color_retargets_and_snaps_when_reduced() {
        let t0 = Instant::now();
        let black = Color::BLACK;
        let white = Color::WHITE;
        let mut c = AnimatedColor::new(black, D, Easing::Linear);
        c.set(white, &clock_at(t0, 0, false));
        let mid = c.value(&clock_at(t0, 100, false));
        assert!((mid.r - 0.5).abs() < 1e-3);
        let r = clock_at(t0, 100, true);
        c.set(black, &r);
        assert_eq!(c.value(&r), black);
    }
}
