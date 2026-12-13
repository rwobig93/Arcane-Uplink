//! One History chart and the stored series plotted on it: a single series, or several like
//! series (such as the per-core CPU load) sharing one chart, axis and legend.

use std::collections::HashMap;

use uplink_proto::query::{SeriesPoint, TimeRange};
use uplink_proto::resources::{ResourceMetric, SeriesDescriptor, SeriesHistory, SeriesKey};

use super::groups::is_network_rate_metric;
use crate::config::NetworkRateUnit;
use crate::features::resources::live::client::Failure;
use crate::features::resources::live::labels::{metric_label, series_label, series_label_for};
use crate::format::units::{format_resource_history_value, metric_panel_title, scale_metric_unit};
use crate::kit::chart::{
    ChartData, ChartKind, ChartState, Series, TooltipOrder, ValueFormat, YAxis,
};
use crate::motion::{Animate, MotionClock};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Loading,
    Ready,
    Unavailable(String),
    Failed,
}

/// The series a chart plots, and whether they share it as a combined chart.
#[derive(Debug, Clone, PartialEq)]
pub struct ChartSpec {
    pub members: Vec<SeriesDescriptor>,
    pub combined: bool,
}

impl ChartSpec {
    pub fn single(descriptor: SeriesDescriptor) -> Self {
        Self {
            members: vec![descriptor],
            combined: false,
        }
    }

    pub fn combined(members: Vec<SeriesDescriptor>) -> Self {
        Self {
            members,
            combined: true,
        }
    }

    /// Identity of the chart across reloads of the series list.
    pub fn id(&self) -> Vec<SeriesKey> {
        self.members.iter().map(|d| d.key.clone()).collect()
    }
}

/// One plotted series with its own request bookkeeping.
#[derive(Debug)]
struct Member {
    key: SeriesKey,
    label: String,
    points: Vec<SeriesPoint>,
    status: Status,
    /// Generation of the request last sent for this series.
    requested: Option<u64>,
}

#[derive(Debug)]
pub struct ChartGroup {
    id: Vec<SeriesKey>,
    title: String,
    metric: ResourceMetric,
    unit: Option<String>,
    display_unit: Option<String>,
    members: Vec<Member>,
    chart: ChartState,
    /// Lowercase text the filter looks through: titles and every member's labels.
    search: String,
    /// Search text of the per-app chart beside this one, so the filter keeps the pair together.
    companion_search: String,
}

impl ChartGroup {
    pub fn new(spec: &ChartSpec) -> Self {
        let first = &spec.members[0];
        let metric = first.key.metric;
        let y_axis = match metric {
            ResourceMetric::TemperatureCelsius | ResourceMetric::CpuFrequencyMhz => YAxis::Auto,
            _ => YAxis::AutoFromZero,
        };
        let unit = Some(first.unit.clone()).filter(|u| !u.is_empty());
        let title = if spec.combined {
            combined_title(metric)
        } else {
            series_label(&first.key)
        };
        let members = spec
            .members
            .iter()
            .map(|d| Member {
                key: d.key.clone(),
                label: if spec.combined {
                    member_label(&d.key)
                } else {
                    title.clone()
                },
                points: Vec::new(),
                status: Status::Loading,
                requested: None,
            })
            .collect();
        let tooltip_order = if spec.combined {
            TooltipOrder::ValueDesc
        } else {
            TooltipOrder::Series
        };
        let mut group = Self {
            id: spec.id(),
            display_unit: unit.clone(),
            unit,
            title,
            metric,
            members,
            chart: ChartState::new(ChartKind::Line)
                .with_y_axis(y_axis)
                .with_tooltip_order(tooltip_order)
                .with_value_format(ValueFormat::new(|v| {
                    format_resource_history_value(f64::from(v))
                })),
            search: String::new(),
            companion_search: String::new(),
        };
        group.refresh_search();
        group
    }

    /// Names a single waiting series as an estimate (Windows) or not.
    pub fn set_estimate(&mut self, estimate: bool) {
        if self.members.len() != 1 {
            return;
        }
        let title = series_label_for(&self.members[0].key, estimate);
        if self.title != title {
            self.members[0].label.clone_from(&title);
            self.title = title;
            self.refresh_search();
        }
    }

    pub fn metric(&self) -> ResourceMetric {
        self.metric
    }

