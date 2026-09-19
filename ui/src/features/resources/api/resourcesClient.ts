import type { generated } from "../../../app/ipc/pillars";

type Command = generated.resources.Command;
type Topic = generated.resources.Topic;
type TimeRange = generated.query.TimeRange;
type SeriesKey = generated.resources.SeriesKey;
type ProcessSort = generated.resources.ProcessSort;

/**
 * Typed command/topic builders for the `resources` pillar, kept separate
 * from the hooks that call them (`hooks/`) so the wire shape is defined
 * once and is trivially unit-testable. Mirrors
 * `ui/src-tauri/src/ipc/pillars/mod.rs` via
 * `ui/src/app/ipc/pillars/generated/resources`. Every command is
 * `Read`-tier - this feature is monitoring-only per the plan's out-of-scope
 * note (process kill/priority actions are deferred to a future `Act`-tier
 * command).
 */
export const resourcesCommands = {
  snapshot: (): Command => ({ Read: "Snapshot" }),
  listSeries: (): Command => ({ Read: "ListSeries" }),
  history: (series: SeriesKey, range: TimeRange, maxPoints: number): Command => ({
    Read: { History: { series, query: { range, max_points: maxPoints } } },
  }),
  processes: (sort: ProcessSort, limit: number): Command => ({
    Read: { Processes: { sort, limit } },
  }),
  settings: (): Command => ({ Read: "Settings" }),
};

export const resourcesTopics = {
  // `include_processes: true` - this feature's process table view relies on
  // `Topic::Snapshot` carrying `top_processes` (unlike the widget feed,
  // which opts out; see `ui/src-tauri/src/widgets/broadcast.rs`, item 7-3).
  snapshot: (intervalMs: number): Topic => ({
    Snapshot: { interval_ms: intervalMs, include_processes: true },
  }),
};

/** Default 1s live cadence per the plan step 4 (overview HUD) / step 6 (heatmap). */
export const LIVE_INTERVAL_MS = 1000;

type Response = generated.resources.Response;
type ResponseKey = "Snapshot" | "Series" | "History" | "Processes" | "Settings";

/**
 * Narrows a `resources` pillar `Response` (which includes the bare string
 * `"Ack"`) down to one tagged variant's payload, or `null` when the reply
 * is absent/a different variant - used by every read hook so
 * `usePillarQuery` results stay `Data | null` (never a stale/mismatched
 * variant).
 */
export function pickResponse<V>(data: Response | null, key: ResponseKey): V | null {
  if (!data || typeof data !== "object" || !(key in data)) return null;
  return (data as Record<ResponseKey, V>)[key];
}
