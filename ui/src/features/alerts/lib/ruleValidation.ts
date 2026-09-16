import type { generated } from "../../../app/ipc/pillars";

type Rule = generated.alerts.Rule;

export interface RuleValidationErrors {
  name?: string;
  channels?: string;
  cooldown_secs?: string;
  series?: string;
  threshold?: string;
  hysteresis?: string;
  for_ms?: string;
  kinds?: string;
}

/**
 * Inline validation for the rule editor (plan step 4): required fields,
 * numeric threshold/duration bounds, at least one notification channel
 * selected, and at least one event kind selected for the three
 * event-driven `RuleKind` variants. Pure function so every rule kind's
 * validation is unit-testable without mounting the form.
 */
export function validateRule(rule: Rule): RuleValidationErrors {
  const errors: RuleValidationErrors = {};

  if (!rule.name.trim()) errors.name = "Name is required.";
  if (rule.channels.length === 0) errors.channels = "Select at least one notification channel.";
  if (!Number.isFinite(rule.cooldown_secs) || rule.cooldown_secs < 0) {
    errors.cooldown_secs = "Cooldown must be zero or greater.";
  }

  const kind = rule.kind;
  if ("MetricThreshold" in kind) {
    const m = kind.MetricThreshold;
    if (!m.series.trim()) errors.series = "Metric series is required.";
    if (!Number.isFinite(m.threshold)) errors.threshold = "Threshold must be a number.";
    if (!Number.isFinite(m.hysteresis) || m.hysteresis < 0) {
      errors.hysteresis = "Hysteresis must be zero or greater.";
    }
    if (!Number.isFinite(m.for_ms) || m.for_ms < 0) {
      errors.for_ms = "Duration must be zero or greater.";
    }
  } else if ("Reachability" in kind) {
    if (kind.Reachability.kinds.length === 0) {
      errors.kinds = "Select at least one reachability event.";
    }
  } else if ("NetworkActivity" in kind) {
    if (kind.NetworkActivity.kinds.length === 0) {
      errors.kinds = "Select at least one network activity event.";
    }
  } else if ("InstallChange" in kind) {
    if (kind.InstallChange.kinds.length === 0) {
      errors.kinds = "Select at least one install event.";
    }
  }

  return errors;
}

export function isRuleValid(rule: Rule): boolean {
  return Object.keys(validateRule(rule)).length === 0;
}
