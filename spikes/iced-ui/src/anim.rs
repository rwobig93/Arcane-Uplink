use std::time::{Duration, Instant};

pub const TRANSITION: Duration = Duration::from_millis(350);

pub fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

/// Eased scalar that glides to a new target; query it with the current frame time.
#[derive(Debug, Clone, Copy)]
pub struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    duration: Duration,
}

impl Tween {
    pub fn new(value: f32, duration: Duration) -> Self {
        Self {
            from: value,
            to: value,
            start: Instant::now(),
            duration,
        }
    }

    pub fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.start);
        (elapsed.as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0)
    }

    pub fn value(&self, now: Instant) -> f32 {
        self.from + (self.to - self.from) * ease_out_cubic(self.progress(now))
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    /// Retargets from the current eased value so interrupted motion stays continuous.
    pub fn set(&mut self, to: f32, now: Instant) {
        if (to - self.to).abs() < f32::EPSILON {
            return;
        }
        self.from = self.value(now);
        self.to = to;
        self.start = now;
    }

    pub fn restart(&mut self, from: f32, to: f32, now: Instant) {
        self.from = from;
        self.to = to;
        self.start = now;
    }

    pub fn is_animating(&self, now: Instant) -> bool {
        self.progress(now) < 1.0
    }
}

/// 0..1 sine pulse with the given period.
pub fn pulse(now: Instant, origin: Instant, period: Duration) -> f32 {
    let t = now.saturating_duration_since(origin).as_secs_f32() / period.as_secs_f32();
    0.5 - 0.5 * (t * std::f32::consts::TAU).cos()
}
