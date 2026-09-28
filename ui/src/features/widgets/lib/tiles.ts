import type { generated } from "../../../app/ipc/pillars";
import type { Theme } from "../../../design/tokens/themes";
import { currentNetworkRateUnit, formatNetworkRate } from "../../../lib/networkRate";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

const UNKNOWN = "—";
const GIB = 1024 ** 3;
const DISK_PREFIX = "disk:";
/** New in 14-15: disk I/O-utilisation tiles, kept as a separate id prefix from `disk:` (used-space)
 * rather than reinterpreting it - see the migration decision in `temp/todo/14-15-widget-tile-model.md`. */
const DISK_BUSY_PREFIX = "disk-busy:";

/** Colour group a tile belongs to - one accent per metric family (plan: "one hue per metric group"). */
export type TileGroup = "cpu" | "memory" | "gpu" | "network" | "disk";

/** One tile's resolved display state, rebuilt from each feed snapshot by `buildTiles`. */
export interface TileValue {
  id: string;
  group: TileGroup;
  label: string;
  value: string;
  /** Raw numeric reading behind `value`, for the sparkline - `null` keeps the point out of the
   * buffer rather than plotting a fabricated zero (see `Tile`). */
  raw: number | null;
  /** Whether `raw` is a bounded 0-100 percentage - always `isPercentTileId(id)` (20-8). `Tile.tsx`'s
   * `percentYRange` reads this instead of sniffing `value` for a `%` suffix: memory and GPU VRAM
   * are percent-shaped but format `value` as `"3.5 / 16.0 GiB"`, which never ends in `%`, so the
   * old string check silently left them auto-scaling instead of pinned to [0, 100]. */
  isPercent: boolean;
}

/** Every tile-based body's settings shape. `tiles: null` means "use the type's own default set". */
export interface TileWidgetSettings {
  tiles: string[] | null;
  /**
   * Sparkline y-axis for percent-shaped tiles (`Tile.tsx`'s `percentYRange`) - `"absolute"` pins
   * `[0, 100]`, `"dynamic"` auto-scales even a percent tile. Additive and optional so every
   * existing saved `{ tiles: [...] }` blob (no `chartScale` key) keeps parsing; `undefined` is
   * treated as `"absolute"`, which is today's only behaviour (percent tiles are already pinned),
   * so nothing regresses for a widget that never sets it. Non-percent tiles (°C, bytes/sec) always
   * auto-scale regardless of this setting - no defined ceiling exists for them to pin to.
   */
  chartScale?: "dynamic" | "absolute";
}

/** Theme CSS var per group, resolved by `ThemeProvider` - see `design/tokens/themes.ts`. Fine for
 * DOM styles (e.g. the tile border), which the browser resolves against the element's computed
 * style, but NOT for canvas drawing - `CanvasRenderingContext2D`/uPlot's `stroke` option never
 * resolves `var(...)`, so an unresolved reference silently falls back to black. Use
 * `tileGroupChartColor` for the sparkline's stroke instead. */
const GROUP_COLOR_VARS: Record<TileGroup, string> = {
  cpu: "var(--au-color-accent-primary)",
  memory: "var(--au-color-accent-secondary)",
  gpu: "var(--au-color-status-success)",
  network: "var(--au-color-status-info)",
  disk: "var(--au-color-status-warning)",
};

export function tileGroupColor(group: TileGroup): string {
  return GROUP_COLOR_VARS[group];
}

/** Same per-group colour as `tileGroupColor`, resolved to a concrete value from the active theme
 * rather than a `var(...)` reference - required for the sparkline's canvas stroke (see the note
 * above). Mirrors `GROUP_COLOR_VARS`' mapping 1:1. */
export function tileGroupChartColor(group: TileGroup, theme: Theme): string {
  switch (group) {
    case "cpu":
      return theme.colors.accent.primary;
    case "memory":
      return theme.colors.accent.secondary;
    case "gpu":
      return theme.colors.status.success;
    case "network":
      return theme.colors.status.info;
    case "disk":
      return theme.colors.status.warning;
  }
}

function percent(value: number | null | undefined): string {
  return value === null || value === undefined || !Number.isFinite(value)
    ? UNKNOWN
    : `${Math.round(value)}%`;
}

