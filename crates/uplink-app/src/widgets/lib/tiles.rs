//! The tile catalogue: which tile ids exist, how a widget's settings pick them, and how each
//! one reads its value out of a resources snapshot.
//!
//! Unknown readings render as [`UNKNOWN_VALUE`] with `raw: None`, never as a fabricated zero.
//! Tiles for hardware the snapshot does not report (no GPU, an unplugged drive) are dropped
//! rather than shown as unknown.

use std::collections::BTreeMap;

use iced::Color;
use serde_json::Value;
use uplink_proto::resources::{
    InterfaceStats, PressureSource, PressureStats, ResourceSnapshot, TemperatureKind,
    TemperatureReading, DEFAULT_LINK_SPEED_BPS,
};

use crate::config::NetworkRateUnit;
use crate::format::rate::format_network_rate;
use crate::kit::chart::Tone;
use crate::theme::color::{parse_opaque_hex, to_hex};

/// Shown for a reading that is not available.
pub const UNKNOWN_VALUE: &str = "-";
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const DISK_PREFIX: &str = "disk:";
/// Disk I/O utilisation tiles keep their own prefix so saved `disk:` (used-space) ids keep
/// their original meaning.
const DISK_BUSY_PREFIX: &str = "disk-busy:";
const NETWORK_IN_ID: &str = "network-in";
const NETWORK_OUT_ID: &str = "network-out";
/// Separates the direction from the adapter name in a per-interface network tile id, e.g.
/// `network-in@Ethernet`. The name is the same key `link_speed_overrides` uses.
const NETWORK_INTERFACE_SEPARATOR: char = '@';

/// Colour family of a tile: one accent per metric group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TileGroup {
    Cpu,
    Memory,
    Gpu,
    Network,
    Disk,
}

impl TileGroup {
    pub fn tone(self) -> Tone {
        match self {
            Self::Cpu => Tone::Accent,
            Self::Memory => Tone::Accent2,
            Self::Gpu => Tone::Success,
            Self::Network => Tone::Info,
            Self::Disk => Tone::Warning,
        }
    }

    /// The group a tile id belongs to; `None` for ids this build does not know.
    pub fn of(id: &str) -> Option<Self> {
        if network_tile_parts(id).is_some() {
            return Some(Self::Network);
        }
        if disk_name_from_tile_id(id).is_some() || disk_busy_name_from_tile_id(id).is_some() {
            return Some(Self::Disk);
        }
        Some(match id {
            "cpu-load" | "cpu-temp" | "waiting-cpu" => Self::Cpu,
            "memory" | "waiting-memory" => Self::Memory,
            "waiting-disk" => Self::Disk,
            "gpu-load" | "gpu-vram" | "gpu-temp" => Self::Gpu,
            _ => return None,
        })
    }
}

/// A colour chosen for one item, used instead of its group colour. Always opaque and
/// persisted as `#rrggbb`, so it does not follow later theme switches.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ItemColor(Color);

impl ItemColor {
    /// Rounds to what `#rrggbb` can hold, so a fresh colour equals its persisted form.
    pub fn new(color: Color) -> Self {
        let [r, g, b, _] = color.into_rgba8();
        Self(Color::from_rgb8(r, g, b))
    }

    /// `None` for anything but `#rrggbb`.
    pub fn parse(hex: &str) -> Option<Self> {
        parse_opaque_hex(hex).map(Self)
    }

    pub fn to_hex(self) -> String {
        to_hex(self.0)
    }

    pub fn color(self) -> Color {
        self.0
    }
}

/// Item colours by tile id.
pub type ItemColors = BTreeMap<String, ItemColor>;

/// One tile's display state, rebuilt from each snapshot by [`build_tiles`].
#[derive(Debug, Clone, PartialEq)]
pub struct TileValue {
    pub id: String,
    pub group: TileGroup,
    pub label: String,
    pub value: String,
    /// The number behind `value` for the sparkline; `None` keeps the point out of the chart.
    pub raw: Option<f64>,
    /// Whether `raw` is a bounded 0-100 percentage (always [`is_percent_tile_id`]); memory and
    /// VRAM are percent-shaped even though `value` reads "used / total GiB".
    pub is_percent: bool,
    /// Bytes per second the link can carry, for network tiles whose interface is reported; the
    /// top of an absolute-scale sparkline. `None` falls back to automatic scaling.
    pub link_max_bytes_per_sec: Option<f64>,
}

/// Sparkline y-axis for percent-shaped tiles. Unset behaves like `Absolute`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChartScale {
    /// Percent tiles pinned to 0-100.
    Absolute,
    /// Every tile auto-scales.
    Dynamic,
}

impl ChartScale {
    pub fn id(self) -> &'static str {
        match self {
            Self::Absolute => "absolute",
            Self::Dynamic => "dynamic",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        match id {
            "absolute" => Some(Self::Absolute),
            "dynamic" => Some(Self::Dynamic),
            _ => None,
        }
    }
}

/// Sparkline y-axis bounds of the temperature tiles, in degrees Celsius.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TempRange {
    pub min: f64,
    pub max: f64,
}

impl TempRange {
    pub const DEFAULT: Self = Self {
        min: 0.0,
        max: 100.0,
    };

    /// `min`/`max` when finite and ordered, otherwise [`TempRange::DEFAULT`].
    pub fn new(min: f64, max: f64) -> Self {
        if min.is_finite() && max.is_finite() && min < max {
            Self { min, max }
        } else {
            Self::DEFAULT
        }
    }
}

impl Default for TempRange {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// How a tile widget draws its sparklines: the percent scale choice, the temperature bounds and
/// whether network graphs run from zero to the link maximum.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ChartConfig {
    pub scale: Option<ChartScale>,
    pub temp_range: TempRange,
    pub network_absolute: bool,
}

/// Which interfaces the aggregate `network-in` / `network-out` tiles sum. Per-interface tiles
/// ignore it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetworkSelection(Option<Vec<String>>);

impl NetworkSelection {
    /// Every interface, including ones that appear later.
    pub fn all() -> Self {
        Self(None)
    }

    /// Only `names`; an empty list means every interface, since at least one must stay on.
    pub fn only(names: Vec<String>) -> Self {
        if names.is_empty() {
            Self(None)
        } else {
            Self(Some(names))
        }
    }

    pub fn includes(&self, name: &str) -> bool {
        self.0
            .as_ref()
            .is_none_or(|names| names.iter().any(|n| n == name))
    }
}

