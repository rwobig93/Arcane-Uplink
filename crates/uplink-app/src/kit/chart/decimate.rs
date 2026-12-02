use uplink_proto::query::{TimeRange, UnixMs};

/// A decimated line vertex in plot pixels (x from the plot's left edge), or a break.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Sample {
    At { x: f32, value: f32 },
    Gap,
}

#[derive(Debug, Clone, Copy)]
struct Kept {
    index: usize,
    x: f32,
    value: f32,
}

/// First, min, max and last sample of one pixel column.
#[derive(Debug, Default)]
struct Column {
    id: i64,
    first: Option<Kept>,
    last: Option<Kept>,
    min: Option<Kept>,
    max: Option<Kept>,
}

impl Column {
    fn add(&mut self, kept: Kept) {
        self.first.get_or_insert(kept);
        self.last = Some(kept);
        if self.min.is_none_or(|m| kept.value < m.value) {
            self.min = Some(kept);
        }
        if self.max.is_none_or(|m| kept.value > m.value) {
            self.max = Some(kept);
        }
    }

    fn flush(&mut self, out: &mut Vec<Sample>) {
        let mut kept: Vec<Kept> = [self.first, self.min, self.max, self.last]
            .into_iter()
            .flatten()
            .collect();
        kept.sort_by_key(|k| k.index);
        kept.dedup_by_key(|k| k.index);
        out.extend(kept.into_iter().map(|k| Sample::At {
            x: k.x,
            value: k.value,
        }));
        *self = Self::default();
    }

    fn is_empty(&self) -> bool {
        self.first.is_none()
    }
}

/// Min/max-per-pixel-column reduction for line and area series.
///
/// Each pixel column keeps its first, lowest, highest and last sample in original order, so
/// spikes survive at any zoom while the vertex count stays near four per column. A `None`
/// value always produces a [`Sample::Gap`], even inside a column, so missing data is never
/// bridged or drawn as zero.
#[derive(Debug, Clone, Copy)]
pub struct Decimator {
    start: UnixMs,
    span_ms: f64,
    width: f32,
}

impl Decimator {
    pub fn new(window: TimeRange, width_px: f32) -> Self {
        Self {
            start: window.start_unix_ms,
            span_ms: window.duration_ms().max(1) as f64,
            width: width_px.max(1.0),
        }
    }

    pub fn x_px(&self, ms: UnixMs) -> f32 {
        ((ms - self.start) as f64 / self.span_ms * f64::from(self.width)) as f32
    }

    pub fn ms_at(&self, x_px: f32) -> UnixMs {
        self.start + (f64::from(x_px) / f64::from(self.width) * self.span_ms).round() as UnixMs
    }

    /// Reduces the samples at `xs[range]`; `values` is indexed like `xs`.
    pub fn run(
        &self,
        xs: &[UnixMs],
        values: &[Option<f32>],
        range: std::ops::Range<usize>,
    ) -> Vec<Sample> {
        let mut out = Vec::new();
        let mut column = Column::default();
        for index in range {
            let Some(value) = values.get(index).copied().flatten() else {
                if !column.is_empty() {
                    column.flush(&mut out);
                }
                if matches!(out.last(), Some(Sample::At { .. })) {
                    out.push(Sample::Gap);
                }
                continue;
            };
            let x = self.x_px(xs[index]);
            let id = x.floor() as i64;
            if !column.is_empty() && column.id != id {
                column.flush(&mut out);
            }
            column.id = id;
            column.add(Kept { index, x, value });
        }
        if !column.is_empty() {
            column.flush(&mut out);
        }
        if matches!(out.last(), Some(Sample::Gap)) {
            out.pop();
        }
        out
    }
}

/// How many points a chart of a given pixel width can usefully show.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointCountOptions {
    /// Horizontal pixels per point below which points become indistinguishable.
    pub min_px_per_point: f32,
    /// Floor regardless of width; a line needs two points.
    pub min_points: u32,
    /// Ceiling regardless of width, such as a source's retention.
    pub max_points: Option<u32>,
}

impl Default for PointCountOptions {
    fn default() -> Self {
        Self {
            min_px_per_point: 2.0,
            min_points: 2,
            max_points: None,
        }
    }
}

impl PointCountOptions {
    /// Points worth requesting for `pixel_width`; an unmeasured (non-positive or non-finite)
    /// width returns `min_points`.
    pub fn point_count(&self, pixel_width: f32) -> u32 {
        if !pixel_width.is_finite() || pixel_width <= 0.0 {
            return self.min_points;
        }
        let raw = (pixel_width / self.min_px_per_point).floor() as u32;
        raw.max(self.min_points)
            .min(self.max_points.unwrap_or(u32::MAX))
    }
}

