use std::time::Duration;

/// Shared duration tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionDuration {
    Instant,
    Fast,
    Base,
    Slow,
    Ambient,
    /// Gauge and bar value changes.
    Gauge,
    /// Widget ring and cell value changes: one widget sample interval, so values glide into
    /// the next reading instead of easing and resting.
    WidgetGlide,
}

impl MotionDuration {
    pub const fn as_duration(self) -> Duration {
        Duration::from_millis(match self {
            Self::Instant => 0,
            Self::Fast => 120,
            Self::Base => 200,
            Self::Slow => 400,
            Self::Ambient => 2000,
            Self::Gauge => 500,
            Self::WidgetGlide => 1000,
        })
    }
}

impl From<MotionDuration> for Duration {
    fn from(token: MotionDuration) -> Self {
        token.as_duration()
    }
}

/// Easing curves mapping linear progress in 0..=1 to eased progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Easing {
    /// cubic-bezier(0.2, 0, 0, 1).
    Standard,
    EaseOutCubic,
    Linear,
}

impl Easing {
    pub fn apply(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Standard => cubic_bezier(0.2, 0.0, 0.0, 1.0, t),
            Self::EaseOutCubic => 1.0 - (1.0 - t).powi(3),
            Self::Linear => t,
        }
    }
}

/// Evaluates a CSS-style cubic bezier (endpoints fixed at 0,0 and 1,1) at x.
fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let sample = |a: f32, b: f32, t: f32| {
        let u = 1.0 - t;
        3.0 * a * u * u * t + 3.0 * b * u * t * t + t * t * t
    };
    let slope = |a: f32, b: f32, t: f32| {
        let u = 1.0 - t;
        3.0 * a * u * u + 6.0 * (b - a) * u * t + 3.0 * (1.0 - b) * t * t
    };

    let mut t = x;
    for _ in 0..8 {
        let err = sample(x1, x2, t) - x;
        if err.abs() < 1e-6 {
            return sample(y1, y2, t);
        }
        let d = slope(x1, x2, t);
        if d.abs() < 1e-6 {
            break;
        }
        t = (t - err / d).clamp(0.0, 1.0);
    }

    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    t = x;
    for _ in 0..40 {
        if sample(x1, x2, t) < x {
            lo = t;
        } else {
            hi = t;
        }
        t = (lo + hi) * 0.5;
    }
    sample(y1, y2, t)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reference solver: plain bisection in f64.
    fn reference(x: f64) -> f64 {
        let bez = |a: f64, b: f64, t: f64| {
            let u = 1.0 - t;
            3.0 * a * u * u * t + 3.0 * b * u * t * t + t * t * t
        };
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..60 {
            let mid = (lo + hi) / 2.0;
            if bez(0.2, 0.0, mid) < x {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        bez(0.0, 1.0, (lo + hi) / 2.0)
    }

    #[test]
    fn standard_matches_reference() {
        for x in [0.25_f32, 0.5, 0.75] {
            let got = Easing::Standard.apply(x);
            assert!(
                (f64::from(got) - reference(f64::from(x))).abs() < 1e-3,
                "x={x} got={got}"
            );
        }
    }

    #[test]
    fn endpoints_and_monotonic() {
        for e in [Easing::Standard, Easing::EaseOutCubic, Easing::Linear] {
            assert!(e.apply(0.0).abs() < 1e-4);
            assert!((e.apply(1.0) - 1.0).abs() < 1e-4);
            let mut prev = 0.0;
            for i in 0..=100 {
                let v = e.apply(i as f32 / 100.0);
                assert!(v >= prev - 1e-4);
                prev = v;
            }
        }
    }

    #[test]
    fn duration_tokens() {
        assert_eq!(
            MotionDuration::Fast.as_duration(),
            Duration::from_millis(120)
        );
        assert_eq!(MotionDuration::Instant.as_duration(), Duration::ZERO);
        assert_eq!(
            MotionDuration::Gauge.as_duration(),
            Duration::from_millis(500)
        );
        assert_eq!(
            MotionDuration::WidgetGlide.as_duration(),
            Duration::from_secs(1)
        );
    }
}