/** Unknown totals (0 or missing) never render as a fabricated "0.0 GiB". */
function pair(
  used: number | null | undefined,
  total: number | null | undefined,
  unit: string,
  scale: number,
): string {
  if (!total || total <= 0 || used === null || used === undefined || !Number.isFinite(used))
    return UNKNOWN;
  return `${(used / scale).toFixed(1)} / ${(total / scale).toFixed(1)} ${unit}`;
}

function celsius(value: number | null | undefined): string {
  return value === null || value === undefined || !Number.isFinite(value)
    ? UNKNOWN
    : `${Math.round(value)}°C`;
}

/**
 * Item 20-5: reads the network rate unit preference from `uiStore` on every call (rather than a
 * hook) since this is a plain formatter, not a component - see `currentNetworkRateUnit`'s doc for
 * why that still reflects a changed setting without restart. The null/non-finite check stays
 * local so an unknown network reading keeps this file's own `UNKNOWN` ("—"), not
 * `formatNetworkRate`'s own "unknown" text.
 */
function bytesPerSec(value: number | null): string {
  if (value === null || !Number.isFinite(value)) return UNKNOWN;
  return formatNetworkRate(value, currentNetworkRateUnit());
}

/** Static tile ids, independent of how much hardware is reported - the picker's base catalog. */
export const STATIC_TILE_IDS = [
  "cpu-load",
  "cpu-temp",
  "memory",
  "gpu-load",
  "gpu-vram",
  "gpu-temp",
  "network-in",
  "network-out",
] as const;
export type StaticTileId = (typeof STATIC_TILE_IDS)[number];

const STATIC_TILE_LABELS: Record<StaticTileId, string> = {
  "cpu-load": "CPU",
  "cpu-temp": "CPU Temp",
  memory: "Memory",
  "gpu-load": "GPU",
  "gpu-vram": "GPU VRAM",
  "gpu-temp": "GPU Temp",
  "network-in": "Network In",
  "network-out": "Network Out",
};

export function diskTileId(diskName: string): string {
  return `${DISK_PREFIX}${diskName}`;
}

/** The drive a `disk:<name>` (used-space) tile id names, or `null` for any other id - including a
 * `disk-busy:<name>` id, which is a distinct prefix (see `diskBusyNameFromTileId`). */
export function diskNameFromTileId(id: string): string | null {
  return id.startsWith(DISK_PREFIX) ? id.slice(DISK_PREFIX.length) : null;
}

export function diskBusyTileId(diskName: string): string {
  return `${DISK_BUSY_PREFIX}${diskName}`;
}

/** The drive a `disk-busy:<name>` (I/O utilisation) tile id names, or `null` for any other id. */
export function diskBusyNameFromTileId(id: string): string | null {
  return id.startsWith(DISK_BUSY_PREFIX) ? id.slice(DISK_BUSY_PREFIX.length) : null;
}

/** Default tile order for the full-strip layout (plan's design bullet); one tile per drive is
 * appended by `resolveTileIds` rather than listed here, since the set of drives is dynamic. */
export const FULL_DEFAULT_TILE_IDS: readonly StaticTileId[] = [
  "gpu-vram",
  "gpu-temp",
  "gpu-load",
  "cpu-temp",
  "cpu-load",
  "memory",
  "network-in",
  "network-out",
];

/** Default tile order for both compact layouts (plan's design bullet: "CPU, memory, GPU, network"). */
export const COMPACT_DEFAULT_TILE_IDS: readonly StaticTileId[] = [
  "cpu-load",
  "memory",
  "gpu-load",
  "network-in",
];

function isTileSettings(settings: unknown): settings is TileWidgetSettings {
  if (typeof settings !== "object" || settings === null || !("tiles" in settings)) return false;
  const tiles = (settings as { tiles: unknown }).tiles;
  if (tiles !== null && !(Array.isArray(tiles) && tiles.every((t) => typeof t === "string")))
    return false;
  if ("chartScale" in settings) {
    const chartScale = (settings as { chartScale: unknown }).chartScale;
    if (chartScale !== undefined && chartScale !== "dynamic" && chartScale !== "absolute")
      return false;
  }
  return true;
}

