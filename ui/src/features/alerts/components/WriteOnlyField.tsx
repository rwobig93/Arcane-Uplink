export interface WriteOnlyFieldProps {
  id: string;
  label: string;
  /** Lower-case field name for the Replace/Keep buttons, e.g. "server URL". */
  name: string;
  /** Keep the value the agent holds; the input is hidden and `value` ignored. */
  kept: boolean;
  /** What may be shown of the stored value, or `null` when nothing is stored. */
  stored: string | null;
  value: string;
  onChange: (value: string) => void;
  onKeptChange: (kept: boolean) => void;
}

/**
 * A channel field the agent withholds at Read tier (item 4-11). Like a
 * channel secret, the stored value is kept until it is deliberately replaced,
 * and the redacted display text is never an input value.
 */
export function WriteOnlyField({
  id,
  label,
  name,
  kept,
  stored,
  value,
  onChange,
  onKeptChange,
}: WriteOnlyFieldProps) {
  if (kept) {
    return (
      <div className="au-alerts__field">
        <div className="au-alerts__field-row">
          <span>{`${label}: ${stored || "set"}`}</span>
          <button type="button" onClick={() => onKeptChange(false)}>
            {`Replace ${name}`}
          </button>
        </div>
      </div>
    );
  }
  const input = (
    <input
      id={id}
      type="text"
      autoComplete="off"
      value={value}
      onChange={(e) => onChange(e.target.value)}
    />
  );
  return (
    <div className="au-alerts__field">
      <label htmlFor={id}>{label}</label>
      {stored === null ? (
        input
      ) : (
        <div className="au-alerts__field-row">
          {input}
          <button type="button" onClick={() => onKeptChange(true)}>
            {`Keep stored ${name}`}
          </button>
        </div>
      )}
    </div>
  );
}
