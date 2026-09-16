import { EmptyState } from "../../../design";
import type { TimelineDayGroup } from "../lib/timeline";
import { ReliabilityEventRow } from "./ReliabilityEventRow";
import { TimelineEventRow } from "./TimelineEventRow";

export interface TimelineProps {
  days: TimelineDayGroup[];
  /** Renders each day's reliability markers only when `true` (plan step 6: strictly additive/toggleable). */
  showReliability: boolean;
}

/** Day-grouped install/update/uninstall timeline with an optional reliability overlay (plan steps 4-6). */
export function Timeline({ days, showReliability }: TimelineProps) {
  if (days.length === 0) {
    return <EmptyState title="No install activity in this range" />;
  }

  return (
    <ol className="au-installs__timeline">
      {days.map((day) => (
        <li key={day.dateKey} className="au-installs__timeline-day">
          <h3 className="au-installs__timeline-day-label">{day.label}</h3>
          <div className="au-installs__timeline-events">
            {day.events.map((event, index) => (
              <TimelineEventRow
                key={`${event.package.key}-${event.ts_unix_ms}-${index}`}
                event={event}
              />
            ))}
          </div>
          {showReliability && day.reliabilityEvents.length > 0 && (
            <div
              className="au-installs__timeline-reliability"
              aria-label={`Reliability events - ${day.label}`}
            >
              {day.reliabilityEvents.map((event, index) => (
                <ReliabilityEventRow key={`${event.source_record_id}-${index}`} event={event} />
              ))}
            </div>
          )}
        </li>
      ))}
    </ol>
  );
}
