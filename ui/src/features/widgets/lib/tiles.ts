import type { generated } from "../../../app/ipc/pillars";
import type { Theme } from "../../../design/tokens/themes";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

const UNKNOWN = "—";
const GIB = 1024 ** 3;
const DISK_PREFIX = "disk:";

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
}

/** Every tile-based body's settings shape. `tiles: null` means "use the type's own default set". */
export interface TileWidgetSettings {
  tiles: string[] | null;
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

function bytesPerSec(value: number | null): string {
  if (value === null || !Number.isFinite(value)) return UNKNOWN;
  if (value < 1024) return `${value.toFixed(0)} B/s`;
  if (value < 1024 ** 2) return `${(value / 1024).toFixed(1)} KB/s`;
  return `${(value / 1024 ** 2).toFixed(1)} MB/s`;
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

/** The drive a `disk:<name>` tile id names, or `null` for any other id. */
export function diskNameFromTileId(id: string): string | null {
  return id.startsWith(DISK_PREFIX) ? id.slice(DISK_PREFIX.length) : null;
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
  return tiles === null || (Array.isArray(tiles) && tiles.every((t) => typeof t === "string"));
}

/** The widget's own tile order from `widget.settings`, or `defaultIds` (+ one tile per currently
 * reported drive when `includeDisks`) when settings has no explicit list yet. An explicit empty
 * array is a valid choice (no tiles), so this checks `!== null` rather than truthiness. */
export function resolveTileIds(
  defaultIds: readonly string[],
  settings: unknown,
  snapshot: ResourceSnapshot | null,
  includeDisks: boolean,
): string[] {
  const custom = isTileSettings(settings) ? settings.tiles : null;
  if (custom !== null) return custom;
  const disks = includeDisks && snapshot ? snapshot.disks.map((disk) => diskTileId(disk.name)) : [];
  return [...defaultIds, ...disks];
}

/** Every tile id the settings picker should offer: every static id, plus one per drive currently reported. */
export function availableTileIds(snapshot: ResourceSnapshot | null): string[] {
  return [...STATIC_TILE_IDS, ...(snapshot?.disks.map((disk) => diskTileId(disk.name)) ?? [])];
}

/** A tile id's label for the picker - static ids use a fixed label; a drive id looks up its
 * current mount point/name, falling back to the raw id once the drive is no longer reported. */
export function tileLabel(id: string, snapshot: ResourceSnapshot | null): string {
  const diskName = diskNameFromTileId(id);
  if (diskName !== null) {
    const disk = snapshot?.disks.find((d) => d.name === diskName);
    return disk ? (disk.mount_point ?? disk.name) : diskName;
  }
  return STATIC_TILE_LABELS[id as StaticTileId] ?? id;
}

function cpuLoadTile(snapshot: ResourceSnapshot | null): TileValue {
  const coreCount = snapshot?.cpu.per_core_pct.length ?? 0;
  return {
    id: "cpu-load",
    group: "cpu",
    label: coreCount > 0 ? `CPU (${coreCount}c)` : "CPU",
    value: percent(snapshot?.cpu.total_pct),
    raw: snapshot?.cpu.total_pct ?? null,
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
    };
  }
  if (field === "temp") {
    return {
      id: "gpu-temp",
      group: "gpu",
      label: "GPU Temp",
      value: celsius(gpu.temperature_c),
      raw: gpu.temperature_c,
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
  };
}

/** `null` (hidden) once the named drive is no longer reported - missing hardware, per the plan. */
function diskTile(id: string, snapshot: ResourceSnapshot | null): TileValue | null {
  const name = diskNameFromTileId(id);
  const disk = name !== null ? snapshot?.disks.find((d) => d.name === name) : undefined;
  if (!disk) return null;
  const raw = disk.total_bytes > 0 ? (disk.used_bytes / disk.total_bytes) * 100 : null;
  return {
    id,
    group: "disk",
    label: disk.mount_point ?? disk.name,
    value: percent(raw),
    raw,
  };
}

/** Resolves one tile id to its current display state, or `null` when the id is unknown or names
 * hardware the snapshot doesn't report. */
function computeTile(id: string, snapshot: ResourceSnapshot | null): TileValue | null {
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
