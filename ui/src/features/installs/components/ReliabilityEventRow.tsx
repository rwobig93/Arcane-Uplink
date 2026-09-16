import { Badge } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { reliabilityKindLabel } from "../lib/reliabilityLabels";

type ReliabilityEvent = generated.installs.ReliabilityEvent;

export interface ReliabilityEventRowProps {
  event: ReliabilityEvent;
}

/** One overlay marker row for the reliability/crash toggle (plan step 6). */
export function ReliabilityEventRow({ event }: ReliabilityEventRowProps) {
  const time = new Date(event.ts_unix_ms).toLocaleTimeString();
  return (
    <div className="au-installs__reliability-event-row">
      <span className="au-installs__timestamp">{time}</span>
      <Badge tone="danger">{reliabilityKindLabel(event.kind)}</Badge>
      <span className="au-installs__event-package">{event.app_name}</span>
      {event.message && <span className="au-installs__reliability-message">{event.message}</span>}
    </div>
  );
}
