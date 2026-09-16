import type { generated } from "../../../app/ipc/pillars";
import type { BadgeTone } from "../../../design";

type TimestampPrecision = generated.installs.TimestampPrecision;

export interface PrecisionDisplay {
  label: string;
  tone: BadgeTone;
  /** `true` for events whose timestamp is not an exact live-observed moment. */
  muted: boolean;
}

/**
 * Display mapping for `InstallEvent.precision` (plan step 5): events
 * detected only at agent-startup reconciliation get a distinct, muted
 * "detected at startup, exact time unknown" treatment rather than looking
 * precisely timestamped. This flag always comes from the event payload,
 * never inferred client-side from the timestamp value (plan caveat).
 */
export function precisionDisplay(precision: TimestampPrecision): PrecisionDisplay {
  switch (precision) {
    case "Exact":
      return { label: "Exact", tone: "success", muted: false };
    case "Detected":
      return { label: "Detected", tone: "info", muted: false };
    case "ApproximateAtStartup":
      return {
        label: "Detected at startup - exact time unknown",
        tone: "warning",
        muted: true,
      };
  }
}
