//! A tile sparkline's fixed-length time window.
//!
//! Readings are keyed by the snapshot's own timestamp (never the wall clock). The plotted
//! window always spans `window_ms`: the left edge is anchored by a `None` point and every hole
//! longer than [`GAP_SECONDS`] is marked by a `None`, so unknown stretches are gaps, never a
//! zero line. [`TileHistory::slots`] projects the window onto one-second slots for the kit
//! sparkline, which spaces points evenly.

/// Broadcast cadence and stored sample spacing.
pub const SAMPLE_INTERVAL_SECONDS: f64 = 1.0;
/// A hole longer than this is a real hole (agent down, widget closed, nothing stored) and is
/// drawn as a break rather than a segment joining two distant readings.
pub const GAP_SECONDS: f64 = 3.0;
/// Window every tile plots; matches the window the host seeds.
pub const SPARKLINE_WINDOW_MS: i64 = 5 * 60_000;

/// One reading at the snapshot time it was reported (Unix ms).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SparklineSample {
    pub ts: i64,
    pub value: f64,
}

/// Stored history for one tile, columnar and already on the tile's display scale.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SparklineSeed {
    pub ts: Vec<i64>,
    pub values: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TileHistory {
    seconds: Vec<f64>,
    values: Vec<Option<f64>>,
    samples: usize,
}

impl TileHistory {
    /// Real readings plotted; the anchor and gap markers do not count.
    pub fn len(&self) -> usize {
        self.samples
    }

    pub fn is_empty(&self) -> bool {
        self.samples == 0
    }

    /// The plotted window: x in seconds and the values, `None` for anchor and gap markers.
    pub fn data(&self) -> (&[f64], &[Option<f64>]) {
        (&self.seconds, &self.values)
    }

    /// Appends `sample` and drops what fell out of the window before it. Returns `false`
    /// (and changes nothing) for a sample that is not newer than the newest reading.
    pub fn append(&mut self, sample: SparklineSample, window_ms: i64) -> bool {
        let seconds = sample.ts as f64 / 1000.0;
        if self.seconds.last().is_some_and(|newest| seconds <= *newest) {
            return false;
        }
        *self = Self::window(&self.seconds, &self.values, Some(sample), window_ms);
        true
    }

    /// Merges stored history into the window. Buffered readings win over a seed point with the
    /// same timestamp. Returns `false` for an empty seed.
    pub fn merge(&mut self, seed: &SparklineSeed, window_ms: i64) -> bool {
        if seed.ts.is_empty() {
            return false;
        }
        let mut seconds = Vec::with_capacity(seed.ts.len() + self.seconds.len());
        let mut values = Vec::with_capacity(seconds.capacity());
        let (mut s, mut b) = (0, 0);
        let count = seed.ts.len().min(seed.values.len());
        while s < count || b < self.seconds.len() {
            // Gap markers are not readings; `window` re-derives the ones still needed.
            if b < self.seconds.len() && self.values[b].is_none() {
                b += 1;
                continue;
            }
            let seed_x = if s < count {
                seed.ts[s] as f64 / 1000.0
            } else {
                f64::INFINITY
            };
            let buffered_x = self.seconds.get(b).copied().unwrap_or(f64::INFINITY);
            if buffered_x <= seed_x {
                if buffered_x == seed_x {
                    s += 1;
                }
                seconds.push(buffered_x);
                values.push(self.values[b]);
                b += 1;
            } else {
                seconds.push(seed_x);
                values.push(Some(seed.values[s]));
                s += 1;
            }
        }
        *self = Self::window(&seconds, &values, None, window_ms);
        true
    }

    /// Rebuilds the window from sorted readings: drops what fell out, re-derives the anchor and
    /// gap markers, and appends `extra` when given.
    fn window(
        seconds: &[f64],
        values: &[Option<f64>],
        extra: Option<SparklineSample>,
        window_ms: i64,
    ) -> Self {
        let buffered = seconds.last().copied();
        let Some(newest) = extra.map(|e| e.ts as f64 / 1000.0).or(buffered) else {
            return Self::default();
        };
        let start = newest - window_ms as f64 / 1000.0;
        let mut out = Self::default();
        let mut previous: Option<f64> = None;
        let mut push = |out: &mut Self, x: f64, value: f64| {
            match previous {
                None if x > start => {
                    out.seconds.push(start);
                    out.values.push(None);
                }
                Some(prev) if x - prev > GAP_SECONDS => {
                    out.seconds.push(prev + SAMPLE_INTERVAL_SECONDS);
                    out.values.push(None);
                }
                _ => {}
            }
            out.seconds.push(x);
            out.values.push(Some(value));
            previous = Some(x);
            out.samples += 1;
        };
        for (x, value) in seconds.iter().zip(values) {
            if let Some(value) = value {
                if *x >= start {
                    push(&mut out, *x, *value);
                }
            }
        }
        if let Some(extra) = extra {
            push(&mut out, extra.ts as f64 / 1000.0, extra.value);
        }
        out
    }