    /// Lets the filter match this chart by the per-app chart beside it.
    pub fn set_companion_search(&mut self, text: &str) {
        if self.companion_search != text {
            self.companion_search = text.to_owned();
            self.refresh_search();
        }
    }

    pub fn member_count(&self) -> usize {
        self.members.len()
    }

    pub fn member_key(&self, member: usize) -> Option<&SeriesKey> {
        self.members.get(member).map(|m| &m.key)
    }

    /// Whether the chart plots several series, so its legend gets All and None buttons.
    pub fn is_combined(&self) -> bool {
        self.members.len() > 1
    }

    pub fn chart(&self) -> &ChartState {
        &self.chart
    }

    pub fn chart_mut(&mut self) -> &mut ChartState {
        &mut self.chart
    }

    /// Loading while any series waits for its first reply; otherwise ready as soon as one series
    /// has data, else the first failure.
    pub fn status(&self) -> Status {
        if self.members.iter().any(|m| m.status == Status::Loading) {
            return Status::Loading;
        }
        if self.members.iter().any(|m| m.status == Status::Ready) {
            return Status::Ready;
        }
        self.members
            .iter()
            .map(|m| m.status.clone())
            .find(|s| matches!(s, Status::Unavailable(_)))
            .unwrap_or(Status::Failed)
    }

    /// Panel title: the label plus the unit the plotted numbers are in.
    pub fn panel_title(&self) -> String {
        metric_panel_title(&self.title, self.display_unit.as_deref())
    }

    /// Lowercase text the filter matches against.
    pub fn search_text(&self) -> &str {
        &self.search
    }

    pub fn has_points(&self) -> bool {
        self.members.iter().any(|m| !m.points.is_empty())
    }

    pub fn needs_load(&self, generation: u64, member: usize) -> bool {
        self.members
            .get(member)
            .is_some_and(|m| m.requested != Some(generation))
    }

    /// Marks a request as sent. Data already on screen stays until the reply replaces it.
    pub fn begin_load(&mut self, generation: u64, member: usize) {
        let Some(m) = self.members.get_mut(member) else {
            return;
        };
        m.requested = Some(generation);
        if m.points.is_empty() {
            m.status = Status::Loading;
        }
    }

    /// Stores a reply unless a newer request has superseded it.
    pub fn apply(
        &mut self,
        generation: u64,
        member: usize,
        result: Result<SeriesHistory, Failure>,
        window: TimeRange,
        rate: NetworkRateUnit,
        clock: &MotionClock,
    ) {
        let Some(m) = self.members.get_mut(member) else {
            return;
        };
        if m.requested != Some(generation) {
            return;
        }
        match result {
            Ok(history) => {
                m.points = history.points;
                m.status = Status::Ready;
                self.rebuild(window, rate, clock);
            }
            Err(failure) if failure.is_unavailable() => {
                m.status = Status::Unavailable(failure.message());
            }
            Err(_) => m.status = Status::Failed,
        }
    }

    /// Re-renders the stored points, for a new window or network rate unit. All members are
    /// scaled together so they share one unit.
    pub fn rebuild(&mut self, window: TimeRange, rate: NetworkRateUnit, clock: &MotionClock) {
        let raw: Vec<f64> = self
            .members
            .iter()
            .flat_map(|m| m.points.iter().map(|p| p.value))
            .collect();
        let scaled = scale_metric_unit(
            self.unit.as_deref(),
            &raw,
            is_network_rate_metric(self.metric).then_some(rate),
        );
        self.display_unit = scaled.unit;
        let mut offset = 0;
        let columns: Vec<Vec<(i64, f32)>> = self
            .members
            .iter()
            .map(|m| {
                let values = scaled.values.get(offset..).unwrap_or_default();
                offset += m.points.len();
                m.points
                    .iter()
                    .zip(values)
                    .map(|(p, v)| (p.ts_unix_ms, *v as f32))
                    .collect()
            })
            .collect();
        let (xs, values) = union_axis(&columns);
        let data_xs = xs.clone();
        let mut data = ChartData::new(xs);
        for (member, values) in self.members.iter().zip(values) {
            let values = fill_interior_gaps(&data_xs, &values);
            data = data.with_series(Series::new(member.label.clone(), values));
        }
        self.chart.set_data(data, clock);
        self.chart.set_window(Some(window), clock);
        self.refresh_search();
    }

