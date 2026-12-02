//! Rolling time-windowed sample buffer behind each gauge's sparkline.

/// Window kept for the gauge sparklines.
pub const WINDOW_MS: i64 = 5 * 60_000;

/// `(unix ms, value)` samples, ascending by time, one per timestamp.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SparkBuffer {
    points: Vec<(i64, f32)>,
}

impl SparkBuffer {
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub fn clear(&mut self) {
        self.points.clear();
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn values(&self) -> Vec<Option<f32>> {
        self.points.iter().map(|&(_, v)| Some(v)).collect()
    }

    /// Adds a live sample, replacing any sample at the same timestamp. Returns `true` when it
    /// is newer than everything buffered, i.e. the sparkline should slide rather than redraw.
    pub fn push(&mut self, ts: i64, value: f32) -> bool {
        let appended = self.points.last().is_none_or(|&(last, _)| ts > last);
        self.merge(&[(ts, value)], true);
        appended
    }

    /// Back-fills stored history. Samples already buffered win a timestamp collision: a live
    /// sample is at least as fresh as a downsampled stored one.
    pub fn seed(&mut self, seed: &[(i64, f32)]) {
        self.merge(seed, false);
    }

    fn merge(&mut self, incoming: &[(i64, f32)], incoming_wins: bool) {
        for &(ts, value) in incoming {
            match self.points.binary_search_by_key(&ts, |&(t, _)| t) {
                Ok(i) => {
                    if incoming_wins {
                        self.points[i].1 = value;
                    }
                }
                Err(i) => self.points.insert(i, (ts, value)),
            }
        }
        self.evict();
    }

    /// Drops samples older than the window, measured from the newest sample rather than the
    /// wall clock.
    fn evict(&mut self) {
        let Some(&(latest, _)) = self.points.last() else {
            return;
        };
        let cutoff = latest - WINDOW_MS;
        let keep_from = self.points.partition_point(|&(ts, _)| ts < cutoff);
        self.points.drain(..keep_from);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_points_land_in_the_buffer() {
        let mut buffer = SparkBuffer::default();
        assert!(buffer.is_empty());
        buffer.seed(&[(900_000, 10.0), (950_000, 20.0)]);
        assert_eq!(buffer.values(), vec![Some(10.0), Some(20.0)]);
    }

    #[test]
    fn a_live_sample_replaces_the_same_timestamp() {
        let mut buffer = SparkBuffer::default();
        buffer.seed(&[(1_000_000, 1.0)]);
        assert!(!buffer.push(1_000_000, 2.0));
        assert_eq!(buffer.values(), vec![Some(2.0)]);
    }

    #[test]
    fn a_seed_never_overwrites_a_live_sample() {
        let mut buffer = SparkBuffer::default();
        buffer.push(1_000_000, 2.0);
        buffer.seed(&[(1_000_000, 9.0), (990_000, 5.0)]);
        assert_eq!(buffer.values(), vec![Some(5.0), Some(2.0)]);
    }

    #[test]
    fn samples_outside_the_window_are_evicted_by_time() {
        let mut buffer = SparkBuffer::default();
        buffer.seed(&[(0, 1.0)]);
        assert_eq!(buffer.len(), 1);
        assert!(buffer.push(WINDOW_MS + 50, 2.0));
        assert_eq!(buffer.values(), vec![Some(2.0)]);
    }

    #[test]
    fn samples_stay_sorted_when_a_seed_arrives_late() {
        let mut buffer = SparkBuffer::default();
        buffer.push(2_000, 3.0);
        buffer.seed(&[(1_000, 1.0), (1_500, 2.0)]);
        assert_eq!(buffer.values(), vec![Some(1.0), Some(2.0), Some(3.0)]);
    }
}