/// Every tile-based kind's settings:
/// `{ "tiles": string[] | null, "chartScale"?: .., "tempMin"?: number, "tempMax"?: number,
/// "colors"?: { [tile id]: "#rrggbb" }, "networkInterfaces"?: string[], "networkAbsolute"?: bool }`.
/// `tiles: None` means the kind's own default set; an absent `networkInterfaces` means every
/// interface.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TileSettings {
    pub tiles: Option<Vec<String>>,
    pub chart_scale: Option<ChartScale>,
    pub temp_range: TempRange,
    pub colors: ItemColors,
    pub network_interfaces: Option<Vec<String>>,
    pub network_absolute: bool,
}

impl TileSettings {
    /// `None` for settings that are not a valid tile settings object.
    pub fn parse(settings: &Value) -> Option<Self> {
        let object = settings.as_object()?;
        let tiles = match object.get("tiles")? {
            Value::Null => None,
            Value::Array(items) => Some(
                items
                    .iter()
                    .map(|item| item.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()?,
            ),
            _ => return None,
        };
        let chart_scale = match object.get("chartScale") {
            None => None,
            Some(value) => Some(ChartScale::from_id(value.as_str()?)?),
        };
        let bound = |key: &str, default: f64| match object.get(key) {
            None => default,
            Some(value) => value.as_f64().unwrap_or(f64::NAN),
        };
        let temp_range = TempRange::new(
            bound("tempMin", TempRange::DEFAULT.min),
            bound("tempMax", TempRange::DEFAULT.max),
        );
        // A bad colour entry only loses that item's colour, never the whole selection.
        let colors = object
            .get("colors")
            .and_then(Value::as_object)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|(id, hex)| Some((id.clone(), ItemColor::parse(hex.as_str()?)?)))
                    .collect()
            })
            .unwrap_or_default();
        let network_interfaces = object
            .get("networkInterfaces")
            .and_then(Value::as_array)
            .and_then(|items| {
                items
                    .iter()
                    .map(|item| item.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
            })
            .filter(|names| !names.is_empty());
        let network_absolute = object
            .get("networkAbsolute")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Some(Self {
            tiles,
            chart_scale,
            temp_range,
            colors,
            network_interfaces,
            network_absolute,
        })
    }

    pub fn to_value(&self) -> Value {
        let mut object = serde_json::Map::new();
        object.insert(
            "tiles".into(),
            self.tiles
                .as_ref()
                .map_or(Value::Null, |tiles| Value::from(tiles.clone())),
        );
        if let Some(scale) = self.chart_scale {
            object.insert("chartScale".into(), Value::from(scale.id()));
        }
        if self.temp_range != TempRange::DEFAULT {
            object.insert("tempMin".into(), Value::from(self.temp_range.min));
            object.insert("tempMax".into(), Value::from(self.temp_range.max));
        }
        if !self.colors.is_empty() {
            let colors = self
                .colors
                .iter()
                .map(|(id, color)| (id.clone(), Value::from(color.to_hex())))
                .collect();
            object.insert("colors".into(), Value::Object(colors));
        }
        if let Some(names) = self.network_interfaces.as_ref().filter(|n| !n.is_empty()) {
            object.insert("networkInterfaces".into(), Value::from(names.clone()));
        }
        if self.network_absolute {
            object.insert("networkAbsolute".into(), Value::from(true));
        }
        Value::Object(object)
    }
}

/// Static tile ids, independent of the hardware reported - the picker's base catalogue.
pub const STATIC_TILE_IDS: [&str; 11] = [
    "cpu-load",
    "cpu-temp",
    "memory",
    "gpu-load",
    "gpu-vram",
    "gpu-temp",
    "network-in",
    "network-out",
    "waiting-cpu",
    "waiting-memory",
    "waiting-disk",
];

/// Default order of the full strip; one I/O tile per drive is appended by
/// [`resolve_tile_ids`].
pub const FULL_DEFAULT_TILE_IDS: [&str; 8] = [
    "gpu-vram",
    "gpu-temp",
    "gpu-load",
    "cpu-temp",
    "cpu-load",
    "memory",
    "network-in",
    "network-out",
];

/// Default set of both compact layouts.
pub const COMPACT_DEFAULT_TILE_IDS: [&str; 4] = ["cpu-load", "memory", "gpu-load", "network-in"];

/// Default selection of the gauges kind.
pub const GAUGE_DEFAULT_TILE_IDS: [&str; 3] = ["cpu-load", "memory", "gpu-load"];

/// Which way a network tile reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkDirection {
    In,
    Out,
}

impl NetworkDirection {
    fn word(self) -> &'static str {
        match self {
            Self::In => "In",
            Self::Out => "Out",
        }
    }
}

/// The direction and, for a per-interface tile, the adapter of a network tile id; `None` for any
/// other id. The aggregate ids `network-in` / `network-out` carry no adapter.
pub fn network_tile_parts(id: &str) -> Option<(NetworkDirection, Option<&str>)> {
    let (direction, rest) = if let Some(rest) = id.strip_prefix(NETWORK_IN_ID) {
        (NetworkDirection::In, rest)
    } else {
        (NetworkDirection::Out, id.strip_prefix(NETWORK_OUT_ID)?)
    };
    if rest.is_empty() {
        return Some((direction, None));
    }
    let name = rest.strip_prefix(NETWORK_INTERFACE_SEPARATOR)?;
    (!name.is_empty()).then_some((direction, Some(name)))
}

pub fn network_interface_tile_id(direction: NetworkDirection, adapter: &str) -> String {
    let base = match direction {
        NetworkDirection::In => NETWORK_IN_ID,
        NetworkDirection::Out => NETWORK_OUT_ID,
    };
    format!("{base}{NETWORK_INTERFACE_SEPARATOR}{adapter}")
}

/// Whether a tile reads network traffic, aggregate or per interface.
pub fn is_network_tile_id(id: &str) -> bool {
    network_tile_parts(id).is_some()
}

fn static_label(id: &str) -> Option<&'static str> {
    Some(match id {
        "cpu-load" => "CPU",
        "cpu-temp" => "CPU Temp",
        "memory" => "Memory",
        "gpu-load" => "GPU",
        "gpu-vram" => "GPU VRAM",
        "gpu-temp" => "GPU Temp",
        "network-in" => "Network In",
        "network-out" => "Network Out",
        "waiting-cpu" => "CPU Wait",
        "waiting-memory" => "Memory Wait",
        "waiting-disk" => "Disk Wait",
        _ => return None,
    })
}

pub fn disk_tile_id(disk: &str) -> String {
    format!("{DISK_PREFIX}{disk}")
}

/// The drive a `disk:<name>` (used-space) id names; `None` for anything else, including a
/// `disk-busy:` id.
pub fn disk_name_from_tile_id(id: &str) -> Option<&str> {
    id.strip_prefix(DISK_PREFIX)
}

pub fn disk_busy_tile_id(disk: &str) -> String {
    format!("{DISK_BUSY_PREFIX}{disk}")
}