    fn refresh_search(&mut self) {
        let mut text = self.panel_title();
        if self.is_combined() {
            for m in &self.members {
                text.push(' ');
                text.push_str(&m.label);
                text.push(' ');
                text.push_str(&series_label(&m.key));
            }
        }
        text.push(' ');
        text.push_str(&self.companion_search);
        self.search = text.to_lowercase();
    }
}

impl Animate for ChartGroup {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.chart.is_animating(clock)
    }
}

/// Reuses the charts in `previous` whose series are unchanged and builds the rest.
pub fn reconcile(specs: &[ChartSpec], previous: Vec<ChartGroup>) -> Vec<ChartGroup> {
    let mut previous: HashMap<Vec<SeriesKey>, ChartGroup> =
        previous.into_iter().map(|g| (g.id.clone(), g)).collect();
    specs
        .iter()
        .map(|spec| {
            previous
                .remove(&spec.id())
                .unwrap_or_else(|| ChartGroup::new(spec))
        })
        .collect()
}

fn combined_title(metric: ResourceMetric) -> String {
    match metric {
        ResourceMetric::CpuCorePct => "CPU cores".to_owned(),
        other => metric_label(other).to_owned(),
    }
}

/// Short legend text for a series sharing a chart with its siblings.
fn member_label(key: &SeriesKey) -> String {
    match (key.metric, key.instance.as_deref()) {
        (ResourceMetric::CpuCorePct, Some(instance)) => format!("Core {instance}"),
        _ => series_label(key),
    }
}

/// Merges the members' timestamps into one sorted axis. A member without a sample at a
/// timestamp gets `None` there, so series from different request windows still line up.
fn union_axis(columns: &[Vec<(i64, f32)>]) -> (Vec<i64>, Vec<Vec<Option<f32>>>) {
    let mut xs: Vec<i64> = columns.iter().flatten().map(|(ts, _)| *ts).collect();
    xs.sort_unstable();
    xs.dedup();
    let values = columns
        .iter()
        .map(|column| {
            let by_ts: HashMap<i64, f32> = column.iter().copied().collect();
            xs.iter().map(|ts| by_ts.get(ts).copied()).collect()
        })
        .collect();
    (xs, values)
}

/// Neighbouring real points further apart than this many median steps are an outage.
const MAX_FILL_STEPS: i64 = 3;

