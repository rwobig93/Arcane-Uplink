import { Combobox, type ComboboxOption } from "../../../design";
import { useNetworkAppOptions } from "../hooks/useNetworkAppOptions";
import { useReachabilityTargetOptions } from "../hooks/useReachabilityTargetOptions";
import { useSeriesOptions } from "../hooks/useSeriesOptions";
import { RULE_FIELD_HELP } from "../lib/fieldHelp";
import {
  ACTIVITY_KINDS,
  COMPARISONS,
  INSTALL_CHANGE_KINDS,
  INSTALL_EXCLUSION_FIELDS,
  NETWORK_EXCLUSION_FIELDS,
  PACKAGE_SOURCE_KINDS,
  REACHABILITY_EVENT_KINDS,
  msFromSeconds,
  optionValueToPackageSourceKind,
  packageSourceKindToOptionValue,
  secondsFromMs,
  type RuleKind,
} from "../lib/ruleKinds";
import type { RuleValidationErrors } from "../lib/ruleValidation";
import { ExclusionsEditor } from "./ExclusionsEditor";
import { FieldHelp } from "./FieldHelp";

const ANY_TARGET_OPTION: ComboboxOption = { value: "", label: "Any target" };
const ANY_APP_OPTION: ComboboxOption = { value: "", label: "Any app" };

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
  // Called unconditionally (Rules of Hooks) even though each hook's result
  // is only used by its own branch below - `RuleKindFields` switches its
  // returned JSX per variant, not its hook calls.
  const seriesOptions = useSeriesOptions();
  const targetOptions = useReachabilityTargetOptions();
  const appOptions = useNetworkAppOptions();

  if ("MetricThreshold" in kind) {
    const m = kind.MetricThreshold;
    const knownSeries = seriesOptions.data;
    const trimmedSeries = m.series.trim();
    // `ListSeries` only lists series that have already been sampled at
    // least once, so a value missing from it is not necessarily wrong (see
    // `useSeriesOptions`) - warn without blocking, and only once we
    // actually have a list to check against (loading/degraded stays quiet
    // rather than falsely claiming "not reporting").
    const seriesNotReporting =
      knownSeries !== null &&
      trimmedSeries.length > 0 &&
      !knownSeries.some((option) => option.value === trimmedSeries);
    return (
      <div className="au-alerts__kind-fields">
        <div className="au-alerts__field">
          <span className="au-alerts__label-row">
            <label htmlFor="rule-series">Metric series</label>
            <FieldHelp label="Metric series" description={RULE_FIELD_HELP.series} />
          </span>
          <Combobox
            id="rule-series"
            options={knownSeries ?? []}
            value={m.series}
            onChange={(value) => onChange({ MetricThreshold: { ...m, series: value } })}
            ariaLabel="Metric series"
            placeholder="e.g. resources.cpu.total_pct"
            allowCustomValue
            loading={seriesOptions.loading}
            emptyMessage="Not currently reporting - entering it is still allowed"
          />
          {seriesNotReporting && (
            <p className="au-alerts__warning">
              The series &quot;{trimmedSeries}&quot; is not currently reporting - entering it is
              still allowed.
            </p>
          )}
          {errors.series && <p className="au-alerts__error">{errors.series}</p>}
        </div>
        <div className="au-alerts__field au-alerts__field-row">
          <span className="au-alerts__label-row">
            <label htmlFor="rule-comparison">Comparison</label>
            <FieldHelp label="Comparison" description={RULE_FIELD_HELP.comparison} />
          </span>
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
          <span className="au-alerts__label-row">
            <label htmlFor="rule-threshold">Threshold</label>
            <FieldHelp label="Threshold" description={RULE_FIELD_HELP.threshold} />
          </span>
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
          <span className="au-alerts__label-row">
            <label htmlFor="rule-hysteresis">Hysteresis</label>
            <FieldHelp label="Hysteresis" description={RULE_FIELD_HELP.hysteresis} />
          </span>
          <input
            id="rule-hysteresis"
            type="number"
            min={0}
            value={m.hysteresis}
            onChange={(e) =>
              onChange({ MetricThreshold: { ...m, hysteresis: Number(e.target.value) } })
            }
          />
          <span className="au-alerts__label-row">
            <label htmlFor="rule-for-seconds">For (seconds)</label>
            <FieldHelp label="For (seconds)" description={RULE_FIELD_HELP.forSeconds} />
          </span>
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
    const knownTargets = targetOptions.data;
    const targetId = r.target_id ?? "";
    // `Targets` lists every configured target, but a rule can still name one
    // that was since deleted - warn without blocking, and only once we
    // actually have a list to check against (loading/degraded stays quiet).
    const targetNotPresent =
      knownTargets !== null &&
      targetId.length > 0 &&
      !knownTargets.some((option) => option.value === targetId);
    return (
      <div className="au-alerts__kind-fields">
        <div className="au-alerts__field">
          <label htmlFor="rule-target-id">Target</label>
          <Combobox
            id="rule-target-id"
            options={[ANY_TARGET_OPTION, ...(knownTargets ?? [])]}
            value={targetId}
            onChange={(value) =>
              onChange({ Reachability: { ...r, target_id: value.trim() || null } })
            }
            ariaLabel="Target"
            placeholder="Any target"
            allowCustomValue
            loading={targetOptions.loading}
            emptyMessage="No targets configured - entering an id is still allowed"
          />
          {targetNotPresent && (
            <p className="au-alerts__warning">
              The target &quot;{targetId}&quot; is not currently configured - entering it is still
              allowed.
            </p>
          )}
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
    const knownApps = appOptions.data;
    const appId = n.app_identity_id ?? "";
    // `Live` only lists apps with recent traffic, so a rule can still name
    // one that isn't currently active - warn without blocking, and only
    // once we actually have a list to check against (loading/degraded stays
    // quiet).
    const appNotPresent =
      knownApps !== null && appId.length > 0 && !knownApps.some((option) => option.value === appId);
    return (
      <div className="au-alerts__kind-fields">
        <div className="au-alerts__field">
          <label htmlFor="rule-app-id">App</label>
          <Combobox
            id="rule-app-id"
            options={[ANY_APP_OPTION, ...(knownApps ?? [])]}
            value={appId}
            onChange={(value) =>
              onChange({
                NetworkActivity: { ...n, app_identity_id: value.trim() || null },
              })
            }
            ariaLabel="App"
            placeholder="Any app"
            allowCustomValue
            loading={appOptions.loading}
            emptyMessage="No apps currently reporting - entering an id is still allowed"
          />
          {appNotPresent && (
            <p className="au-alerts__warning">
              The app &quot;{appId}&quot; is not currently reporting - entering it is still allowed.
            </p>
          )}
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
        <ExclusionsEditor
          legend="Exclusions"
          exclude={n.exclude}
          fields={NETWORK_EXCLUSION_FIELDS}
          onChange={(exclude) => onChange({ NetworkActivity: { ...n, exclude } })}
        />
      </div>
    );
  }

  const i = kind.InstallChange;
  const sourceValue = packageSourceKindToOptionValue(i.source);
  // A stored source that isn't one of `PACKAGE_SOURCE_KINDS` - either the
  // open-ended `{ Other: ... }` variant or a future named variant this UI
  // predates - still needs its own `<option>` so selecting it round-trips
  // instead of silently falling back to "Any source".
  const sourceIsUnknown =
    i.source !== null && !(PACKAGE_SOURCE_KINDS as string[]).includes(sourceValue);
  return (
    <div className="au-alerts__kind-fields">
      <div className="au-alerts__field">
        <label htmlFor="rule-install-source">Source (optional - blank means any source)</label>
        <select
          id="rule-install-source"
          value={sourceValue}
          onChange={(e) =>
            onChange({
              InstallChange: { ...i, source: optionValueToPackageSourceKind(e.target.value) },
            })
          }
        >
          <option value="">Any source</option>
          {sourceIsUnknown && <option value={sourceValue}>{sourceValue}</option>}
          {PACKAGE_SOURCE_KINDS.map((s) => (
            <option key={s} value={s}>
              {s}
            </option>
          ))}
        </select>
      </div>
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
      <ExclusionsEditor
        legend="Exclusions"
        exclude={i.exclude}
        fields={INSTALL_EXCLUSION_FIELDS}
        onChange={(exclude) => onChange({ InstallChange: { ...i, exclude } })}
      />
    </div>
  );
}
