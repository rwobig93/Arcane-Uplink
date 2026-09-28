import type { generated, PillarState } from "../../../app/ipc/pillars";
import type { StatCardStatus } from "../../../design";
import { currentNetworkRateUnit, formatNetworkRate } from "../../../lib/networkRate";
import { cpuPercent, memoryPercent } from "../../resources/lib/overviewMetrics";

type ResourceSnapshot = generated.resources.ResourceSnapshot;
type LiveView = generated.network.LiveView;
type AppTraffic = generated.network.AppTraffic;
type TargetStatus = generated.reachability.TargetStatus;
type TargetState = generated.reachability.TargetState;

export interface TileView {
  value: string | undefined;
  /**
   * Secondary figure shown beneath `value` (19-1) - e.g. the used/total
   * reading behind a short percentage. Optional and only ever set alongside
   * a known `value`; never fabricated when `value` is unknown.
   */
  detail?: string;
  status: StatCardStatus;
  /** Tooltip text explaining an unknown `value` - never set alongside a known value. */
  reason: string | undefined;
  loading: boolean;
}

/**
 * Why a tile's value is unknown - the degraded reason, the bridge error
 * kind, or "loading"/"no data yet" - never a fabricated placeholder.
 */
export function unknownReason(
  state: Pick<PillarState<unknown>, "degraded" | "error" | "loading">,
): string {
  if (state.degraded) return state.degraded.reason;
  if (state.error) return `error: ${state.error.kind}`;
  if (state.loading) return "loading live data";
  return "no data yet";
}

function unknownTile(reason: string, loading: boolean): TileView {
  return { value: undefined, status: "neutral", reason, loading };
}

/** Mirrors `resources`'s `OverviewHud` ring thresholds, so the overview tile's tone agrees with the Resources page. */
function percentStatus(pct: number): StatCardStatus {
  if (pct >= 90) return "danger";
  if (pct >= 70) return "warning";
  return "success";
}

/** CPU tile (plan step 1): live CPU % from the resources pillar. */
export function cpuTile(state: PillarState<ResourceSnapshot>): TileView {
  const pct = cpuPercent(state.data);
  if (pct === null) return unknownTile(unknownReason(state), state.loading);
  return {
    value: `${Math.round(pct)}%`,
    status: percentStatus(pct),
    reason: undefined,
    loading: false,
  };
}

function formatGiB(bytes: number): string {
  return (bytes / 1024 ** 3).toFixed(1);
}

/**
 * Memory tile (19-1): primary is a short percentage, like CPU, so it clamps
 * to the same fit-to-width font-size instead of tracking container width;
 * the used/total figure that used to be the whole value moves to `detail`.
 */
export function memoryTile(state: PillarState<ResourceSnapshot>): TileView {
  const snapshot = state.data;
  const pct = memoryPercent(snapshot);
  if (!snapshot || pct === null) return unknownTile(unknownReason(state), state.loading);
  const detail = `${formatGiB(snapshot.memory.used_bytes)} / ${formatGiB(snapshot.memory.total_bytes)} GB`;
  return {
    value: `${Math.round(pct)}%`,
    detail,
    status: percentStatus(pct),
    reason: undefined,
    loading: false,
  };
}

/**
 * Item 20-5: reads the network rate unit preference from `uiStore` on every call (rather than a
 * hook) since this is a plain formatter, not a component - see `currentNetworkRateUnit`'s doc for
 * why that still reflects a changed setting without restart.
 */
function formatRate(bytesPerSec: number): string {
  return formatNetworkRate(bytesPerSec, currentNetworkRateUnit());
}

/**
 * Sums one throughput direction across every app: `null` when no app
 * reports it (unknown - never fabricated as `0`), `0` when there are simply
 * no apps to sum (a real, currently-idle reading).
 */
function sumDirection(apps: AppTraffic[], key: "tx_bps" | "rx_bps"): number | null {
  if (apps.length === 0) return 0;
  let total = 0;
  let known = false;
  for (const app of apps) {
    const value = app[key];
    if (value !== null) {
      total += value;
      known = true;
    }
  }
  return known ? total : null;
}

/**
 * Network tile (19-1): primary is a single combined throughput figure (up +
 * down summed), short like CPU's percentage; the up/down split that used to
 * be the whole value moves to `detail`.
 */
export function networkTile(state: PillarState<LiveView>): TileView {
  const apps = state.data?.apps ?? null;
  if (!apps) return unknownTile(unknownReason(state), state.loading);
  const up = sumDirection(apps, "tx_bps");
  const down = sumDirection(apps, "rx_bps");
  if (up === null || down === null)
    return unknownTile("throughput not reported in this mode", false);
  return {
    value: formatRate(up + down),
    detail: `↑ ${formatRate(up)} / ↓ ${formatRate(down)}`,
    status: "info",
    reason: undefined,
    loading: false,
  };
}

const STATE_SEVERITY: Record<TargetState, number> = { Up: 0, Unknown: 1, Degraded: 2, Down: 3 };
const STATE_STATUS: Record<TargetState, StatCardStatus> = {
  Up: "success",
  Unknown: "neutral",
  Degraded: "warning",
  Down: "danger",
};

/** The most severe of a set of target states (`Down` worst, `Up` best). */
function worstTargetState(states: TargetState[]): TargetState {
  return states.reduce<TargetState>(
    (worst, state) => (STATE_SEVERITY[state] > STATE_SEVERITY[worst] ? state : worst),
    "Up",
  );
}

/** Reachability tile (plan step 1): targets up / total, toned by the worst current status. */
export function reachabilityTile(state: PillarState<TargetStatus[]>): TileView {
  const targets = state.data;
  if (!targets) return unknownTile(unknownReason(state), state.loading);
  if (targets.length === 0)
    return { value: "0 / 0", status: "neutral", reason: undefined, loading: false };
  const upCount = targets.filter((t) => t.state === "Up").length;
  const worst = worstTargetState(targets.map((t) => t.state));
  return {
    value: `${upCount} / ${targets.length}`,
    status: STATE_STATUS[worst],
    reason: undefined,
    loading: false,
  };
}
