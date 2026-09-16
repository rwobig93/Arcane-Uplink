//! Largest-Triangle-Three-Buckets (LTTB) downsampling.
//!
//! Written in-house rather than pulling in the `lttb` crate (0.2.0, last
//! published 2019, essentially unmaintained) or `minmaxlttb`/`downsample-oxide`
//! (both far newer than this crate needs and pull in extra dependencies for
//! an algorithm that is ~40 lines). This is a straightforward port of the
//! reference algorithm from Sveinn Steinarsson's 2013 thesis "Downsampling
//! Time Series for Visual Representation", operating directly on
//! [`crate::query::Point`] so no intermediate allocation/copy is needed.

use crate::query::Point;

/// Downsamples `data` to (approximately) `threshold` points using LTTB,
/// always preserving the first and last point. Returns `data` unchanged if
/// it already has `threshold` or fewer points (there is nothing to drop).
pub fn lttb(data: &[Point], threshold: usize) -> Vec<Point> {
    if threshold >= data.len() || threshold < 3 {
        return data.to_vec();
    }

    let mut sampled = Vec::with_capacity(threshold);
    sampled.push(data[0]);

    // Bucket size for the *sampling* buckets (excludes the fixed first/last
    // points), matching the reference implementation.
    let bucket_size = (data.len() - 2) as f64 / (threshold - 2) as f64;
    let mut a = 0usize;

    for i in 0..(threshold - 2) {
        // Average point of the *next* bucket, used as one triangle vertex.
        let avg_range_start = ((i + 1) as f64 * bucket_size) as usize + 1;
        let avg_range_end = (((i + 2) as f64 * bucket_size) as usize + 1).min(data.len());

        let mut avg_x = 0f64;
        let mut avg_y = 0f64;
        let avg_range_len = (avg_range_end - avg_range_start) as f64;
        for point in &data[avg_range_start..avg_range_end] {
            avg_x += point.ts_unix_ms as f64;
            avg_y += point.value;
        }
        avg_x /= avg_range_len;
        avg_y /= avg_range_len;

        // Candidate range for this bucket's chosen point.
        let range_offset = (i as f64 * bucket_size) as usize + 1;
        let range_to = ((i + 1) as f64 * bucket_size) as usize + 1;

        let point_a_x = data[a].ts_unix_ms as f64;
        let point_a_y = data[a].value;

        let mut max_area = -1f64;
        let mut max_area_index = range_offset;
        for (idx, point) in data.iter().enumerate().take(range_to).skip(range_offset) {
            let area = ((point_a_x - avg_x) * (point.value - point_a_y)
                - (point_a_x - point.ts_unix_ms as f64) * (avg_y - point_a_y))
                .abs()
                * 0.5;
            if area > max_area {
                max_area = area;
                max_area_index = idx;
            }
        }

        sampled.push(data[max_area_index]);
        a = max_area_index;
    }

    sampled.push(data[data.len() - 1]);
    sampled
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series(values: &[f64]) -> Vec<Point> {
        values
            .iter()
            .enumerate()
            .map(|(i, &value)| Point {
                ts_unix_ms: i as i64 * 1000,
                value,
            })
            .collect()
    }

    #[test]
    fn returns_input_unchanged_when_already_at_or_below_threshold() {
        let data = series(&[1.0, 2.0, 3.0]);
        assert_eq!(lttb(&data, 10), data);
        assert_eq!(lttb(&data, 3), data);
    }

    #[test]
    fn downsamples_to_exactly_the_requested_point_count() {
        let data = series(&(0..1000).map(|i| (i as f64).sin()).collect::<Vec<_>>());
        let out = lttb(&data, 50);
        assert_eq!(out.len(), 50);
    }

    #[test]
    fn always_preserves_the_first_and_last_point() {
        let data = series(&(0..500).map(|i| i as f64 * 0.5).collect::<Vec<_>>());
        let out = lttb(&data, 25);
        assert_eq!(out.first(), data.first());
        assert_eq!(out.last(), data.last());
    }

    #[test]
    fn keeps_a_prominent_spike_rather_than_flat_neighbours() {
        // Flat baseline with a single sharp spike in the middle - LTTB
        // should retain a point at (or immediately next to) the spike
        // rather than only picking evenly-spaced flat points around it.
        let mut values = vec![0.0; 300];
        values[150] = 100.0;
        let data = series(&values);

        let out = lttb(&data, 20);
        let contains_spike = out.iter().any(|p| p.value > 50.0);
        assert!(
            contains_spike,
            "expected LTTB to retain the spike, got {out:?}"
        );
    }
}