/// [`PointCountOptions::point_count`] with the given options.
pub fn point_count_from_pixel_width(pixel_width: f32, options: &PointCountOptions) -> u32 {
    options.point_count(pixel_width)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn points(samples: &[Sample]) -> Vec<(f32, f32)> {
        samples
            .iter()
            .filter_map(|s| match *s {
                Sample::At { x, value } => Some((x, value)),
                Sample::Gap => None,
            })
            .collect()
    }

    #[test]
    fn keeps_extremes_per_pixel_column() {
        let n = 10_000;
        let xs: Vec<i64> = (0..n).collect();
        let values: Vec<Option<f32>> = (0..n)
            .map(|i| Some(((i as f32) * 0.37).sin() * 10.0 + if i % 997 == 0 { 50.0 } else { 0.0 }))
            .collect();
        let dec = Decimator::new(TimeRange::new(0, n), 100.0);
        let out = dec.run(&xs, &values, 0..n as usize);
        assert!(out.len() <= 4 * 101, "{} vertices", out.len());

        for column in 0..100 {
            let in_column = |x: f32| x.floor() as i64 == column;
            let raw: Vec<f32> = (0..n as usize)
                .filter(|&i| in_column(dec.x_px(xs[i])))
                .filter_map(|i| values[i])
                .collect();
            if raw.is_empty() {
                continue;
            }
            let kept: Vec<f32> = points(&out)
                .into_iter()
                .filter(|(x, _)| in_column(*x))
                .map(|(_, v)| v)
                .collect();
            let max = raw.iter().copied().fold(f32::MIN, f32::max);
            let min = raw.iter().copied().fold(f32::MAX, f32::min);
            assert!(kept.contains(&max), "column {column} lost its max");
            assert!(kept.contains(&min), "column {column} lost its min");
            assert!(kept.len() <= 4);
        }
    }

    #[test]
    fn gaps_survive_decimation() {
        let n = 5_000_usize;
        let xs: Vec<i64> = (0..n as i64).collect();
        let values: Vec<Option<f32>> = (0..n)
            .map(|i| {
                if (2_000..2_010).contains(&i) {
                    None
                } else {
                    Some(1.0)
                }
            })
            .collect();
        let dec = Decimator::new(TimeRange::new(0, n as i64), 50.0);
        let out = dec.run(&xs, &values, 0..n);
        let gaps = out.iter().filter(|s| matches!(s, Sample::Gap)).count();
        assert_eq!(gaps, 1);
        let gap_at = out.iter().position(|s| *s == Sample::Gap).unwrap();
        let Sample::At { x: before, .. } = out[gap_at - 1] else {
            panic!("gap must follow a point")
        };
        let Sample::At { x: after, .. } = out[gap_at + 1] else {
            panic!("gap must precede a point")
        };
        assert!(before < dec.x_px(2_000) && after >= dec.x_px(2_010));
        assert!(
            points(&out).iter().all(|(_, v)| *v == 1.0),
            "gap drawn as a value"
        );
    }

    #[test]
    fn gap_inside_one_column_still_breaks_the_line() {
        let xs = [0, 1, 2];
        let values = [Some(1.0), None, Some(3.0)];
        let out = Decimator::new(TimeRange::new(0, 1_000), 10.0).run(&xs, &values, 0..3);
        assert_eq!(out.len(), 3);
        assert_eq!(out[1], Sample::Gap);
    }

    #[test]
    fn leading_and_trailing_gaps_are_dropped() {
        let xs = [0, 10, 20, 30];
        let values = [None, Some(1.0), Some(2.0), None];
        let out = Decimator::new(TimeRange::new(0, 40), 40.0).run(&xs, &values, 0..4);
        assert!(out.iter().all(|s| matches!(s, Sample::At { .. })));
        assert_eq!(out.len(), 2);
    }

    // Cases ported from pointCountFromPixelWidth.test.ts.
    #[test]
    fn point_count_divides_by_min_px_per_point() {
        let d = PointCountOptions::default();
        assert_eq!(point_count_from_pixel_width(600.0, &d), 300);
        let three = PointCountOptions {
            min_px_per_point: 3.0,
            ..d
        };
        assert_eq!(point_count_from_pixel_width(600.0, &three), 200);
    }

    #[test]
    fn point_count_floors_at_min_points() {
        let d = PointCountOptions::default();
        assert_eq!(point_count_from_pixel_width(1.0, &d), 2);
        assert_eq!(point_count_from_pixel_width(0.0, &d), 2);
        let ten = PointCountOptions {
            min_points: 10,
            ..d
        };
        assert_eq!(point_count_from_pixel_width(1.0, &ten), 10);
    }

    #[test]
    fn point_count_caps_at_max_points() {
        let capped = PointCountOptions {
            max_points: Some(500),
            ..PointCountOptions::default()
        };
        assert_eq!(point_count_from_pixel_width(10_000.0, &capped), 500);
    }

    #[test]
    fn point_count_unmeasured_width_returns_min_points() {
        let d = PointCountOptions::default();
        assert_eq!(point_count_from_pixel_width(0.0, &d), 2);
        assert_eq!(point_count_from_pixel_width(-50.0, &d), 2);
        assert_eq!(point_count_from_pixel_width(f32::NAN, &d), 2);
    }

    #[test]
    fn point_count_spike_worst_case() {
        let recommended = point_count_from_pixel_width(300.0, &PointCountOptions::default());
        assert!(recommended < 3600);
        assert_eq!(recommended, 150);
    }
}
