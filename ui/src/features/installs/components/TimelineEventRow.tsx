import type { generated } from "../../../app/ipc/pillars";
import { eventKindLabel, versionDiffFor } from "../lib/timeline";
import { precisionDisplay } from "../lib/precision";
import { sourceLabel } from "../lib/sourceLabels";
import { PrecisionBadge } from "./PrecisionBadge";
import { VersionDiffChip } from "./VersionDiffChip";

type InstallEvent = generated.installs.InstallEvent;

export interface TimelineEventRowProps {
  event: InstallEvent;
}

/** One install/update/uninstall/failed entry in the day-grouped timeline (plan step 4/5). */
export function TimelineEventRow({ event }: TimelineEventRowProps) {
  const diff = versionDiffFor(event);
  const muted = precisionDisplay(event.precision).muted;
  const time = new Date(event.ts_unix_ms).toLocaleTimeString();

  return (
    <div className="au-installs__timeline-event-row">
      <span
        className={
          muted ? "au-installs__timestamp au-installs__timestamp--muted" : "au-installs__timestamp"
        }
      >
        {time}
      </span>
      <span className="au-installs__event-kind">{eventKindLabel(event.kind)}</span>
      <span className="au-installs__event-package">{event.package.name}</span>
      {diff && <VersionDiffChip diff={diff} />}
      <PrecisionBadge precision={event.precision} />
      <span className="au-installs__event-detected-by">via {sourceLabel(event.detected_by)}</span>
    </div>
  );
}
