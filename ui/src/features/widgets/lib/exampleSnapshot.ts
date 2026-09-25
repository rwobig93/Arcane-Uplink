import type { generated } from "../../../app/ipc/pillars";
import { diskBusyNameFromTileId, diskNameFromTileId } from "./tiles";

type ResourceSnapshot = generated.resources.ResourceSnapshot;
type DiskStats = generated.resources.DiskStats;

const GIB = 1024 ** 3;

/**
 * One illustrative disk entry, named `name` - shared by `EXAMPLE_SNAPSHOT`'s own fixed disk and by
 * `exampleSnapshotForTile` (17-13), which re-synthesises this same shape under whatever drive name
 * the requested tile id actually carries. Sizes/`busy_pct` are round, illustrative numbers, not
 * real readings - `mount_point` is deliberately `null` since a preview built from an arbitrary id
 * has no real mount to report (see `diskTile`/`diskBusyTile` in `tiles.ts`, which both fall back to
 * `disk.name` when `mount_point` is `null`).
 */
function exampleDisk(name: string): DiskStats {
  return {
    name,
    mount_point: null,
    total_bytes: 512 * GIB,
    used_bytes: 256 * GIB,
    read_bps: null,
    write_bps: null,
    smart: null,
    busy_pct: 12,
  };
}

/**
 * A hand-authored, deliberately fixed `ResourceSnapshot` (17-8 Defect 1) - no clock reads, no
 * `Math.random()`, nothing derived from the machine this runs on. Feeds `TileSettingsEditor`'s
 * per-tile config preview, replacing the live `widgets://feed` subscription it used to hold open
 * per widget (N widgets meant N listeners plus N `widgets_feed_latest` round trips, kept alive
 * even while the picker's `Disclosure` was collapsed - see that file's own doc comment).
 *
 * A config-time preview only needs to LOOK like real data, not track it - a fixed snapshot means
 * the thumbnail never flickers between renders and a test asserting its content never flakes.
 * Values are round, obviously illustrative numbers rather than anything resembling a real
 * reading. No GPU is reported, matching the "hardware not currently present" branch
 * (`buildTiles` returns `null` for a GPU tile it can't build) so the picker's placeholder-instead
 * -of-preview fallback stays exercised by this fixture too.
 *
 * This is preview data only - it plays no part in drive DISCOVERY (which tile ids the picker
 * OFFERS). That still needs the real, currently-plugged-in set of drives, which
 * `TileSettingsEditor` gets from `driveSnapshot` (the live feed, subscribed once on the Widgets
 * page - see `WidgetSettingsEditorProps.driveSnapshot`'s doc) rather than from this fixture.
 *
 * Its one disk is named `"C:"` purely to give the non-drive-specific assertions in this file's own
 * test something to read - on Windows a disk's `name` is the VOLUME LABEL, not the mount point (14-10),
 * so this fixed name essentially never matches a real tile id. A `disk:`/`disk-busy:` preview never
 * reads this snapshot directly; it goes through `exampleSnapshotForTile` below instead (17-13).
 */
export const EXAMPLE_SNAPSHOT: ResourceSnapshot = {
  ts_unix_ms: 0,
  cpu: { total_pct: 42, per_core_pct: [], frequency_mhz: null },
  memory: {
    total_bytes: 16 * GIB,
    used_bytes: 8 * GIB,
    available_bytes: 8 * GIB,
    swap_total_bytes: 0,
    swap_used_bytes: 0,
  },
  disks: [exampleDisk("C:")],
  interfaces: [
    { name: "eth0", rx_bps: 1024 * 1024, tx_bps: 256 * 1024, rx_total_bytes: 0, tx_total_bytes: 0 },
  ],
  gpus: [],
  top_processes: [],
  system: { uptime_secs: 0, load_average: null },
  pressure: null,
  temperatures: [{ label: "CPU Package", celsius: 47 }],
  capabilities: {
    cpu_frequency_available: false,
    disk_io_available: false,
    gpu_available: false,
    per_process_gpu_available: false,
    pressure_available: false,
    load_average_available: false,
    temperatures_available: false,
    smart_available: false,
    cpu_temps_requires: null,
    cpu_temps_action_url: null,
  },
};

/**
 * The example snapshot to preview `id` with (17-13). A fixed fixture disk can never match every
 * real drive - the picker offers whatever `disk:<name>`/`disk-busy:<name>` ids the machine actually
 * reports (a Windows volume label, e.g. `disk:` for an unlabelled drive or `disk:Data`, per 14-10),
 * so a single hardcoded `"C:"` disk left every real drive tile falling back to the label-only
 * placeholder. Resolving per tile id instead means the preview always matches: when `id` names a
 * drive, this substitutes a synthesised `exampleDisk(name)` for `EXAMPLE_SNAPSHOT.disks` so
 * `buildTiles` finds it; every other id (including every `gpu-*` id) gets `EXAMPLE_SNAPSHOT`
 * unchanged, so the GPU family still falls back to the placeholder - that branch is deliberate
 * (`gpus: []` above) and stays exercised, not "fixed" by this.
 */
export function exampleSnapshotForTile(id: string): ResourceSnapshot {
  const diskName = diskNameFromTileId(id) ?? diskBusyNameFromTileId(id);
  if (diskName === null) return EXAMPLE_SNAPSHOT;
  return { ...EXAMPLE_SNAPSHOT, disks: [exampleDisk(diskName)] };
}