/// Fills the `None` slots that sit between two real points of one series by linear
/// interpolation. Members downsampled independently keep different timestamps, so the
/// union axis leaves holes that would otherwise break the line. Slots beside a span wider
/// than `MAX_FILL_STEPS` median steps, and leading or trailing slots, stay gaps.
fn fill_interior_gaps(xs: &[i64], values: &[Option<f32>]) -> Vec<Option<f32>> {
    let real: Vec<usize> = (0..values.len().min(xs.len()))
        .filter(|&i| values[i].is_some())
        .collect();
    let mut steps: Vec<i64> = real.windows(2).map(|w| xs[w[1]] - xs[w[0]]).collect();
    if steps.is_empty() {
        return values.to_vec();
    }
    steps.sort_unstable();
    let limit = steps[steps.len() / 2].saturating_mul(MAX_FILL_STEPS);
    let mut out = values.to_vec();
    for w in real.windows(2) {
        let (a, b) = (w[0], w[1]);
        let span = xs[b] - xs[a];
        if b - a < 2 || span <= 0 || span > limit {
            continue;
        }
        let (Some(va), Some(vb)) = (values[a], values[b]) else {
            continue;
        };
        if !va.is_finite() || !vb.is_finite() {
            continue;
        }
        for i in a + 1..b {
            let t = (xs[i] - xs[a]) as f64 / span as f64;
            out[i] = Some((f64::from(va) + (f64::from(vb) - f64::from(va)) * t) as f32);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn clock() -> MotionClock {
        MotionClock::new(Instant::now(), true)
    }

    fn descriptor(metric: ResourceMetric, instance: Option<&str>, unit: &str) -> SeriesDescriptor {
        SeriesDescriptor {
            key: SeriesKey::new(metric, instance.map(str::to_owned)),
            unit: unit.into(),
        }
    }

    fn single(metric: ResourceMetric, unit: &str) -> ChartGroup {
        ChartGroup::new(&ChartSpec::single(descriptor(metric, None, unit)))
    }

    fn history(
        metric: ResourceMetric,
        instance: Option<&str>,
        points: &[(i64, f64)],
    ) -> SeriesHistory {
        SeriesHistory {
            key: SeriesKey::new(metric, instance.map(str::to_owned)),
            points: points
                .iter()
                .map(|(ts, v)| SeriesPoint {
                    ts_unix_ms: *ts,
                    value: *v,
                })
                .collect(),
        }
    }

    fn evenly(metric: ResourceMetric, values: &[f64]) -> SeriesHistory {
        let points: Vec<(i64, f64)> = values
            .iter()
            .enumerate()
            .map(|(i, v)| (i as i64 * 1000, *v))
            .collect();
        history(metric, None, &points)
    }

    const WINDOW: TimeRange = TimeRange {
        start_unix_ms: 0,
        end_unix_ms: 10_000,
    };

    fn cores() -> ChartGroup {
        ChartGroup::new(&ChartSpec::combined(vec![
            descriptor(ResourceMetric::CpuCorePct, Some("0"), "%"),
            descriptor(ResourceMetric::CpuCorePct, Some("1"), "%"),
        ]))
    }

    fn load(group: &mut ChartGroup, member: usize, history: SeriesHistory) {
        group.begin_load(1, member);
        group.apply(
            1,
            member,
            Ok(history),
            WINDOW,
            NetworkRateUnit::default(),
            &clock(),
        );
    }

    #[test]
    fn memory_is_plotted_in_binary_units() {
        let mut chart = single(ResourceMetric::MemoryUsedBytes, "bytes");
        load(
            &mut chart,
            0,
            evenly(ResourceMetric::MemoryUsedBytes, &[1_048_576.0, 2_097_152.0]),
        );
        assert_eq!(chart.panel_title(), "Memory used (MiB)");
        assert_eq!(
            chart.chart().data().series[0].values,
            vec![Some(1.0), Some(2.0)]
        );
    }

    #[test]
    fn disk_throughput_ignores_the_network_rate_unit() {
        let mut chart = single(ResourceMetric::DiskReadBps, "bytes/s");
        chart.begin_load(1, 0);
        chart.apply(
            1,
            0,
            Ok(evenly(ResourceMetric::DiskReadBps, &[1_048_576.0])),
            WINDOW,
            NetworkRateUnit::Bits,
            &clock(),
        );
        assert_eq!(chart.panel_title(), "Disk read (MiB/s)");
    }

    #[test]
    fn network_rates_follow_the_rate_unit() {
        let mut chart = single(ResourceMetric::NetRxBps, "bytes/s");
        chart.begin_load(1, 0);
        chart.apply(
            1,
            0,
            Ok(evenly(ResourceMetric::NetRxBps, &[125_000.0])),
            WINDOW,
            NetworkRateUnit::Bits,
            &clock(),
        );
        assert_eq!(chart.panel_title(), "Network in (Mbps)");
        assert_eq!(chart.chart().data().series[0].values, vec![Some(1.0)]);
    }

    #[test]
    fn replies_to_superseded_requests_are_dropped() {
        let mut chart = single(ResourceMetric::CpuTotalPct, "%");
        chart.begin_load(2, 0);
        chart.apply(
            1,
            0,
            Ok(evenly(ResourceMetric::CpuTotalPct, &[5.0])),
            WINDOW,
            NetworkRateUnit::default(),
            &clock(),
        );
        assert_eq!(chart.status(), Status::Loading);
        assert!(!chart.has_points());
    }

    #[test]
    fn failures_keep_their_reason_only_when_unavailable() {
        let mut chart = single(ResourceMetric::CpuTotalPct, "%");
        chart.begin_load(1, 0);
        chart.apply(
            1,
            0,
            Err(Failure::NotConnected),
            WINDOW,
            NetworkRateUnit::default(),
            &clock(),
        );
        assert_eq!(
            chart.status(),
            Status::Unavailable(Failure::NotConnected.message())
        );
        chart.begin_load(2, 0);
        chart.apply(
            2,
            0,
            Err(Failure::Failed("boom".into())),
            WINDOW,
            NetworkRateUnit::default(),
            &clock(),
        );
        assert_eq!(chart.status(), Status::Failed);
    }

    #[test]
    fn non_finite_samples_become_gaps_not_zeros() {
        let mut chart = single(ResourceMetric::CpuTotalPct, "%");
        load(
            &mut chart,
            0,
            evenly(ResourceMetric::CpuTotalPct, &[1.0, f64::NAN, 3.0]),
        );
        assert_eq!(
            chart.chart().data().series[0].values,
            vec![Some(1.0), None, Some(3.0)]
        );
    }

    #[test]
    fn union_axis_pads_missing_timestamps_with_gaps() {
        let (xs, values) = union_axis(&[
            vec![(0, 1.0), (2000, 3.0)],
            vec![(1000, 20.0), (2000, 30.0)],
        ]);
        assert_eq!(xs, [0, 1000, 2000]);
        assert_eq!(values[0], [Some(1.0), None, Some(3.0)]);
        assert_eq!(values[1], [None, Some(20.0), Some(30.0)]);
    }

    #[test]
    fn misaligned_members_are_interpolated_across_foreign_timestamps() {
        let (xs, values) = union_axis(&[
            vec![(0, 0.0), (2000, 20.0), (4000, 40.0)],
            vec![(1000, 5.0), (3000, 25.0)],
        ]);
        let a = fill_interior_gaps(&xs, &values[0]);
        let b = fill_interior_gaps(&xs, &values[1]);
        assert_eq!(
            a,
            [Some(0.0), Some(10.0), Some(20.0), Some(30.0), Some(40.0)]
        );
        assert_eq!(b, [None, Some(5.0), Some(15.0), Some(25.0), None]);
    }

    #[test]
    fn wide_outage_stays_a_gap() {
        let (xs, values) = union_axis(&[
            vec![
                (0, 1.0),
                (1000, 2.0),
                (2000, 3.0),
                (10_000, 4.0),
                (11_000, 5.0),
            ],
            vec![(5000, 9.0)],
        ]);
        let a = fill_interior_gaps(&xs, &values[0]);
        assert_eq!(a[3], None);
        assert_eq!(a[2], Some(3.0));
    }

    #[test]
    fn members_with_offset_timestamps_share_one_axis() {
        let mut group = cores();
        load(
            &mut group,
            0,
            history(
                ResourceMetric::CpuCorePct,
                Some("0"),
                &[(0, 10.0), (2000, 30.0)],
            ),
        );
        load(
            &mut group,
            1,
            history(ResourceMetric::CpuCorePct, Some("1"), &[(1000, 20.0)]),
        );
        let data = group.chart().data();
        assert_eq!(data.xs, [0, 1000, 2000]);
        assert_eq!(data.series.len(), 2);
        assert_eq!(data.series[1].values, [None, Some(20.0), None]);
    }

    #[test]
    fn hidden_member_is_excluded_from_the_scale() {
        let mut group = cores();
        load(
            &mut group,
            0,
            history(
                ResourceMetric::CpuCorePct,
                Some("0"),
                &[(0, 10.0), (1000, 20.0)],
            ),
        );
        load(
            &mut group,
            1,
            history(
                ResourceMetric::CpuCorePct,
                Some("1"),
                &[(0, 900.0), (1000, 950.0)],
            ),
        );
        let (_, shown_hi) = group.chart().y_target();
        group.chart_mut().toggle_series(1, &clock());
        let (_, hidden_hi) = group.chart().y_target();
        assert!(shown_hi >= 950.0);
        assert!(hidden_hi < 100.0, "scale still includes the hidden core");
    }

    #[test]
    fn combined_group_ready_with_partial_data_and_searchable_by_member() {
        let mut group = cores();
        assert_eq!(group.panel_title(), "CPU cores (%)");
        load(
            &mut group,
            0,
            history(ResourceMetric::CpuCorePct, Some("0"), &[(0, 10.0)]),
        );
        assert_eq!(group.status(), Status::Loading);
        group.begin_load(1, 1);
        group.apply(
            1,
            1,
            Err(Failure::Failed("boom".into())),
            WINDOW,
            NetworkRateUnit::default(),
            &clock(),
        );
        assert_eq!(group.status(), Status::Ready);
        assert!(group.search_text().contains("core 1"));
        assert!(group.search_text().contains("cpu cores"));
    }

    #[test]
    fn a_waiting_chart_is_renamed_as_an_estimate_and_back() {
        let mut group = single(ResourceMetric::PressureCpuSomeAvg10, "%");
        group.set_estimate(true);
        assert!(group.search_text().contains("cpu waiting (estimate)"));
        group.set_estimate(false);
        assert!(group.search_text().contains("cpu waiting (10 s average)"));
    }
}