/** The widget's own tile order from `widget.settings`, or `defaultIds` (+ one I/O-utilisation tile
 * per currently reported drive when `includeDisks` - the new default per the migration decision;
 * see `diskBusyTileId`) when settings has no explicit list yet. An explicit empty array is a valid
 * choice (no tiles), so this checks `!== null` rather than truthiness. */
export function resolveTileIds(
  defaultIds: readonly string[],
  settings: unknown,
  snapshot: ResourceSnapshot | null,
  includeDisks: boolean,
): string[] {
  const custom = isTileSettings(settings) ? settings.tiles : null;
  if (custom !== null) return custom;
  const disks =
    includeDisks && snapshot ? snapshot.disks.map((disk) => diskBusyTileId(disk.name)) : [];
  return [...defaultIds, ...disks];
}

/** The widget's own chart-scale choice from `widget.settings`, or `undefined` when unset/invalid -
 * see `TileWidgetSettings.chartScale`'s doc for what `undefined` means to `Tile`. */
export function resolveChartScale(settings: unknown): "dynamic" | "absolute" | undefined {
  return isTileSettings(settings) ? settings.chartScale : undefined;
}

/** Every tile id the settings picker should offer: every static id, plus both the I/O-utilisation
 * and used-space tile per drive currently reported. */
export function availableTileIds(snapshot: ResourceSnapshot | null): string[] {
  const disks = snapshot?.disks ?? [];
  return [
    ...STATIC_TILE_IDS,
    ...disks.map((disk) => diskBusyTileId(disk.name)),
    ...disks.map((disk) => diskTileId(disk.name)),
  ];
}

/** A tile id's label for the picker - static ids use a fixed label; a drive id looks up its
 * current mount point/name (falling back to the raw drive name once it's no longer reported) and
 * appends the same "(space)"/"(I/O)" suffix `diskTile`/`diskBusyTile` render on the live tile
 * (Decision 2), so the two are never ambiguous in the picker either. */
export function tileLabel(id: string, snapshot: ResourceSnapshot | null): string {
  const busyName = diskBusyNameFromTileId(id);
  if (busyName !== null) {
    const disk = snapshot?.disks.find((d) => d.name === busyName);
    return `${disk ? (disk.mount_point ?? disk.name) : busyName} (I/O)`;
  }
  const diskName = diskNameFromTileId(id);
  if (diskName !== null) {
    const disk = snapshot?.disks.find((d) => d.name === diskName);
    return `${disk ? (disk.mount_point ?? disk.name) : diskName} (space)`;
  }
  return STATIC_TILE_LABELS[id as StaticTileId] ?? id;
}

/** Every static id's own shape: `true` when its `raw` is a bounded 0-100 percentage (the only
 * shape a `Gauge` ring can draw), `false` otherwise. Keyed 1:1 with the builder that actually
 * computes each id below (`cpuLoadTile` etc.) rather than duplicated as a second, hand-maintained
 * id list somewhere else - `Record<StaticTileId, boolean>` makes the mapping exhaustive, so adding
 * a new id to `STATIC_TILE_IDS` without deciding its shape here is a compile error, not a silent
 * drift (see `isPercentTileId`'s doc for the defect this replaces). */
const STATIC_TILE_PERCENT: Record<StaticTileId, boolean> = {
  "cpu-load": true,
  "cpu-temp": false,
  memory: true,
  "gpu-load": true,
  "gpu-vram": true,
  "gpu-temp": false,
  "network-in": false,
  "network-out": false,
};

/**
 * Gauge-eligibility test (17-7 Decision 2): a `Gauge` ring needs a bounded `[0, 100]` reading, so
 * the real constraint on what gauges can render is a tile's VALUE SHAPE, not its identity.
 * `disk:`/`disk-busy:` ids are always percent-shaped - `diskTile`/`diskBusyTile` both compute a
 * used/total or `busy_pct` percentage for every drive, so this reuses the same prefix helpers
 * `computeTile` itself dispatches on rather than naming drives here. Static ids read
 * `STATIC_TILE_PERCENT` above.
 *
 * Deliberately independent of whether the snapshot currently resolves `id` - a `disk-busy:<name>`
 * id for a drive that's momentarily unreported, or `gpu-load` with no GPU plugged in, both stay
 * percent-eligible. Hardware presence is a separate, pre-existing "hide, don't drop" contract
 * `buildTiles` already owns (see `computeTile`'s per-builder `null` returns); this only answers
 * the shape question, so a gauges picker built on this never flickers an option in and out purely
 * because a drive disconnected. Unknown ids (never produced by `availableTileIds`) are
 * conservatively `false`.
 */
