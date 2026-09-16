import { EVENT_RANGE_IDS, EVENT_RANGE_LABELS, type EventRangeId } from "../lib/eventRange";

export interface RangePickerProps {
  value: EventRangeId;
  onChange: (id: EventRangeId) => void;
}

/** Standard 5m/1h/24h/7d/30d range picker for the timeline's event query. */
export function RangePicker({ value, onChange }: RangePickerProps) {
  return (
    <div className="au-installs__range-picker" role="group" aria-label="Timeline range">
      {EVENT_RANGE_IDS.map((id) => (
        <button
          key={id}
          type="button"
          aria-pressed={id === value}
          className={`au-installs__range-button ${id === value ? "au-installs__range-button--active" : ""}`}
          onClick={() => onChange(id)}
        >
          {EVENT_RANGE_LABELS[id]}
        </button>
      ))}
    </div>
  );
}
