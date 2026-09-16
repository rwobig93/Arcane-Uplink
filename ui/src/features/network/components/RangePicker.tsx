import { HISTORY_RANGE_IDS, HISTORY_RANGE_LABELS, type HistoryRangeId } from "../lib/timeRanges";

export interface RangePickerProps {
  value: HistoryRangeId;
  onChange: (id: HistoryRangeId) => void;
}

/** Standard 5m/1h/24h/7d/30d range picker (plan step 5). */
export function RangePicker({ value, onChange }: RangePickerProps) {
  return (
    <div className="au-network__range-picker" role="group" aria-label="History range">
      {HISTORY_RANGE_IDS.map((id) => (
        <button
          key={id}
          type="button"
          aria-pressed={id === value}
          className={`au-network__range-button ${id === value ? "au-network__range-button--active" : ""}`}
          onClick={() => onChange(id)}
        >
          {HISTORY_RANGE_LABELS[id]}
        </button>
      ))}
    </div>
  );
}
