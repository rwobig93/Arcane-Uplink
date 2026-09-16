import { useState } from "react";

/**
 * Rolling client-side buffer of a live metric's recent values, for the
 * overview HUD's small sparklines under each `Gauge` (plan step 4). Uses
 * React's "adjusting state during rendering" pattern (comparing against the
 * last-seen value) rather than an effect, so appending a point never costs
 * an extra render pass. `value === null` (unknown/loading/degraded) is
 * skipped rather than pushing a fabricated point, so a gap never renders as
 * a zero.
 */
export function useSparklineBuffer(value: number | null, maxLength = 60): number[] {
  const [lastSeen, setLastSeen] = useState(value);
  const [buffer, setBuffer] = useState<number[]>(value === null ? [] : [value]);

  if (value !== lastSeen) {
    setLastSeen(value);
    if (value !== null) {
      const next = [...buffer, value];
      setBuffer(next.length > maxLength ? next.slice(next.length - maxLength) : next);
    }
  }

  return buffer;
}