export function isPercentTileId(id: string): boolean {
  if (diskNameFromTileId(id) !== null || diskBusyNameFromTileId(id) !== null) return true;
  return STATIC_TILE_PERCENT[id as StaticTileId] ?? false;
}

function cpuLoadTile(snapshot: ResourceSnapshot | null): TileValue {
  const coreCount = snapshot?.cpu.per_core_pct.length ?? 0;
  return {
    id: "cpu-load",
    group: "cpu",
    label: coreCount > 0 ? `CPU (${coreCount}c)` : "CPU",
    value: percent(snapshot?.cpu.total_pct),
    raw: snapshot?.cpu.total_pct ?? null,
    isPercent: isPercentTileId("cpu-load"),
  };
}

/** `snapshot.temperatures` only ever reports CPU/motherboard sensors (see
 * `TemperaturesPanel`'s "CPU / motherboard" panel) - preferring a reading whose label mentions
 * "cpu" picks the right one when a chip reports several (e.g. per-core readings). Exported so
 * the sparkline seed (`tileSeed.ts`) reads history for exactly the sensor this tile shows. */
export function cpuTempReading(
  snapshot: ResourceSnapshot | null,
): generated.resources.TemperatureReading | null {
  const readings = snapshot?.temperatures ?? [];
  return readings.find((t) => /cpu/i.test(t.label)) ?? readings[0] ?? null;
}

function cpuTempTile(snapshot: ResourceSnapshot | null): TileValue {
  const reading = cpuTempReading(snapshot);
  return {
    id: "cpu-temp",
    group: "cpu",
    label: "CPU Temp",
    value: celsius(reading?.celsius),
    raw: reading?.celsius ?? null,
    isPercent: isPercentTileId("cpu-temp"),
  };
}

function memoryTile(snapshot: ResourceSnapshot | null): TileValue {
  const total = snapshot?.memory.total_bytes;
  const used = snapshot?.memory.used_bytes;
  const raw =
    total && total > 0 && used !== undefined && Number.isFinite(used) ? (used / total) * 100 : null;
  return {
    id: "memory",
    group: "memory",
    label: "Memory",
    value: pair(used, total, "GiB", GIB),
    raw,
    isPercent: isPercentTileId("memory"),
  };
}

type GpuField = "load" | "vram" | "temp";

/** `null` (hidden, not "unknown") when the snapshot reports no GPU - missing hardware, per the plan. */
function gpuTile(snapshot: ResourceSnapshot | null, field: GpuField): TileValue | null {
  const gpu = snapshot?.gpus[0];
  if (!gpu) return null;
  if (field === "load") {
    return {
      id: "gpu-load",
      group: "gpu",
      label: "GPU",
      value: percent(gpu.util_pct),
      raw: gpu.util_pct,
      isPercent: isPercentTileId("gpu-load"),
    };
  }
  if (field === "temp") {
    return {
      id: "gpu-temp",
      group: "gpu",
      label: "GPU Temp",
      value: celsius(gpu.temperature_c),
      raw: gpu.temperature_c,
      isPercent: isPercentTileId("gpu-temp"),
    };
  }
  const raw =
    gpu.memory_total_bytes && gpu.memory_total_bytes > 0 && gpu.memory_used_bytes !== null
      ? (gpu.memory_used_bytes / gpu.memory_total_bytes) * 100
      : null;
  return {
    id: "gpu-vram",
    group: "gpu",
    label: "GPU VRAM",
    value: pair(gpu.memory_used_bytes, gpu.memory_total_bytes, "GiB", GIB),
    raw,
    isPercent: isPercentTileId("gpu-vram"),
  };
}