/// The drive a `disk-busy:<name>` (I/O utilisation) id names.
pub fn disk_busy_name_from_tile_id(id: &str) -> Option<&str> {
    id.strip_prefix(DISK_BUSY_PREFIX)
}

/// The widget's own tile order, or `defaults` (plus one I/O tile per reported drive when
/// `include_disks`) when the settings carry no explicit list. An explicit empty list is kept.
pub fn resolve_tile_ids(
    defaults: &[&str],
    settings: &Value,
    snapshot: Option<&ResourceSnapshot>,
    include_disks: bool,
) -> Vec<String> {
    if let Some(tiles) = TileSettings::parse(settings).and_then(|s| s.tiles) {
        return tiles;
    }
    let mut ids: Vec<String> = defaults.iter().map(|id| (*id).to_owned()).collect();
    if include_disks {
        if let Some(snapshot) = snapshot {
            ids.extend(snapshot.disks.iter().map(|d| disk_busy_tile_id(&d.name)));
        }
    }
    ids
}

/// The widget's sparkline configuration; defaults when unset or the settings are malformed.
pub fn resolve_chart_config(settings: &Value) -> ChartConfig {
    TileSettings::parse(settings).map_or_else(ChartConfig::default, |s| ChartConfig {
        scale: s.chart_scale,
        temp_range: s.temp_range,
        network_absolute: s.network_absolute,
    })
}

/// The interfaces the widget's aggregate network tiles sum; every interface when unset.
pub fn resolve_network_selection(settings: &Value) -> NetworkSelection {
    TileSettings::parse(settings)
        .and_then(|s| s.network_interfaces)
        .map_or_else(NetworkSelection::all, NetworkSelection::only)
}

/// The widget's item colours; empty when unset or the settings are malformed.
pub fn resolve_item_colors(settings: &Value) -> ItemColors {
    TileSettings::parse(settings)
        .map(|s| s.colors)
        .unwrap_or_default()
}

/// Whether a tile reads degrees Celsius and so scales by the widget's temperature range.
pub fn is_temperature_tile_id(id: &str) -> bool {
    matches!(id, "cpu-temp" | "gpu-temp")
}

/// Every tile id the picker offers: the static ids, the in and out tile of each reported
/// interface, then the I/O and used-space tile of each reported drive.
pub fn available_tile_ids(snapshot: Option<&ResourceSnapshot>) -> Vec<String> {
    let disks = snapshot.map(|s| s.disks.as_slice()).unwrap_or_default();
    let interfaces = snapshot
        .map(|s| s.interfaces.as_slice())
        .unwrap_or_default();
    STATIC_TILE_IDS
        .iter()
        .map(|id| (*id).to_owned())
        .chain(interfaces.iter().flat_map(|i| {
            [NetworkDirection::In, NetworkDirection::Out]
                .map(|direction| network_interface_tile_id(direction, &i.name))
        }))
        .chain(disks.iter().map(|d| disk_busy_tile_id(&d.name)))
        .chain(disks.iter().map(|d| disk_tile_id(&d.name)))
        .collect()
}

fn disk_display_name<'a>(snapshot: Option<&'a ResourceSnapshot>, name: &'a str) -> &'a str {
    snapshot
        .and_then(|s| s.disks.iter().find(|d| d.name == name))
        .map_or(name, |d| d.mount_point.as_deref().unwrap_or(&d.name))
}

/// A tile id's picker label, which also carries the Windows "(estimate)" note the narrow live
/// tile has no room for; drive tiles use the current mount point (or the raw drive name
/// once it is no longer reported) with the same "(space)"/"(I/O)" suffix as the live tile.
pub fn tile_label(id: &str, snapshot: Option<&ResourceSnapshot>) -> String {
    if let Some((direction, Some(adapter))) = network_tile_parts(id) {
        return format!("{adapter} {}", direction.word());
    }
    if let Some(name) = disk_busy_name_from_tile_id(id) {
        return format!("{} (I/O)", disk_display_name(snapshot, name));
    }
    if let Some(name) = disk_name_from_tile_id(id) {
        return format!("{} (space)", disk_display_name(snapshot, name));
    }
    let label = static_label(id).map_or_else(|| id.to_owned(), str::to_owned);
    let estimated = snapshot
        .and_then(|s| s.pressure.as_ref())
        .is_some_and(is_estimate);
    if is_waiting_tile_id(id) && estimated {
        return format!("{label} (estimate)");
    }
    label
}

/// Whether a tile reads the waiting (pressure) figures, which exist only when the snapshot
/// carries pressure data.
pub fn is_waiting_tile_id(id: &str) -> bool {
    matches!(id, "waiting-cpu" | "waiting-memory" | "waiting-disk")
}

/// Windows derives pressure from counters rather than measuring stall time, so its label says so.
fn is_estimate(pressure: &PressureStats) -> bool {
    pressure
        .detail
        .as_ref()
        .is_some_and(|d| d.source == PressureSource::WindowsEstimate)
}

/// Whether a tile's reading is a bounded 0-100 percentage - the only shape a gauge ring can
/// draw. Independent of whether the hardware is currently reported; unknown ids are `false`.
pub fn is_percent_tile_id(id: &str) -> bool {
    if disk_name_from_tile_id(id).is_some() || disk_busy_name_from_tile_id(id).is_some() {
        return true;
    }
    matches!(
        id,
        "cpu-load"
            | "memory"
            | "gpu-load"
            | "gpu-vram"
            | "waiting-cpu"
            | "waiting-memory"
            | "waiting-disk"
    )
}

fn finite(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite())
}

fn percent(value: Option<f64>) -> String {
    finite(value).map_or_else(|| UNKNOWN_VALUE.to_owned(), |v| format!("{}%", v.round()))
}

fn celsius(value: Option<f64>) -> String {
    finite(value).map_or_else(|| UNKNOWN_VALUE.to_owned(), |v| format!("{}°C", v.round()))
}

/// A missing or zero total never renders as a fabricated "0.0 GiB".
fn pair(used: Option<f64>, total: Option<f64>) -> String {
    match (finite(used), total.filter(|t| *t > 0.0)) {
        (Some(used), Some(total)) => format!("{:.1} / {:.1} GiB", used / GIB, total / GIB),
        _ => UNKNOWN_VALUE.to_owned(),
    }
}

fn ratio_pct(used: Option<f64>, total: Option<f64>) -> Option<f64> {
    match (finite(used), total.filter(|t| *t > 0.0)) {
        (Some(used), Some(total)) => Some(used / total * 100.0),
        _ => None,
    }
}