    /// The readings as evenly spaced one-second slots, newest last, at most `capacity` long.
    /// Short holes (up to [`GAP_SECONDS`]) are bridged by interpolation, as the time-based
    /// chart joins them; longer holes become `None` slots.
    pub fn slots(&self, capacity: usize) -> Vec<Option<f32>> {
        let mut out: Vec<Option<f32>> = Vec::new();
        let mut previous: Option<(f64, f64)> = None;
        for (x, value) in self.seconds.iter().zip(&self.values) {
            let Some(value) = value else { continue };
            if let Some(prev) = previous {
                out.extend(bridge(prev, (*x, *value), capacity));
            }
            out.push(Some(*value as f32));
            previous = Some((*x, *value));
        }
        let excess = out.len().saturating_sub(capacity);
        out.drain(..excess);
        out
    }

    /// The slots a new newest reading adds after the previous newest one: the bridge across the
    /// hole between them, then the reading itself.
    pub fn slots_after(&self, previous: Option<(f64, f64)>, capacity: usize) -> Vec<Option<f32>> {
        let Some((x, Some(value))) = self
            .seconds
            .last()
            .copied()
            .zip(self.values.last().copied())
        else {
            return Vec::new();
        };
        let mut out = previous.map_or_else(Vec::new, |prev| bridge(prev, (x, value), capacity));
        out.push(Some(value as f32));
        out
    }

    /// The newest reading as `(seconds, value)`.
    pub fn newest(&self) -> Option<(f64, f64)> {
        self.seconds
            .iter()
            .zip(&self.values)
            .rev()
            .find_map(|(x, v)| v.map(|v| (*x, v)))
    }
}

