import { Badge } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { precisionDisplay } from "../lib/precision";

type TimestampPrecision = generated.installs.TimestampPrecision;

export interface PrecisionBadgeProps {
  precision: TimestampPrecision;
}

/**
 * Badge for `InstallEvent.precision` (plan step 5) - `ApproximateAtStartup`
 * gets a muted class in addition to its warning tone, per the plan's
 * "distinct badge/muted timestamp styling" requirement.
 */
export function PrecisionBadge({ precision }: PrecisionBadgeProps) {
  const display = precisionDisplay(precision);
  return (
    <Badge tone={display.tone}>
      <span className={display.muted ? "au-installs__precision-label--muted" : undefined}>
        {display.label}
      </span>
    </Badge>
  );
}
