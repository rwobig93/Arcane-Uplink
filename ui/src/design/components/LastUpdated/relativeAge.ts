/**
 * Pure formatting helpers for `LastUpdated` (item 14-4), kept free of React
 * so the relative-age/stale-threshold math is trivial to unit test at fixed
 * offsets without mounting anything.
 */

/** Shown in place of a relative age when there is nothing to measure from. */
export const UNKNOWN_LABEL = "Unknown";

/**
 * "12s ago" / "3m ago" / "4h ago" / "2d ago", floored to the coarsest whole
 * unit - never more than one unit (no "1h 5m ago"), matching the compact
 * inline-indicator use case this is built for. Clock skew that would make
 * `nowMs` land before `receivedAtMs` is clamped to zero rather than shown
 * as a negative age.
 */
export function formatRelativeAge(receivedAtMs: number, nowMs: number): string {
  const deltaMs = Math.max(0, nowMs - receivedAtMs);
  const seconds = Math.floor(deltaMs / 1000);
  if (seconds < 1) return "just now";
  if (seconds < 60) return `${seconds}s ago`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h ago`;
  const days = Math.floor(hours / 24);
  return `${days}d ago`;
}

/** `receivedAtMs === null` (nothing has arrived yet) is never "stale" - it's "unknown". */
export function isStale(receivedAtMs: number | null, nowMs: number, staleAfterMs: number): boolean {
  if (receivedAtMs === null) return false;
  return nowMs - receivedAtMs > staleAfterMs;
}

/** Absolute wall-clock timestamp for the tooltip/title, locale-formatted like `alerts/lib/format.ts`'s `formatDateTime`. */
export function formatAbsoluteTimestamp(ms: number): string {
  return new Date(ms).toLocaleString();
}