/// Slots strictly between two readings.
fn bridge(from: (f64, f64), to: (f64, f64), capacity: usize) -> Vec<Option<f32>> {
    let dt = to.0 - from.0;
    let steps = (dt / SAMPLE_INTERVAL_SECONDS).round().max(1.0) as usize;
    let missing = (steps - 1).min(capacity);
    if dt > GAP_SECONDS {
        return vec![None; missing.max(1)];
    }
    (1..=missing)
        .map(|i| {
            let t = i as f64 / steps as f64;
            Some((from.1 + (to.1 - from.1) * t) as f32)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW_MS: i64 = 60_000;
    const NOW_MS: i64 = 600_000;

    fn sample(ts: i64, value: f64) -> SparklineSample {
        SparklineSample { ts, value }
    }

    fn sparkline(samples: &[SparklineSample]) -> TileHistory {
        let mut history = TileHistory::default();
        for s in samples {
            history.append(*s, WINDOW_MS);
        }
        history
    }

    fn data(history: &TileHistory) -> (Vec<f64>, Vec<Option<f64>>) {
        let (x, y) = history.data();
        (x.to_vec(), y.to_vec())
    }

    #[test]
    fn plots_seconds_and_values() {
        let chart = sparkline(&[sample(NOW_MS, 5.0), sample(NOW_MS + 1_000, 7.0)]);
        assert_eq!(
            data(&chart),
            (vec![541.0, 600.0, 601.0], vec![None, Some(5.0), Some(7.0)])
        );
        assert_eq!(chart.len(), 2);
    }

    #[test]
    fn spans_the_whole_window_from_the_first_reading() {
        let chart = sparkline(&[sample(NOW_MS, 5.0)]);
        assert_eq!(data(&chart), (vec![540.0, 600.0], vec![None, Some(5.0)]));
        assert_eq!(chart.len(), 1);
    }

    #[test]
    fn drops_old_samples_and_breaks_the_line_across_the_hole() {
        let mut chart = sparkline(&[sample(NOW_MS, 1.0), sample(NOW_MS + 30_000, 2.0)]);
        chart.append(sample(NOW_MS + 90_000, 3.0), WINDOW_MS);
        assert_eq!(
            data(&chart),
            (vec![630.0, 631.0, 690.0], vec![Some(2.0), None, Some(3.0)])
        );
        assert_eq!(chart.len(), 2);
    }

    #[test]
    fn repeated_or_out_of_order_samples_change_nothing() {
        let mut chart = sparkline(&[sample(NOW_MS, 1.0), sample(NOW_MS + 1_000, 2.0)]);
        let before = chart.clone();
        assert!(!chart.append(sample(NOW_MS + 1_000, 9.0), WINDOW_MS));
        assert!(!chart.append(sample(NOW_MS - 1_000, 9.0), WINDOW_MS));
        assert!(!chart.merge(&SparklineSeed::default(), WINDOW_MS));
        assert_eq!(chart, before);
    }

    #[test]
    fn starts_empty() {
        let empty = TileHistory::default();
        assert_eq!(empty.len(), 0);
        assert_eq!(data(&empty), (vec![], vec![]));
        assert!(empty.slots(10).is_empty());
    }

    #[test]
    fn merged_seed_keeps_the_live_value_on_a_shared_timestamp() {
        let seed = SparklineSeed {
            ts: vec![NOW_MS - 3_000, NOW_MS - 2_000, NOW_MS - 1_000, NOW_MS],
            values: vec![1.0, 2.0, 3.0, 99.0],
        };
        let mut chart = sparkline(&[sample(NOW_MS, 5.0)]);
        chart.merge(&seed, WINDOW_MS);
        assert_eq!(
            data(&chart),
            (
                vec![540.0, 597.0, 598.0, 599.0, 600.0],
                vec![None, Some(1.0), Some(2.0), Some(3.0), Some(5.0)]
            )
        );
        assert_eq!(chart.len(), 4);
    }

    #[test]
    fn the_stretch_between_seed_and_live_readings_is_a_gap() {
        let seed = SparklineSeed {
            ts: vec![NOW_MS - 60_000, NOW_MS - 59_000, NOW_MS - 58_000],
            values: vec![1.0, 2.0, 3.0],
        };
        let mut chart = sparkline(&[sample(NOW_MS, 5.0)]);
        chart.merge(&seed, WINDOW_MS);
        assert_eq!(
            data(&chart),
            (
                vec![540.0, 541.0, 542.0, 543.0, 600.0],
                vec![Some(1.0), Some(2.0), Some(3.0), None, Some(5.0)]
            )
        );
    }

    #[test]
    fn seeded_points_outside_the_window_are_evicted() {
        let seed = SparklineSeed {
            ts: vec![NOW_MS - 120_000, NOW_MS - 30_000],
            values: vec![1.0, 2.0],
        };
        let mut chart = sparkline(&[sample(NOW_MS, 5.0)]);
        chart.merge(&seed, WINDOW_MS);
        assert_eq!(
            data(&chart),
            (
                vec![540.0, 570.0, 571.0, 600.0],
                vec![None, Some(2.0), None, Some(5.0)]
            )
        );
    }

    #[test]
    fn a_late_seed_merges_then_live_readings_keep_appending() {
        let mut chart = sparkline(&[sample(NOW_MS, 3.0)]);
        chart.merge(
            &SparklineSeed {
                ts: vec![NOW_MS - 2_000, NOW_MS - 1_000],
                values: vec![1.0, 2.0],
            },
            WINDOW_MS,
        );
        assert_eq!(
            data(&chart),
            (
                vec![540.0, 598.0, 599.0, 600.0],
                vec![None, Some(1.0), Some(2.0), Some(3.0)]
            )
        );
        chart.append(sample(NOW_MS + 1_000, 4.0), WINDOW_MS);
        assert_eq!(
            data(&chart),
            (
                vec![541.0, 598.0, 599.0, 600.0, 601.0],
                vec![None, Some(1.0), Some(2.0), Some(3.0), Some(4.0)]
            )
        );
        assert_eq!(chart.len(), 4);
    }

    #[test]
    fn slots_bridge_short_holes_and_break_long_ones_never_with_zero() {
        let chart = sparkline(&[
            sample(NOW_MS, 10.0),
            sample(NOW_MS + 2_000, 20.0),
            sample(NOW_MS + 10_000, 30.0),
        ]);
        assert_eq!(
            chart.slots(100),
            vec![
                Some(10.0),
                Some(15.0),
                Some(20.0),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(30.0)
            ]
        );
        assert_eq!(chart.slots(3), vec![None, None, Some(30.0)]);
    }

    #[test]
    fn slots_after_cover_the_hole_since_the_previous_newest() {
        let mut chart = sparkline(&[sample(NOW_MS, 10.0)]);
        let previous = chart.newest();
        chart.append(sample(NOW_MS + 1_000, 12.0), WINDOW_MS);
        assert_eq!(chart.slots_after(previous, 10), vec![Some(12.0)]);
        let previous = chart.newest();
        chart.append(sample(NOW_MS + 6_000, 14.0), WINDOW_MS);
        assert_eq!(
            chart.slots_after(previous, 10),
            vec![None, None, None, None, Some(14.0)]
        );
        assert_eq!(chart.slots_after(None, 10), vec![Some(14.0)]);
    }
}