/// The sensor the CPU temperature tile shows: the first `Cpu` reading, else the first `Board`
/// one, else an unclassified (older agent) reading whose label mentions "cpu". GPU, drive and
/// battery readings never qualify, so the tile is unknown rather than wrong.
/// Shared with the sparkline seed so history reads the same sensor.
pub fn cpu_temp_reading(snapshot: Option<&ResourceSnapshot>) -> Option<&TemperatureReading> {
    let readings = snapshot
        .map(|s| s.temperatures.as_slice())
        .unwrap_or_default();
    let of_kind = |kind| readings.iter().find(|t| t.kind == kind);
    of_kind(TemperatureKind::Cpu)
        .or_else(|| of_kind(TemperatureKind::Board))
        .or_else(|| {
            readings.iter().find(|t| {
                t.kind == TemperatureKind::Other && t.label.to_ascii_lowercase().contains("cpu")
            })
        })
}

fn tile(id: &str, group: TileGroup, label: String, value: String, raw: Option<f64>) -> TileValue {
    TileValue {
        id: id.to_owned(),
        group,
        label,
        value,
        raw: finite(raw),
        is_percent: is_percent_tile_id(id),
        link_max_bytes_per_sec: None,
    }
}

fn cpu_load_tile(snapshot: Option<&ResourceSnapshot>) -> TileValue {
    let cores = snapshot.map_or(0, |s| s.cpu.per_core_pct.len());
    let label = if cores > 0 {
        format!("CPU ({cores}c)")
    } else {
        "CPU".to_owned()
    };
    let raw = snapshot.map(|s| s.cpu.total_pct);
    tile("cpu-load", TileGroup::Cpu, label, percent(raw), raw)
}

fn cpu_temp_tile(snapshot: Option<&ResourceSnapshot>) -> TileValue {
    let raw = cpu_temp_reading(snapshot).map(|r| r.celsius);
    tile(
        "cpu-temp",
        TileGroup::Cpu,
        "CPU Temp".to_owned(),
        celsius(raw),
        raw,
    )
}

fn memory_tile(snapshot: Option<&ResourceSnapshot>) -> TileValue {
    let used = snapshot.map(|s| s.memory.used_bytes as f64);
    let total = snapshot.map(|s| s.memory.total_bytes as f64);
    tile(
        "memory",
        TileGroup::Memory,
        "Memory".to_owned(),
        pair(used, total),
        ratio_pct(used, total),
    )
}

fn gpu_tile(snapshot: Option<&ResourceSnapshot>, id: &str) -> Option<TileValue> {
    let gpu = snapshot?.gpus.first()?;
    Some(match id {
        "gpu-load" => tile(
            id,
            TileGroup::Gpu,
            "GPU".to_owned(),
            percent(gpu.util_pct),
            gpu.util_pct,
        ),
        "gpu-temp" => tile(
            id,
            TileGroup::Gpu,
            "GPU Temp".to_owned(),
            celsius(gpu.temperature_c),
            gpu.temperature_c,
        ),
        _ => {
            let used = gpu.memory_used_bytes.map(|v| v as f64);
            let total = gpu.memory_total_bytes.map(|v| v as f64);
            tile(
                id,
                TileGroup::Gpu,
                "GPU VRAM".to_owned(),
                pair(used, total),
                ratio_pct(used, total),
            )
        }
    })
}

/// Bytes per second an interface can carry, measured against the same effective speed link
/// utilisation uses.
fn link_bytes_per_sec(interface: &InterfaceStats) -> f64 {
    let bps = interface
        .effective_link_speed
        .map_or(DEFAULT_LINK_SPEED_BPS, |speed| speed.bps);
    bps as f64 / 8.0
}

/// A per-interface tile reads one adapter and a missing adapter reads as unknown; an aggregate
/// tile sums the `selection`. The link maximum is the matching sum of effective link speeds.
fn network_tile(
    snapshot: Option<&ResourceSnapshot>,
    id: &str,
    direction: NetworkDirection,
    adapter: Option<&str>,
    unit: NetworkRateUnit,
    selection: &NetworkSelection,
) -> TileValue {
    let interfaces: Vec<&InterfaceStats> = snapshot
        .map(|s| s.interfaces.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|i| match adapter {
            Some(name) => i.name == name,
            None => selection.includes(&i.name),
        })
        .collect();
    let total = interfaces
        .iter()
        .filter_map(|i| match direction {
            NetworkDirection::In => i.rx_bps,
            NetworkDirection::Out => i.tx_bps,
        })
        .filter(|v| v.is_finite())
        .fold(None, |sum: Option<f64>, v| Some(sum.unwrap_or(0.0) + v));
    let link_max = (!interfaces.is_empty()).then(|| {
        interfaces
            .iter()
            .map(|i| link_bytes_per_sec(i))
            .sum::<f64>()
    });
    let label = match adapter {
        Some(name) => format!("{name} {}", direction.word()),
        None => format!("Network {}", direction.word()),
    };
    TileValue {
        link_max_bytes_per_sec: link_max,
        ..tile(
            id,
            TileGroup::Network,
            label,
            if total.is_some() {
                format_network_rate(total, unit)
            } else {
                UNKNOWN_VALUE.to_owned()
            },
            total,
        )
    }
}

/// Used-space percent of a drive; hidden once the drive is no longer reported.
fn disk_tile(snapshot: Option<&ResourceSnapshot>, id: &str, name: &str) -> Option<TileValue> {
    let disk = snapshot?.disks.iter().find(|d| d.name == name)?;
    let raw = ratio_pct(Some(disk.used_bytes as f64), Some(disk.total_bytes as f64));
    let shown = disk.mount_point.as_deref().unwrap_or(&disk.name);
    Some(tile(
        id,
        TileGroup::Disk,
        format!("{shown} (space)"),
        percent(raw),
        raw,
    ))
}

/// I/O utilisation of a drive; an unreported `busy_pct` reads as unknown, never 0.
fn disk_busy_tile(snapshot: Option<&ResourceSnapshot>, id: &str, name: &str) -> Option<TileValue> {
    let disk = snapshot?.disks.iter().find(|d| d.name == name)?;
    let shown = disk.mount_point.as_deref().unwrap_or(&disk.name);
    Some(tile(
        id,
        TileGroup::Disk,
        format!("{shown} (I/O)"),
        percent(disk.busy_pct),
        disk.busy_pct,
    ))
}

/// Share of time work waited on a resource; hidden while the snapshot carries no pressure data
/// and unknown (never 0) for a non-finite reading.
fn waiting_tile(snapshot: Option<&ResourceSnapshot>, id: &str) -> Option<TileValue> {
    let pressure = snapshot?.pressure.as_ref()?;
    let (group, raw) = match id {
        "waiting-cpu" => (TileGroup::Cpu, pressure.cpu_some_avg10),
        "waiting-memory" => (TileGroup::Memory, pressure.memory_some_avg10),
        _ => (TileGroup::Disk, pressure.io_some_avg10),
    };
    Some(tile(
        id,
        group,
        static_label(id).unwrap_or(id).to_owned(),
        percent(Some(raw)),
        Some(raw),
    ))
}

