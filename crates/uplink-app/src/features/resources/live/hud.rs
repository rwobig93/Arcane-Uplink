//! Overview HUD: one eased gauge with a sparkline underneath per headline metric.

use std::time::Duration;

use iced::Element;
use uplink_proto::resources::{PressureSource, ResourceMetric, ResourceSnapshot, SeriesKey};

use super::buffer::SparkBuffer;
use super::metrics;
use super::pressure::Waiting;
use crate::kit::chart::Tone;
use crate::kit::gauge::GaugeState;
use crate::kit::gauge_card::GaugeCard;
use crate::kit::sparkline::{SparkRange, SparklineState};
use crate::motion::{Animate, FramePace, MotionClock};
use crate::theme::Palette;

/// Samples a sparkline holds: the buffer window at the 1 s live cadence.
const SPARK_CAPACITY: usize = 300;
const GAUGE_SIZE: f32 = 112.0;
const WAITING_WARNING: f64 = 10.0;
const WAITING_DANGER: f64 = 25.0;
const ESTIMATE_TITLE: &str = "Estimate";
const ESTIMATE_HINT: &str = "Estimated from Windows performance counters";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingKind {
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
    Vram,
    CpuWaiting,
    MemoryWaiting,
    DiskWaiting,
}

impl RingKind {
    pub const ALL: [Self; 9] = [
        Self::Cpu,
        Self::Memory,
        Self::Disk,
        Self::Network,
        Self::Gpu,
        Self::Vram,
        Self::CpuWaiting,
        Self::MemoryWaiting,
        Self::DiskWaiting,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Memory => "Memory",
            Self::Disk => "Disk",
            Self::Network => "Network",
            Self::Gpu => "GPU",
            Self::Vram => "Video memory",
            Self::CpuWaiting => Waiting::Cpu.title(false),
            Self::MemoryWaiting => Waiting::Memory.title(false),
            Self::DiskWaiting => Waiting::Disk.title(false),
        }
    }

    const fn is_waiting(self) -> bool {
        matches!(
            self,
            Self::CpuWaiting | Self::MemoryWaiting | Self::DiskWaiting
        )
    }

    /// Severity colour of this ring's reading; waiting rings trip at far lower values.
    pub fn tone(self, value: Option<f64>) -> Tone {
        match value {
            Some(v) if self.is_waiting() && v >= WAITING_DANGER => Tone::Danger,
            Some(v) if self.is_waiting() && v >= WAITING_WARNING => Tone::Warning,
            Some(_) if self.is_waiting() => Tone::Success,
            _ => status_tone(value),
        }
    }
}

/// Severity colour of a utilisation reading; unknown is informational.
pub fn status_tone(value: Option<f64>) -> Tone {
    match value {
        None => Tone::Info,
        Some(v) if v >= 90.0 => Tone::Danger,
        Some(v) if v >= 70.0 => Tone::Warning,
        Some(_) => Tone::Success,
    }
}

/// What one snapshot says about a ring.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub visible: bool,
    pub value: Option<f64>,
    /// One-line card title; the card reserves its row when absent.
    pub title: Option<String>,
    /// Tooltip text shown under the full title.
    pub hint: Option<String>,
    /// Stored series backing the sparkline history; `None` runs the sparkline live-only.
    pub series: Option<SeriesKey>,
}

impl Reading {
    pub fn of(kind: RingKind, snapshot: &ResourceSnapshot, overview_disk: Option<&str>) -> Self {
        let aggregate = |metric| Some(SeriesKey::new(metric, None));
        let hidden = || Self {
            visible: false,
            value: None,
            title: None,
            hint: None,
            series: None,
        };
        match kind {
            RingKind::Cpu => Self {
                visible: true,
                value: metrics::cpu_percent(snapshot),
                title: metrics::cpu_title(snapshot),
                hint: None,
                series: aggregate(ResourceMetric::CpuTotalPct),
            },
            RingKind::Memory => Self {
                visible: true,
                value: metrics::memory_percent(snapshot),
                title: metrics::memory_title(snapshot),
                hint: None,
                series: aggregate(ResourceMetric::MemoryUsedBytes),
            },
            RingKind::Disk => Self {
                visible: true,
                value: metrics::disk_busy_percent(snapshot, overview_disk),
                title: metrics::disk_title(snapshot, overview_disk),
                hint: None,
                series: metrics::disk_busy_series_key(snapshot, overview_disk),
            },
            RingKind::Network => {
                let (title, hint) = metrics::network_title(snapshot).unzip();
                Self {
                    visible: true,
                    value: metrics::network_util_percent(snapshot),
                    title,
                    hint,
                    series: aggregate(ResourceMetric::NetworkUtilPct),
                }
            }
            RingKind::Gpu if snapshot.gpus.is_empty() => hidden(),
            RingKind::Gpu => Self {
                visible: true,
                value: metrics::gpu_percent(snapshot),
                title: metrics::gpu_title(snapshot),
                hint: None,
                series: aggregate(ResourceMetric::GpuUtilPct),
            },
            RingKind::Vram if !metrics::has_vram(snapshot) => hidden(),
            RingKind::Vram => Self {
                visible: true,
                value: metrics::vram_percent(snapshot),
                title: metrics::vram_title(snapshot),
                hint: None,
                series: None,
            },
            RingKind::CpuWaiting | RingKind::MemoryWaiting | RingKind::DiskWaiting => {
                let Some(pressure) = snapshot.pressure.as_ref() else {
                    return hidden();
                };
                let (value, metric) = match kind {
                    RingKind::CpuWaiting => (
                        pressure.cpu_some_avg10,
                        ResourceMetric::PressureCpuSomeAvg10,
                    ),
                    RingKind::MemoryWaiting => (
                        pressure.memory_some_avg10,
                        ResourceMetric::PressureMemorySomeAvg10,
                    ),
                    _ => (pressure.io_some_avg10, ResourceMetric::PressureIoSomeAvg10),
                };
                let estimate = pressure
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.source == PressureSource::WindowsEstimate);
                Self {
                    visible: true,
                    value: Some(value),
                    title: estimate.then(|| ESTIMATE_TITLE.to_owned()),
                    hint: estimate.then(|| ESTIMATE_HINT.to_owned()),
                    series: aggregate(metric),
                }
            }
        }
    }
}

