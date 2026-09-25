import { formatAbsoluteTimestamp, formatRelativeAge, isStale, UNKNOWN_LABEL } from "./relativeAge";
import { useSharedTickNow } from "./useSharedTickNow";
import "./lastUpdated.css";

/** Age past which the indicator switches to its stale style, absent an explicit `staleAfterMs`. */
const DEFAULT_STALE_AFTER_MS = 30_000;

export interface LastUpdatedProps {
  /**
   * `PillarState.receivedAtMs` - client receive time, the primary readout
   * (Decision 5). `null` means unknown (loading, degraded, or nothing has
   * arrived yet), rendered distinctly from a stale-but-known value.
   */
  receivedAtMs: number | null;
  /**
   * Optional agent-side sample time (e.g. `ResourceSnapshot.ts_unix_ms`) -
   * shown only in the tooltip, labelled separately from the receive time,
   * never as the headline number (Decision 5).
   */
  serverTimestampMs?: number | null;
  /** Age (ms) past which the stale style applies. Default 30s (Decision 7); callers with a known pillar tick rate should override this. */
  staleAfterMs?: number;
  className?: string;
}

/**
 * Shared "data last updated" indicator (item 14-4): relative age as the
 * visible text, absolute receive/sample time in a native `title` tooltip,
 * and a stale style once the age crosses `staleAfterMs`. Ticks off a single
 * shared interval (`useSharedTickNow`) regardless of how many instances are
 * mounted. Does not itself decide layout - callers (e.g. items 14-11/14-13)
 * place it next to their own page heading.
 */
export function LastUpdated({
  receivedAtMs,
  serverTimestampMs = null,
  staleAfterMs = DEFAULT_STALE_AFTER_MS,
  className,
}: LastUpdatedProps) {
  const now = useSharedTickNow();
  const stale = isStale(receivedAtMs, now, staleAfterMs);
  const relative = receivedAtMs === null ? UNKNOWN_LABEL : formatRelativeAge(receivedAtMs, now);

  const titleParts: string[] = [];
  if (receivedAtMs !== null) {
    titleParts.push(`Received at ${formatAbsoluteTimestamp(receivedAtMs)}`);
  }
  if (serverTimestampMs !== null && serverTimestampMs !== undefined) {
    titleParts.push(`Sampled at ${formatAbsoluteTimestamp(serverTimestampMs)}`);
  }

  return (
    <span
      className={["au-last-updated", stale ? "au-last-updated--stale" : "", className]
        .filter(Boolean)
        .join(" ")}
      title={titleParts.length > 0 ? titleParts.join(" / ") : undefined}
    >
      {relative}
    </span>
  );
}