fn compute_tile(
    id: &str,
    snapshot: Option<&ResourceSnapshot>,
    unit: NetworkRateUnit,
    selection: &NetworkSelection,
) -> Option<TileValue> {
    if let Some((direction, adapter)) = network_tile_parts(id) {
        return Some(network_tile(
            snapshot, id, direction, adapter, unit, selection,
        ));
    }
    if let Some(name) = disk_busy_name_from_tile_id(id) {
        return disk_busy_tile(snapshot, id, name);
    }
    if let Some(name) = disk_name_from_tile_id(id) {
        return disk_tile(snapshot, id, name);
    }
    match id {
        "cpu-load" => Some(cpu_load_tile(snapshot)),
        "cpu-temp" => Some(cpu_temp_tile(snapshot)),
        "memory" => Some(memory_tile(snapshot)),
        "gpu-load" | "gpu-vram" | "gpu-temp" => gpu_tile(snapshot, id),
        "waiting-cpu" | "waiting-memory" | "waiting-disk" => waiting_tile(snapshot, id),
        _ => None,
    }
}

/// Maps configured tile ids to their current display state, dropping unknown ids and
/// unreported hardware.
pub fn build_tiles(
    snapshot: Option<&ResourceSnapshot>,
    ids: &[String],
    unit: NetworkRateUnit,
) -> Vec<TileValue> {
    build_tiles_with(snapshot, ids, unit, &NetworkSelection::all())
}

