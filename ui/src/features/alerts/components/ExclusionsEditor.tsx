import {
  defaultExclusionPattern,
  type ExclusionField,
  type ExclusionFieldOption,
  type ExclusionPattern,
} from "../lib/ruleKinds";

export interface ExclusionsEditorProps {
  legend: string;
  exclude: ExclusionPattern[];
  fields: ExclusionFieldOption[];
  onChange: (exclude: ExclusionPattern[]) => void;
}

/** Whether `pattern` is a syntactically valid regular expression - immediate
 * client-side feedback only; the agent's `UpsertRule` validation is
 * authoritative (item 20-16). */
function isValidPattern(pattern: string): boolean {
  if (!pattern) return true;
  try {
    new RegExp(pattern);
    return true;
  } catch {
    return false;
  }
}

/**
 * Repeatable "Exclusions" list shared by the `NetworkActivity` and
 * `InstallChange` rule kind fields (item 20-16): each row picks which field
 * a case-insensitive, unanchored (unless the pattern itself starts with
 * `^`/ends with `$`) regular expression tests, and suppresses the rule from
 * firing when it matches.
 */
export function ExclusionsEditor({ legend, exclude, fields, onChange }: ExclusionsEditorProps) {
  const updateRow = (index: number, next: Partial<ExclusionPattern>) => {
    onChange(exclude.map((row, i) => (i === index ? { ...row, ...next } : row)));
  };
  const removeRow = (index: number) => {
    onChange(exclude.filter((_, i) => i !== index));
  };
  const addRow = () => {
    onChange([...exclude, defaultExclusionPattern(fields)]);
  };

  return (
    <fieldset className="au-alerts__exclusions">
      <legend>{legend}</legend>
      {exclude.map((row, index) => {
        const patternId = `rule-exclusion-pattern-${index}`;
        const fieldId = `rule-exclusion-field-${index}`;
        const invalid = !isValidPattern(row.pattern);
        return (
          <div key={index} className="au-alerts__exclusion-row">
            <div className="au-alerts__exclusion-row-fields">
              <label className="au-alerts__visually-hidden" htmlFor={fieldId}>
                Exclusion field
              </label>
              <select
                id={fieldId}
                value={row.field}
                onChange={(e) => updateRow(index, { field: e.target.value as ExclusionField })}
              >
                {fields.map((option) => (
                  <option key={option.value} value={option.value}>
                    {option.label}
                  </option>
                ))}
              </select>
              <label className="au-alerts__visually-hidden" htmlFor={patternId}>
                Exclusion pattern
              </label>
              <input
                id={patternId}
                type="text"
                value={row.pattern}
                placeholder="Regular expression (case-insensitive)"
                onChange={(e) => updateRow(index, { pattern: e.target.value })}
              />
              <button type="button" onClick={() => removeRow(index)}>
                Remove
              </button>
            </div>
            {invalid && (
              <p className="au-alerts__error">
                &quot;{row.pattern}&quot; is not a valid regular expression.
              </p>
            )}
          </div>
        );
      })}
      <div className="au-alerts__section-toolbar">
        <button type="button" onClick={addRow}>
          Add exclusion
        </button>
      </div>
    </fieldset>
  );
}
