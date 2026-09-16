import {
  ACTIVITY_KINDS,
  COMPARISONS,
  INSTALL_CHANGE_KINDS,
  REACHABILITY_EVENT_KINDS,
  msFromSeconds,
  secondsFromMs,
  type RuleKind,
} from "../lib/ruleKinds";
import type { RuleValidationErrors } from "../lib/ruleValidation";

export interface RuleKindFieldsProps {
  kind: RuleKind;
  onChange: (kind: RuleKind) => void;
  errors: RuleValidationErrors;
}

function toggle<T>(list: T[], value: T): T[] {
  return list.includes(value) ? list.filter((v) => v !== value) : [...list, value];
}

/**
 * Kind-specific fields shown conditionally per the current `RuleKind`
 * variant (plan step 4). Covers all four variants the `alerts` pillar's
 * generated `RuleKind` actually defines - `MetricThreshold` (with duration),
 * `Reachability`, `NetworkActivity` (covers the plan's "new app" case via
 * `ActivityKind::NewAppConnection`), and `InstallChange`.
 */
export function RuleKindFields({ kind, onChange, errors }: RuleKindFieldsProps) {
  if ("MetricThreshold" in kind) {
    const m = kind.MetricThreshold;
    return (
      <div className="au-alerts__kind-fields">
        <div className="au-alerts__field">
          <label htmlFor="rule-series">Metric series</label>
          <input
            id="rule-series"
            type="text"
            value={m.series}
            placeholder="e.g. cpu.percent"
            onChange={(e) => onChange({ MetricThreshold: { ...m, series: e.target.value } })}
          />
          {errors.series && <p className="au-alerts__error">{errors.series}</p>}
        </div>
        <div className="au-alerts__field au-alerts__field-row">
          <label htmlFor="rule-comparison">Comparison</label>
          <select
            id="rule-comparison"
            value={m.comparison}
            onChange={(e) =>
              onChange({
                MetricThreshold: {
                  ...m,
                  comparison: e.target.value as (typeof COMPARISONS)[number],
                },
              })
            }
          >
            {COMPARISONS.map((c) => (
              <option key={c} value={c}>
                {c}
              </option>
            ))}
          </select>
          <label htmlFor="rule-threshold">Threshold</label>
          <input
            id="rule-threshold"
            type="number"
            value={m.threshold}
            onChange={(e) =>
              onChange({ MetricThreshold: { ...m, threshold: Number(e.target.value) } })
            }
          />
        </div>
        {errors.threshold && <p className="au-alerts__error">{errors.threshold}</p>}
        <div className="au-alerts__field au-alerts__field-row">
          <label htmlFor="rule-hysteresis">Hysteresis</label>
          <input
            id="rule-hysteresis"
            type="number"
            min={0}
            value={m.hysteresis}
            onChange={(e) =>
              onChange({ MetricThreshold: { ...m, hysteresis: Number(e.target.value) } })
            }
          />
          <label htmlFor="rule-for-seconds">For (seconds)</label>
          <input
            id="rule-for-seconds"
            type="number"
            min={0}
            value={secondsFromMs(m.for_ms)}
            onChange={(e) =>
              onChange({ MetricThreshold: { ...m, for_ms: msFromSeconds(Number(e.target.value)) } })
            }
          />
        </div>
        {errors.hysteresis && <p className="au-alerts__error">{errors.hysteresis}</p>}
        {errors.for_ms && <p className="au-alerts__error">{errors.for_ms}</p>}
      </div>
    );
  }

  if ("Reachability" in kind) {
    const r = kind.Reachability;
    return (
      <div className="au-alerts__kind-fields">
        <div className="au-alerts__field">
          <label htmlFor="rule-target-id">Target id (optional - blank means any target)</label>
          <input
            id="rule-target-id"
            type="text"
            value={r.target_id ?? ""}
            onChange={(e) =>
              onChange({ Reachability: { ...r, target_id: e.target.value.trim() || null } })
            }
          />
        </div>
        <fieldset className="au-alerts__checkbox-group">
          <legend>Reachability events</legend>
          {REACHABILITY_EVENT_KINDS.map((eventKind) => (
            <label key={eventKind} className="au-alerts__checkbox-label">
              <input
                type="checkbox"
                checked={r.kinds.includes(eventKind)}
                onChange={() =>
                  onChange({ Reachability: { ...r, kinds: toggle(r.kinds, eventKind) } })
                }
              />
              {eventKind}
            </label>
          ))}
        </fieldset>
        {errors.kinds && <p className="au-alerts__error">{errors.kinds}</p>}
      </div>
    );
  }

  if ("NetworkActivity" in kind) {
    const n = kind.NetworkActivity;
    return (
      <div className="au-alerts__kind-fields">
        <div className="au-alerts__field">
          <label htmlFor="rule-app-id">App identity id (optional - blank means any app)</label>
          <input
            id="rule-app-id"
            type="text"
            value={n.app_identity_id ?? ""}
            onChange={(e) =>
              onChange({
                NetworkActivity: { ...n, app_identity_id: e.target.value.trim() || null },
              })
            }
          />
        </div>
        <fieldset className="au-alerts__checkbox-group">
          <legend>Network activity events</legend>
          {ACTIVITY_KINDS.map((eventKind) => (
            <label key={eventKind} className="au-alerts__checkbox-label">
              <input
                type="checkbox"
                checked={n.kinds.includes(eventKind)}
                onChange={() =>
                  onChange({ NetworkActivity: { ...n, kinds: toggle(n.kinds, eventKind) } })
                }
              />
              {eventKind}
            </label>
          ))}
        </fieldset>
        {errors.kinds && <p className="au-alerts__error">{errors.kinds}</p>}
      </div>
    );
  }

  const i = kind.InstallChange;
  return (
    <div className="au-alerts__kind-fields">
      <fieldset className="au-alerts__checkbox-group">
        <legend>Install events</legend>
        {INSTALL_CHANGE_KINDS.map((eventKind) => (
          <label key={eventKind} className="au-alerts__checkbox-label">
            <input
              type="checkbox"
              checked={i.kinds.includes(eventKind)}
              onChange={() =>
                onChange({ InstallChange: { ...i, kinds: toggle(i.kinds, eventKind) } })
              }
            />
            {eventKind}
          </label>
        ))}
      </fieldset>
      {errors.kinds && <p className="au-alerts__error">{errors.kinds}</p>}
    </div>
  );
}
