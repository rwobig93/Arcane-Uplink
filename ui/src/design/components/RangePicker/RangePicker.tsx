import "./rangePicker.css";

export interface RangePickerProps<Id extends string> {
  /** Ordered ids to render as buttons, e.g. `HISTORY_RANGE_IDS` (6 options)
   * or `EVENT_RANGE_IDS` (5 options) - the component is generic over the id
   * union so it never imports a feature's local range-id type (see 14-3's
   * plan Decision 1). */
  ids: readonly Id[];
  /** Button label for each id, e.g. `HISTORY_RANGE_LABELS`/`EVENT_RANGE_LABELS`. */
  labels: Record<Id, string>;
  value: Id;
  onChange: (id: Id) => void;
  /** `aria-label` for the enclosing `role="group"` (callers use feature-specific
   * text such as "History range" or "Timeline range"). */
  ariaLabel: string;
  className?: string;
}

/**
 * Generic range picker: a `role="group"` of toggle buttons, one per `ids`
 * entry, with `aria-pressed` marking the active one. Replaces four
 * byte-for-byte-duplicate feature copies (resources/network/installs/
 * reachability) whose only real differences were the id union and label
 * map, not the behaviour - see 14-3's plan Context. The active button's
 * visual state uses a distinct background token plus a border-colour and
 * text-colour change (plan Decision 2/3) rather than the background-only
 * treatment that made the four originals' selected state invisible against
 * `Panel`.
 */
export function RangePicker<Id extends string>({
  ids,
  labels,
  value,
  onChange,
  ariaLabel,
  className,
}: RangePickerProps<Id>) {
  return (
    <div
      className={["au-range-picker", className].filter(Boolean).join(" ")}
      role="group"
      aria-label={ariaLabel}
    >
      {ids.map((id) => (
        <button
          key={id}
          type="button"
          aria-pressed={id === value}
          className={`au-range-picker__button ${id === value ? "au-range-picker__button--active" : ""}`}
          onClick={() => onChange(id)}
        >
          {labels[id]}
        </button>
      ))}
    </div>
  );
}
