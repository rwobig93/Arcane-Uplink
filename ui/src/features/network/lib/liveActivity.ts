import type { generated } from "../../../app/ipc/pillars";
import { currentNetworkRateUnit, formatNetworkRate } from "../../../lib/networkRate";
import { formatByteRateValue, type NetworkDataAvailability } from "./degradedLabels";

type FlowStat = generated.network.FlowStat;

/**
 * Mirrors `uplink_proto::network::{DEFAULT,MIN,MAX}_LIVE_IDLE_PRUNE_SECS`: a
 * live flow idle for longer than the threshold leaves the live view.
 */
export const DEFAULT_LIVE_IDLE_PRUNE_SECS = 15;
export const MIN_LIVE_IDLE_PRUNE_SECS = 5;
export const MAX_LIVE_IDLE_PRUNE_SECS = 300;

export interface IdlePruneValidation {
  valid: boolean;
  error?: string;
}

export function validateIdlePruneSecs(value: number): IdlePruneValidation {
  if (!Number.isFinite(value) || !Number.isInteger(value)) {
    return { valid: false, error: "Enter a whole number of seconds" };
  }
  if (value < MIN_LIVE_IDLE_PRUNE_SECS || value > MAX_LIVE_IDLE_PRUNE_SECS) {
    return {
      valid: false,
      error: `Must be between ${MIN_LIVE_IDLE_PRUNE_SECS} and ${MAX_LIVE_IDLE_PRUNE_SECS} seconds`,
    };
  }
  return { valid: true };
}

/**
 * Item 20-5: reads the live/endpoints/host-view network rate unit preference from `uiStore` on
 * every call (rather than a hook) since this is a plain formatter, not a component - see
 * `currentNetworkRateUnit`'s doc for why that still reflects a changed setting without restart.
 */
export function formatRate(value: number): string {
  return formatNetworkRate(value, currentNetworkRateUnit());
}

export function formatIdle(secs: number): string {
  return `idle ${secs}s`;
}

/**
 * Seconds a listed flow has been idle, or `null` when it moved bytes this
 * window or idle time is unknown (no byte counts, or an agent that predates
 * the field and so omits it).
 */
export function flowIdleSecs(flow: FlowStat): number | null {
  return flow.idle_secs ?? null;
}

/**
 * An app is idle only when every one of its listed flows is: then it has
 * been idle for as long as its most recently active flow. Any active or
 * unknown flow makes the app's idle time `null`.
 */
export function appIdleSecs(flows: readonly FlowStat[]): number | null {
  if (flows.length === 0) return null;
  let idle: number | null = null;
  for (const flow of flows) {
    const secs = flowIdleSecs(flow);
    if (secs === null) return null;
    idle = idle === null ? secs : Math.min(idle, secs);
  }
  return idle;
}

/**
 * A rate cell: "idle Ns" in place of a zero rate for an idle flow/app,
 * otherwise the rate - or "unknown" when bytes are not counted.
 */
export function formatRateOrIdle(
  value: number | null,
  idleSecs: number | null,
  availability: NetworkDataAvailability,
): string {
  if (idleSecs !== null && availability.byteCountsAvailable) return formatIdle(idleSecs);
  return formatByteRateValue(value, availability, formatRate);
}

/**
 * Stable row id for a live flow, built from every part of the agent's flow
 * key that reaches the UI, so a row keeps its identity (and DOM node) across
 * the 1s pushes. The old `ip:port:transport` id collided between apps,
 * processes and directions talking to the same endpoint.
 */
export function flowRowId(flow: FlowStat): string {
  return [
    flow.app.app_identity_id,
    flow.app.pid ?? "-",
    flow.transport,
    flow.direction,
    flow.remote.ip,
    flow.remote.port,
  ].join("|");
}

/** Shown while the live view is the last good one kept through a hiccup. */
export function staleLabel(reason: string | undefined): string {
  return reason ? `Stale - live updates paused (${reason})` : "Stale - live updates paused";
}