/// [`build_tiles`] with the interfaces the aggregate network tiles sum.
pub fn build_tiles_with(
    snapshot: Option<&ResourceSnapshot>,
    ids: &[String],
    unit: NetworkRateUnit,
    selection: &NetworkSelection,
) -> Vec<TileValue> {
    ids.iter()
        .filter_map(|id| compute_tile(id, snapshot, unit, selection))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::fixtures::{
        disk, gpu, interface, pressure, snapshot, temperature, temperature_of_kind, GIB,
    };
    use super::*;

    const BITS: NetworkRateUnit = NetworkRateUnit::Bits;

    #[test]
    fn cpu_temp_reading_never_picks_a_drive_gpu_or_battery_sensor() {
        let mut snap = snapshot();
        snap.temperatures = vec![
            temperature_of_kind("nvme/Composite", 33.0, TemperatureKind::Storage),
            temperature_of_kind("Battery", 30.0, TemperatureKind::Battery),
            temperature_of_kind("GPU 0", 60.0, TemperatureKind::Gpu),
            temperature("mystery", 20.0),
        ];
        assert_eq!(cpu_temp_reading(Some(&snap)), None);
        let tiles = build_tiles(Some(&snap), &["cpu-temp".to_owned()], BITS);
        assert_eq!(tiles[0].raw, None);
    }

    #[test]
    fn cpu_temp_reading_prefers_cpu_then_board_then_a_cpu_labelled_other() {
        let mut snap = snapshot();
        snap.temperatures = vec![
            temperature("cpu/Package 0", 55.0),
            temperature_of_kind("Thermal zone", 40.0, TemperatureKind::Board),
        ];
        assert_eq!(cpu_temp_reading(Some(&snap)).unwrap().celsius, 40.0);
        snap.temperatures.push(temperature_of_kind(
            "k10temp/Tctl",
            50.0,
            TemperatureKind::Cpu,
        ));
        assert_eq!(cpu_temp_reading(Some(&snap)).unwrap().celsius, 50.0);
        snap.temperatures.truncate(1);
        assert_eq!(cpu_temp_reading(Some(&snap)).unwrap().celsius, 55.0);
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| (*id).to_owned()).collect()
    }

    fn find<'a>(tiles: &'a [TileValue], id: &str) -> &'a TileValue {
        tiles.iter().find(|t| t.id == id).unwrap()
    }

    #[test]
    fn maps_cpu_memory_gpu_and_network_fields_to_tile_values() {
        let mut snap = snapshot();
        snap.gpus = vec![gpu(55.0, 2 * GIB, 8 * GIB, 61.0)];
        snap.interfaces = vec![interface("eth0", Some(1024.0), Some(512.0))];
        snap.temperatures = vec![temperature("cpu/Package 0", 55.0)];
        snap.pressure = Some(pressure(7.4, 12.6, 3.0, None));
        let all = ids(&STATIC_TILE_IDS);
        let tiles = build_tiles(Some(&snap), &all, BITS);
        assert_eq!(tiles.iter().map(|t| t.id.clone()).collect::<Vec<_>>(), all);
        let cpu = find(&tiles, "cpu-load");
        assert_eq!(
            (cpu.label.as_str(), cpu.value.as_str()),
            ("CPU (4c)", "42%")
        );
        assert_eq!(find(&tiles, "cpu-temp").value, "55°C");
        assert_eq!(find(&tiles, "memory").value, "4.0 / 16.0 GiB");
        assert_eq!(find(&tiles, "gpu-load").value, "55%");
        assert_eq!(find(&tiles, "gpu-vram").value, "2.0 / 8.0 GiB");
        assert_eq!(find(&tiles, "gpu-temp").value, "61°C");
        // Bits are the default unit: 1024 B/s is 8192 bit/s.
        assert_eq!(find(&tiles, "network-in").value, "8.2 Kbps");
        assert_eq!(find(&tiles, "network-out").value, "4.1 Kbps");
        assert_eq!(find(&tiles, "waiting-cpu").value, "7%");
        assert_eq!(find(&tiles, "waiting-memory").value, "13%");
        assert_eq!(find(&tiles, "waiting-disk").value, "3%");
        assert_eq!(find(&tiles, "waiting-disk").label, "Disk Wait");
    }

    #[test]
    fn waiting_tiles_are_hidden_without_pressure_data() {
        let wanted = ids(&["waiting-cpu", "waiting-memory", "waiting-disk"]);
        assert!(build_tiles(Some(&snapshot()), &wanted, BITS).is_empty());
        assert!(build_tiles(None, &wanted, BITS).is_empty());
    }

    #[test]
    fn a_non_finite_waiting_reading_is_unknown_never_zero() {
        let mut snap = snapshot();
        snap.pressure = Some(pressure(f64::NAN, 1.0, 1.0, None));
        let tiles = build_tiles(Some(&snap), &ids(&["waiting-cpu"]), BITS);
        assert_eq!(tiles[0].value, UNKNOWN_VALUE);
        assert_eq!(tiles[0].raw, None);
    }

    #[test]
    fn windows_estimated_waiting_picker_labels_say_estimate() {
        let mut snap = snapshot();
        snap.pressure = Some(pressure(
            1.0,
            2.0,
            3.0,
            Some(PressureSource::WindowsEstimate),
        ));
        let tiles = build_tiles(Some(&snap), &ids(&["waiting-cpu", "cpu-load"]), BITS);
        assert_eq!(find(&tiles, "waiting-cpu").label, "CPU Wait");
        assert_eq!(
            tile_label("waiting-memory", Some(&snap)),
            "Memory Wait (estimate)"
        );
        snap.pressure = Some(pressure(1.0, 2.0, 3.0, Some(PressureSource::LinuxSystem)));
        assert_eq!(tile_label("waiting-memory", Some(&snap)), "Memory Wait");
        assert_eq!(tile_label("waiting-memory", None), "Memory Wait");
    }

    #[test]
    fn waiting_tiles_are_opt_in_percent_tiles() {
        for id in ["waiting-cpu", "waiting-memory", "waiting-disk"] {
            assert!(is_percent_tile_id(id), "{id}");
            assert!(available_tile_ids(None).contains(&id.to_owned()));
        }
        assert!(!FULL_DEFAULT_TILE_IDS
            .iter()
            .chain(&COMPACT_DEFAULT_TILE_IDS)
            .chain(&GAUGE_DEFAULT_TILE_IDS)
            .any(|id| is_waiting_tile_id(id)));
    }

    #[test]
    fn hides_gpu_and_drive_tiles_when_the_hardware_is_not_reported() {
        let snap = snapshot();
        let mut wanted = ids(&["cpu-load", "gpu-load", "gpu-vram", "gpu-temp"]);
        wanted.push(disk_tile_id("C:"));
        let tiles = build_tiles(Some(&snap), &wanted, BITS);
        assert_eq!(tiles.len(), 1);
        assert_eq!(tiles[0].id, "cpu-load");
    }

    #[test]
    fn renders_one_tile_per_drive() {
        let mut snap = snapshot();
        snap.disks = vec![
            disk("C:", Some("C:\\"), 100, 25),
            disk("D:", Some("D:\\"), 200, 150),
        ];
        let tiles = build_tiles(Some(&snap), &[disk_tile_id("C:"), disk_tile_id("D:")], BITS);
        let shown: Vec<_> = tiles
            .iter()
            .map(|t| (t.id.as_str(), t.label.as_str(), t.value.as_str()))
            .collect();
        assert_eq!(
            shown,
            vec![
                ("disk:C:", "C:\\ (space)", "25%"),
                ("disk:D:", "D:\\ (space)", "75%")
            ]
        );
    }

    #[test]
    fn renders_a_distinct_io_tile_per_drive() {
        let mut snap = snapshot();
        let mut c = disk("C:", Some("C:\\"), 100, 25);
        c.busy_pct = Some(12.0);
        snap.disks = vec![c];
        let tiles = build_tiles(
            Some(&snap),
            &[disk_tile_id("C:"), disk_busy_tile_id("C:")],
            BITS,
        );
        let shown: Vec<_> = tiles
            .iter()
            .map(|t| (t.id.as_str(), t.label.as_str(), t.value.as_str()))
            .collect();
        assert_eq!(
            shown,
            vec![
                ("disk:C:", "C:\\ (space)", "25%"),
                ("disk-busy:C:", "C:\\ (I/O)", "12%")
            ]
        );
    }

    #[test]
    fn an_unreported_busy_pct_is_unknown_never_zero() {
        let mut snap = snapshot();
        snap.disks = vec![disk("C:", Some("C:\\"), 100, 25)];
        let tiles = build_tiles(Some(&snap), &[disk_busy_tile_id("C:")], BITS);
        assert_eq!(tiles.len(), 1);
        assert_eq!(tiles[0].value, UNKNOWN_VALUE);
        assert_eq!(tiles[0].raw, None);
    }

    #[test]
    fn unknown_values_show_a_dash_never_zero() {
        let wanted = ids(&[
            "cpu-load",
            "cpu-temp",
            "memory",
            "network-in",
            "network-out",
        ]);
        let tiles = build_tiles(None, &wanted, BITS);
        assert_eq!(tiles.len(), wanted.len());
        for tile in tiles {
            assert_eq!(tile.value, UNKNOWN_VALUE, "{}", tile.id);
            assert_eq!(tile.raw, None);
        }
    }

    #[test]
    fn unknown_tile_ids_are_dropped() {
        assert!(build_tiles(Some(&snapshot()), &ids(&["not-a-real-tile"]), BITS).is_empty());
    }

    #[test]
    fn is_percent_follows_the_id_not_the_formatted_value() {
        let mut snap = snapshot();
        snap.gpus = vec![gpu(55.0, 2 * GIB, 8 * GIB, 61.0)];
        let mut c = disk("C:", Some("C:\\"), 100, 25);
        c.busy_pct = Some(12.0);
        snap.disks = vec![c];
        snap.pressure = Some(pressure(1.0, 2.0, 3.0, None));
        let mut wanted = ids(&STATIC_TILE_IDS);
        wanted.extend([disk_tile_id("C:"), disk_busy_tile_id("C:")]);
        let tiles = build_tiles(Some(&snap), &wanted, BITS);
        for tile in &tiles {
            assert_eq!(tile.is_percent, is_percent_tile_id(&tile.id));
        }
        for id in ["memory", "gpu-vram"] {
            let tile = find(&tiles, id);
            assert!(!tile.value.ends_with('%'));
            assert!(tile.is_percent);
        }
    }

    #[test]
    fn resolve_falls_back_to_defaults_plus_current_drives() {
        let mut snap = snapshot();
        snap.disks = vec![disk("C:", None, 1, 1)];
        let mut expected = ids(&FULL_DEFAULT_TILE_IDS);
        expected.push("disk-busy:C:".into());
        assert_eq!(
            resolve_tile_ids(&FULL_DEFAULT_TILE_IDS, &Value::Null, Some(&snap), true),
            expected
        );
        assert_eq!(
            resolve_tile_ids(
                &COMPACT_DEFAULT_TILE_IDS,
                &json!({ "tiles": null }),
                Some(&snap),
                false
            ),
            ids(&COMPACT_DEFAULT_TILE_IDS)
        );
    }

    #[test]
    fn resolve_uses_the_explicit_order_including_an_empty_selection() {
        assert_eq!(
            resolve_tile_ids(
                &FULL_DEFAULT_TILE_IDS,
                &json!({ "tiles": ["memory", "cpu-load"] }),
                None,
                true
            ),
            ids(&["memory", "cpu-load"])
        );
        assert!(
            resolve_tile_ids(&FULL_DEFAULT_TILE_IDS, &json!({ "tiles": [] }), None, true)
                .is_empty()
        );
    }

    #[test]
    fn a_saved_disk_id_keeps_meaning_used_space() {
        assert_eq!(
            resolve_tile_ids(
                &FULL_DEFAULT_TILE_IDS,
                &json!({ "tiles": ["disk:C:"] }),
                None,
                true
            ),
            ids(&["disk:C:"])
        );
    }

    #[test]
    fn malformed_settings_are_ignored() {
        for settings in [json!({ "tiles": "cpu-load" }), json!("nonsense")] {
            assert_eq!(
                resolve_tile_ids(&FULL_DEFAULT_TILE_IDS, &settings, None, false),
                ids(&FULL_DEFAULT_TILE_IDS)
            );
        }
    }

    #[test]
    fn chart_scale_accepts_unset_dynamic_and_absolute() {
        assert_eq!(resolve_chart_config(&json!({ "tiles": null })).scale, None);
        assert_eq!(
            resolve_chart_config(&json!({ "tiles": null, "chartScale": "dynamic" })).scale,
            Some(ChartScale::Dynamic)
        );
        assert_eq!(
            resolve_chart_config(&json!({ "tiles": null, "chartScale": "absolute" })).scale,
            Some(ChartScale::Absolute)
        );
    }

    #[test]
    fn chart_scale_rejects_malformed_values() {
        for settings in [
            json!({ "tiles": null, "chartScale": "bogus" }),
            json!({ "tiles": null, "chartScale": 1 }),
            Value::Null,
            json!("nonsense"),
        ] {
            assert_eq!(resolve_chart_config(&settings).scale, None, "{settings}");
        }
    }

    #[test]
    fn tile_settings_round_trip() {
        let settings = TileSettings {
            tiles: Some(ids(&["memory"])),
            chart_scale: Some(ChartScale::Dynamic),
            temp_range: TempRange::new(20.0, 90.0),
            colors: [("memory".to_owned(), ItemColor::parse("#ff8800").unwrap())].into(),
            network_interfaces: Some(ids(&["Ethernet", "Wi-Fi"])),
            network_absolute: true,
        };
        assert_eq!(
            settings.to_value()["networkInterfaces"],
            json!(["Ethernet", "Wi-Fi"])
        );
        assert_eq!(settings.to_value()["networkAbsolute"], json!(true));
        assert_eq!(
            settings.to_value()["colors"],
            json!({ "memory": "#ff8800" })
        );
        assert_eq!(TileSettings::parse(&settings.to_value()), Some(settings));
        assert_eq!(TileSettings::default().to_value(), json!({ "tiles": null }));
    }

    #[test]
    fn settings_without_colors_load_and_write_back_unchanged() {
        let old = json!({ "tiles": ["cpu-load", "memory"], "chartScale": "dynamic" });
        let parsed = TileSettings::parse(&old).unwrap();
        assert!(parsed.colors.is_empty());
        assert_eq!(parsed.to_value(), old);
    }

    #[test]
    fn invalid_color_entries_are_dropped_and_the_tiles_still_parse() {
        let parsed = TileSettings::parse(&json!({
            "tiles": ["cpu-load", "memory", "gpu-load", "network-in"],
            "colors": {
                "cpu-load": "#00ff00",
                "memory": "#00ff0080",
                "gpu-load": "00ff00",
                "network-in": 7,
                "disk:C:": "teal"
            }
        }))
        .unwrap();
        assert_eq!(parsed.tiles.as_ref().map(Vec::len), Some(4));
        assert_eq!(
            parsed.colors.keys().map(String::as_str).collect::<Vec<_>>(),
            ["cpu-load"]
        );
        let not_a_map = TileSettings::parse(&json!({ "tiles": null, "colors": "red" })).unwrap();
        assert!(not_a_map.colors.is_empty());
    }

    #[test]
    fn item_colors_are_opaque_and_round_trip_as_hex() {
        let color = ItemColor::parse("#3fd0ff").unwrap();
        assert_eq!(color.to_hex(), "#3fd0ff");
        assert_eq!(color.color(), Color::from_rgb8(0x3f, 0xd0, 0xff));
        for bad in ["#3fd0ff80", "3fd0ff", "#3fd0f", "#zzzzzz", ""] {
            assert_eq!(ItemColor::parse(bad), None, "{bad}");
        }
        let translucent = Color::from_rgba8(255, 0, 0, 0.5);
        assert_eq!(ItemColor::new(translucent).to_hex(), "#ff0000");
    }

    #[test]
    fn every_known_tile_id_reports_the_group_its_tile_uses() {
        let mut snap = snapshot();
        snap.gpus = vec![gpu(55.0, 2 * GIB, 8 * GIB, 61.0)];
        snap.disks = vec![disk("C:", Some("C:\\"), 100, 25)];
        snap.pressure = Some(pressure(1.0, 2.0, 3.0, None));
        let mut wanted = ids(&STATIC_TILE_IDS);
        wanted.extend([disk_tile_id("C:"), disk_busy_tile_id("C:")]);
        let tiles = build_tiles(Some(&snap), &wanted, BITS);
        assert_eq!(tiles.len(), wanted.len());
        for tile in &tiles {
            assert_eq!(TileGroup::of(&tile.id), Some(tile.group), "{}", tile.id);
        }
        assert_eq!(TileGroup::of("not-a-real-tile"), None);
    }

    #[test]
    fn settings_without_temperature_keys_load_the_default_range() {
        let parsed = TileSettings::parse(&json!({ "tiles": null })).unwrap();
        assert_eq!(
            parsed.temp_range,
            TempRange {
                min: 0.0,
                max: 100.0
            }
        );
        let custom = resolve_chart_config(&json!({ "tiles": null, "tempMin": 20, "tempMax": 90 }));
        assert_eq!(
            custom.temp_range,
            TempRange {
                min: 20.0,
                max: 90.0
            }
        );
    }

    #[test]
    fn an_unordered_or_malformed_temperature_range_falls_back() {
        for settings in [
            json!({ "tiles": null, "tempMin": 90, "tempMax": 20 }),
            json!({ "tiles": null, "tempMin": 50, "tempMax": 50 }),
            json!({ "tiles": null, "tempMin": "hot", "tempMax": 80 }),
        ] {
            assert_eq!(
                resolve_chart_config(&settings).temp_range,
                TempRange::DEFAULT,
                "{settings}"
            );
        }
    }

    #[test]
    fn temperature_ids_are_the_two_celsius_tiles() {
        assert!(is_temperature_tile_id("cpu-temp") && is_temperature_tile_id("gpu-temp"));
        assert!(!is_temperature_tile_id("cpu-load") && !is_temperature_tile_id("memory"));
    }

    #[test]
    fn available_ids_list_both_drive_tiles_per_current_drive() {
        let mut snap = snapshot();
        snap.disks = vec![disk("C:", Some("C:\\"), 1, 1)];
        let available = available_tile_ids(Some(&snap));
        assert!(available.contains(&"disk:C:".to_owned()));
        assert!(available.contains(&"disk-busy:C:".to_owned()));
        let bare = available_tile_ids(None);
        assert!(!bare.contains(&"disk:C:".to_owned()));
        assert!(!bare.contains(&"disk-busy:C:".to_owned()));
    }

    #[test]
    fn drive_labels_fall_back_to_the_raw_name_once_gone() {
        let mut snap = snapshot();
        snap.disks = vec![disk("C:", Some("C:\\"), 1, 1)];
        assert_eq!(tile_label("disk:C:", Some(&snap)), "C:\\ (space)");
        assert_eq!(tile_label("disk:C:", None), "C: (space)");
        assert_eq!(tile_label("disk-busy:C:", Some(&snap)), "C:\\ (I/O)");
        assert_eq!(tile_label("disk-busy:C:", None), "C: (I/O)");
        assert_eq!(tile_label("cpu-load", None), "CPU");
    }

    fn two_adapters() -> ResourceSnapshot {
        let mut snap = snapshot();
        let mut eth = interface("Ethernet", Some(1000.0), Some(10.0));
        eth.effective_link_speed = Some(uplink_proto::resources::EffectiveLinkSpeed::resolve(
            None,
            Some(2_000_000_000),
        ));
        snap.interfaces = vec![eth, interface("Wi-Fi", Some(500.0), Some(20.0))];
        snap
    }

    #[test]
    fn network_ids_split_into_direction_and_adapter() {
        assert_eq!(
            network_tile_parts("network-in"),
            Some((NetworkDirection::In, None))
        );
        assert_eq!(
            network_tile_parts("network-out@Wi-Fi"),
            Some((NetworkDirection::Out, Some("Wi-Fi")))
        );
        assert_eq!(
            network_tile_parts("network-in@eth0@vlan"),
            Some((NetworkDirection::In, Some("eth0@vlan")))
        );
        for bad in ["network-in@", "network-inx", "network", "cpu-load"] {
            assert_eq!(network_tile_parts(bad), None, "{bad}");
        }
        assert_eq!(
            network_interface_tile_id(NetworkDirection::Out, "Wi-Fi"),
            "network-out@Wi-Fi"
        );
        assert_eq!(
            TileGroup::of("network-in@Ethernet"),
            Some(TileGroup::Network)
        );
        assert!(!is_percent_tile_id("network-in@Ethernet"));
    }

    #[test]
    fn every_interface_gets_an_in_and_out_tile_in_the_picker() {
        let available = available_tile_ids(Some(&two_adapters()));
        for id in [
            "network-in@Ethernet",
            "network-out@Ethernet",
            "network-in@Wi-Fi",
            "network-out@Wi-Fi",
        ] {
            assert!(available.contains(&id.to_owned()), "{id}");
        }
        assert!(!available_tile_ids(None).iter().any(|id| id.contains('@')));
        assert_eq!(tile_label("network-out@Wi-Fi", None), "Wi-Fi Out");
    }

    #[test]
    fn a_per_interface_tile_reads_one_adapter_and_its_own_link_speed() {
        let snap = two_adapters();
        let tiles = build_tiles(
            Some(&snap),
            &ids(&["network-in@Ethernet", "network-out@Wi-Fi"]),
            BITS,
        );
        assert_eq!(tiles[0].raw, Some(1000.0));
        assert_eq!(tiles[0].label, "Ethernet In");
        assert_eq!(tiles[0].link_max_bytes_per_sec, Some(250_000_000.0));
        assert_eq!(tiles[1].raw, Some(20.0));
        assert_eq!(tiles[1].link_max_bytes_per_sec, Some(125_000_000.0));
    }

    #[test]
    fn a_missing_interface_keeps_its_tile_as_unknown_without_a_link_max() {
        let tiles = build_tiles(Some(&two_adapters()), &ids(&["network-in@Unplugged"]), BITS);
        assert_eq!(tiles.len(), 1);
        assert_eq!(tiles[0].value, UNKNOWN_VALUE);
        assert_eq!(tiles[0].raw, None);
        assert_eq!(tiles[0].link_max_bytes_per_sec, None);
    }

    #[test]
    fn the_aggregate_sums_only_the_selected_interfaces() {
        let snap = two_adapters();
        let wanted = ids(&["network-in"]);
        let all = build_tiles(Some(&snap), &wanted, BITS);
        assert_eq!(all[0].raw, Some(1500.0));
        assert_eq!(all[0].link_max_bytes_per_sec, Some(375_000_000.0));
        let wifi = build_tiles_with(
            Some(&snap),
            &wanted,
            BITS,
            &NetworkSelection::only(ids(&["Wi-Fi"])),
        );
        assert_eq!(wifi[0].raw, Some(500.0));
        assert_eq!(wifi[0].link_max_bytes_per_sec, Some(125_000_000.0));
        let none_present = build_tiles_with(
            Some(&snap),
            &wanted,
            BITS,
            &NetworkSelection::only(ids(&["gone"])),
        );
        assert_eq!(none_present[0].raw, None);
        assert_eq!(none_present[0].link_max_bytes_per_sec, None);
    }

    #[test]
    fn network_settings_default_to_every_interface_and_automatic_scale() {
        let parsed = TileSettings::parse(&json!({ "tiles": null })).unwrap();
        assert_eq!(parsed.network_interfaces, None);
        assert!(!parsed.network_absolute);
        assert_eq!(parsed.to_value(), json!({ "tiles": null }));
        let settings = json!({
            "tiles": null, "networkInterfaces": ["Ethernet"], "networkAbsolute": true
        });
        assert!(resolve_chart_config(&settings).network_absolute);
        assert!(resolve_network_selection(&settings).includes("Ethernet"));
        assert!(!resolve_network_selection(&settings).includes("Wi-Fi"));
        for malformed in [
            json!({ "tiles": null, "networkInterfaces": [] }),
            json!({ "tiles": null, "networkInterfaces": [1] }),
            json!({ "tiles": null, "networkInterfaces": "Ethernet" }),
        ] {
            assert_eq!(
                resolve_network_selection(&malformed),
                NetworkSelection::all()
            );
        }
    }

    #[test]
    fn percent_ids_are_exactly_the_bounded_readings() {
        for id in ["cpu-load", "memory", "gpu-load", "gpu-vram"] {
            assert!(is_percent_tile_id(id), "{id}");
        }
        for id in ["cpu-temp", "gpu-temp", "network-in", "network-out"] {
            assert!(!is_percent_tile_id(id), "{id}");
        }
        assert!(is_percent_tile_id(&disk_tile_id("C:")));
        assert!(is_percent_tile_id(&disk_busy_tile_id(
            "some-drive-not-currently-plugged-in"
        )));
        assert!(!is_percent_tile_id("not-a-real-tile"));
    }
}