/// One gauge card.
#[derive(Debug)]
pub struct Ring {
    kind: RingKind,
    visible: bool,
    value: Option<f32>,
    tone: Tone,
    title: Option<String>,
    hint: Option<String>,
    gauge: GaugeState,
    spark: SparklineState,
    buffer: SparkBuffer,
    series: Option<SeriesKey>,
    seed_requested: Option<SeriesKey>,
}

impl Ring {
    pub fn new(kind: RingKind) -> Self {
        Self {
            kind,
            visible: false,
            value: None,
            tone: Tone::Info,
            title: None,
            hint: None,
            gauge: GaugeState::new(0.0, Tone::Info),
            spark: SparklineState::new(
                SPARK_CAPACITY,
                SparkRange::Fixed {
                    min: 0.0,
                    max: 100.0,
                },
            )
            .scrolling(Duration::from_millis(1000)),
            buffer: SparkBuffer::default(),
            series: None,
            seed_requested: None,
        }
    }

    pub fn kind(&self) -> RingKind {
        self.kind
    }

    pub fn visible(&self) -> bool {
        self.visible
    }

    #[cfg(test)]
    pub fn history(&self) -> Vec<Option<f32>> {
        self.buffer.values()
    }

    #[cfg(test)]
    pub fn value(&self) -> Option<f32> {
        self.value
    }

    /// Takes one snapshot's reading: eases the gauge and slides the sparkline.
    pub fn observe(&mut self, reading: Reading, ts_unix_ms: i64, clock: &MotionClock) {
        self.visible = reading.visible;
        if reading.series != self.series {
            // Another series means another disk: its history must not mix with the old one.
            if self.series.is_some() && !self.buffer.is_empty() {
                self.buffer.clear();
                self.spark.replace(&[], clock);
            }
            self.series = reading.series;
            self.seed_requested = None;
        }
        self.title = reading.title;
        self.hint = reading.hint;
        let value = reading
            .value
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 100.0) as f32);
        self.value = value;
        self.tone = self.kind.tone(reading.value);
        self.gauge.set(value.unwrap_or(0.0), self.tone, clock);
        if let Some(v) = value {
            if self.buffer.push(ts_unix_ms, v) {
                self.spark.push(Some(v), clock);
            } else {
                self.spark.replace(&self.buffer.values(), clock);
            }
        }
    }

    /// The series to fetch history for, once per series.
    pub fn take_seed_request(&mut self) -> Option<SeriesKey> {
        if !self.visible || self.series == self.seed_requested {
            return None;
        }
        self.seed_requested = self.series.clone();
        self.seed_requested.clone()
    }

    /// Forgets that history was fetched, so the next snapshot requests it again.
    pub fn invalidate_seed(&mut self) {
        self.seed_requested = None;
    }

    pub fn apply_seed(&mut self, key: &SeriesKey, points: &[(i64, f32)], clock: &MotionClock) {
        if self.seed_requested.as_ref() != Some(key) {
            return;
        }
        self.buffer.seed(points);
        self.spark.replace(&self.buffer.values(), clock);
    }

    pub fn view<'a, M: 'a>(&'a self, p: Palette, clock: &MotionClock) -> Element<'a, M> {
        let gauge: Element<'a, M> = self
            .gauge
            .view(clock, &p)
            .size(GAUGE_SIZE)
            .label(self.kind.label())
            .loading(self.value.is_none())
            .into();
        let spark: Element<'a, M> = self
            .spark
            .view(clock, self.tone.color(&p))
            .height(36)
            .paced(Some(FramePace::for_chart()))
            .into();
        GaugeCard::new(gauge)
            .title(self.title.as_deref())
            .hint(self.hint.clone())
            .footer(Some(spark))
            .view(p)
    }
}

