//! Deterministic pseudo-signals. The same inputs give the same value on every
//! run, so two launches of the demo agent draw the same charts.

use std::f64::consts::TAU;

fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// A value in `[0, 1)` fixed by `seed` and `x`.
pub fn unit(seed: u64, x: u64) -> f64 {
    (mix(seed ^ mix(x)) >> 11) as f64 / (1u64 << 53) as f64
}

/// A slow wave with a faster harmonic and second-level noise around `base`,
/// never below zero.
#[derive(Debug, Clone, Copy)]
pub struct Signal {
    pub seed: u64,
    pub base: f64,
    pub amp: f64,
    pub period_s: f64,
}

impl Signal {
    pub const fn new(seed: u64, base: f64, amp: f64, period_s: f64) -> Self {
        Self {
            seed,
            base,
            amp,
            period_s,
        }
    }

    pub fn at(&self, ts_unix_ms: i64) -> f64 {
        let seconds = ts_unix_ms as f64 / 1_000.0;
        let phase = unit(self.seed, 0) * TAU;
        let slow = (seconds / self.period_s * TAU + phase).sin();
        let fast = (seconds / (self.period_s / 3.7) * TAU + phase * 1.7).sin() * 0.35;
        let noise = (unit(self.seed, (ts_unix_ms / 1_000) as u64) - 0.5) * 0.3;
        (self.base + self.amp * (slow + fast + noise)).max(0.0)
    }

    /// [`Self::at`] clamped to `0..=100`.
    pub fn percent_at(&self, ts_unix_ms: i64) -> f64 {
        self.at(ts_unix_ms).min(100.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_instant_gives_the_same_value() {
        let signal = Signal::new(7, 40.0, 20.0, 90.0);
        assert_eq!(signal.at(1_700_000_000_000), signal.at(1_700_000_000_000));
        assert_ne!(signal.at(1_700_000_000_000), signal.at(1_700_000_030_000));
    }

    #[test]
    fn values_stay_in_range() {
        let signal = Signal::new(3, 5.0, 30.0, 40.0);
        for step in 0..500 {
            let value = signal.percent_at(1_700_000_000_000 + step * 7_000);
            assert!((0.0..=100.0).contains(&value));
        }
    }
}