function networkTile(snapshot: ResourceSnapshot | null, direction: "in" | "out"): TileValue {
  const interfaces = snapshot?.interfaces ?? [];
  let total = 0;
  let known = false;
  for (const iface of interfaces) {
    const bps = direction === "in" ? iface.rx_bps : iface.tx_bps;
    if (bps !== null) {
      total += bps;
      known = true;
    }
  }
  return {
    id: direction === "in" ? "network-in" : "network-out",
    group: "network",
    label: direction === "in" ? "Network In" : "Network Out",
    value: bytesPerSec(known ? total : null),
    raw: known ? total : null,
    isPercent: isPercentTileId(direction === "in" ? "network-in" : "network-out"),
  };
}

/** Used-space percent (`disk:<name>`) - the original disk tile, kept exactly as-is for any saved
 * config that already names it (see the migration decision). `null` (hidden) once the named drive
 * is no longer reported - missing hardware, per the plan. Labelled "(space)" so it can never be
 * mistaken for the newer I/O-utilisation tile below (Decision 2). */
function diskTile(id: string, snapshot: ResourceSnapshot | null): TileValue | null {
  const name = diskNameFromTileId(id);
  const disk = name !== null ? snapshot?.disks.find((d) => d.name === name) : undefined;
  if (!disk) return null;
  const raw = disk.total_bytes > 0 ? (disk.used_bytes / disk.total_bytes) * 100 : null;
  return {
    id,
    group: "disk",
    label: `${disk.mount_point ?? disk.name} (space)`,
    value: percent(raw),
    raw,
    isPercent: isPercentTileId(id),
  };
}

/** I/O-utilisation percent (`disk-busy:<name>`, 14-10's `busy_pct`) - the new default disk reading
 * (see the migration decision). `null` (hidden) once the named drive is no longer reported, or
 * when `busy_pct` itself is unreported for this drive - unknown, never a fabricated 0, per 14-10's
 * own contract for the field. Labelled "(I/O)" so it can never be mistaken for `diskTile`'s
 * used-space reading (Decision 2). */
function diskBusyTile(id: string, snapshot: ResourceSnapshot | null): TileValue | null {
  const name = diskBusyNameFromTileId(id);
  const disk = name !== null ? snapshot?.disks.find((d) => d.name === name) : undefined;
  if (!disk) return null;
  const raw = disk.busy_pct ?? null;
  return {
    id,
    group: "disk",
    label: `${disk.mount_point ?? disk.name} (I/O)`,
    value: percent(raw),
    raw,
    isPercent: isPercentTileId(id),
  };
}

/** Resolves one tile id to its current display state, or `null` when the id is unknown or names
 * hardware the snapshot doesn't report. */
function computeTile(id: string, snapshot: ResourceSnapshot | null): TileValue | null {
  if (id.startsWith(DISK_BUSY_PREFIX)) return diskBusyTile(id, snapshot);
  if (id.startsWith(DISK_PREFIX)) return diskTile(id, snapshot);
  switch (id) {
    case "cpu-load":
      return cpuLoadTile(snapshot);
    case "cpu-temp":
      return cpuTempTile(snapshot);
    case "memory":
      return memoryTile(snapshot);
    case "gpu-load":
      return gpuTile(snapshot, "load");
    case "gpu-vram":
      return gpuTile(snapshot, "vram");
    case "gpu-temp":
      return gpuTile(snapshot, "temp");
    case "network-in":
      return networkTile(snapshot, "in");
    case "network-out":
      return networkTile(snapshot, "out");
    default:
      return null;
  }
}

/**
 * Maps a widget's configured tile ids to their current display state (plan step 1). Unknown ids
 * and hardware the snapshot doesn't report (no GPU, an unplugged drive) are dropped rather than
 * shown as an "unknown" tile - everything else always renders, with a dash for a reading that
 * simply isn't available yet.
 */
export function buildTiles(
  snapshot: ResourceSnapshot | null,
  tileIds: readonly string[],
): TileValue[] {
  const tiles: TileValue[] = [];
  for (const id of tileIds) {
    const tile = computeTile(id, snapshot);
    if (tile) tiles.push(tile);
  }
  return tiles;
}