impl Animate for Ring {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.gauge.is_animating(clock) || self.spark.is_animating(clock)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::features::resources::live::metrics::tests::{gpu, snapshot};

    #[test]
    fn status_tone_follows_thresholds() {
        assert_eq!(status_tone(None), Tone::Info);
        assert_eq!(status_tone(Some(10.0)), Tone::Success);
        assert_eq!(status_tone(Some(70.0)), Tone::Warning);
        assert_eq!(status_tone(Some(89.9)), Tone::Warning);
        assert_eq!(status_tone(Some(90.0)), Tone::Danger);
    }

    #[test]
    fn waiting_tone_trips_at_ten_and_twenty_five_percent() {
        let k = RingKind::CpuWaiting;
        assert_eq!(k.tone(None), Tone::Info);
        assert_eq!(k.tone(Some(9.9)), Tone::Success);
        assert_eq!(k.tone(Some(10.0)), Tone::Warning);
        assert_eq!(k.tone(Some(25.0)), Tone::Danger);
        assert_eq!(RingKind::Cpu.tone(Some(10.0)), Tone::Success);
    }

    #[test]
    fn waiting_rings_follow_pressure_and_flag_estimates() {
        use uplink_proto::resources::PressureStats;
        let mut s = snapshot();
        s.pressure = None;
        assert!(!Reading::of(RingKind::DiskWaiting, &s, None).visible);
        s.pressure = Some(PressureStats {
            cpu_some_avg10: 1.0,
            memory_some_avg10: 2.0,
            io_some_avg10: 3.0,
            detail: None,
        });
        let disk = Reading::of(RingKind::DiskWaiting, &s, None);
        assert!(disk.visible);
        assert_eq!(disk.value, Some(3.0));
        assert_eq!(
            disk.series,
            Some(SeriesKey::new(ResourceMetric::PressureIoSomeAvg10, None))
        );
        assert_eq!(disk.title, None);
        assert_eq!(
            Reading::of(RingKind::MemoryWaiting, &s, None).value,
            Some(2.0)
        );
    }

    #[test]
    fn gpu_rings_are_hidden_without_adapters_or_memory_totals() {
        let mut s = snapshot();
        assert!(!Reading::of(RingKind::Gpu, &s, None).visible);
        assert!(!Reading::of(RingKind::Vram, &s, None).visible);
        s.gpus = vec![gpu(Some(20.0))];
        assert!(Reading::of(RingKind::Gpu, &s, None).visible);
        assert!(!Reading::of(RingKind::Vram, &s, None).visible);
    }

    #[test]
    fn readings_carry_their_detail_as_title_and_hint() {
        let mut s = snapshot();
        let mut primary = crate::features::resources::live::metrics::tests::iface("Ethernet");
        primary.is_primary = true;
        s.interfaces = vec![primary];
        let network = Reading::of(RingKind::Network, &s, None);
        assert_eq!(network.title.as_deref(), Some("Ethernet \u{b7} 1,000 Mbps"));
        assert_eq!(network.hint.as_deref(), Some("Link speed assumed"));
        let cpu = Reading::of(RingKind::Cpu, &s, None);
        assert_eq!(cpu.title.as_deref(), Some("1 core"));
        assert_eq!(cpu.hint, None);
    }

    #[test]
    fn seed_is_requested_once_per_series() {
        let clock = MotionClock::new(Instant::now(), true);
        let s = snapshot();
        let mut ring = Ring::new(RingKind::Cpu);
        ring.observe(Reading::of(RingKind::Cpu, &s, None), 1_000, &clock);
        let key = ring.take_seed_request().expect("first request");
        assert_eq!(ring.take_seed_request(), None);

        ring.apply_seed(&key, &[(0, 5.0)], &clock);
        assert_eq!(ring.buffer.values(), vec![Some(5.0), Some(10.0)]);

        ring.invalidate_seed();
        assert!(ring.take_seed_request().is_some());
    }

    #[test]
    fn unknown_reading_shows_loading_and_adds_no_sample() {
        let clock = MotionClock::new(Instant::now(), true);
        let s = snapshot();
        let mut ring = Ring::new(RingKind::Disk);
        ring.observe(Reading::of(RingKind::Disk, &s, None), 1_000, &clock);
        assert_eq!(ring.value(), None);
        assert!(ring.buffer.is_empty());
    }

    #[test]
    fn a_new_series_discards_the_old_history() {
        let clock = MotionClock::new(Instant::now(), true);
        let mut ring = Ring::new(RingKind::Disk);
        let reading = |name: &str| Reading {
            visible: true,
            value: Some(10.0),
            title: None,
            hint: None,
            series: Some(SeriesKey::new(
                ResourceMetric::DiskBusyPct,
                Some(name.into()),
            )),
        };
        ring.observe(reading("a"), 1_000, &clock);
        ring.observe(reading("a"), 2_000, &clock);
        assert_eq!(ring.buffer.len(), 2);
        ring.observe(reading("b"), 3_000, &clock);
        assert_eq!(ring.buffer.len(), 1);
    }
}
