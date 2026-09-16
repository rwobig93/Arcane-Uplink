import type { generated } from "../../../app/ipc/pillars";
import type { Comparison } from "./ruleKinds";

type Rule = generated.alerts.Rule;

function formatDuration(ms: number): string {
  if (ms <= 0) return "0s";
  const totalSeconds = Math.round(ms / 1000);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  const parts: string[] = [];
  if (hours) parts.push(`${hours}h`);
  if (minutes) parts.push(`${minutes}m`);
  if (seconds || parts.length === 0) parts.push(`${seconds}s`);
  return parts.join(" ");
}

const COMPARISON_WORD: Record<Comparison, string> = { Above: "above", Below: "below" };

/**
 * Plain-language description of when a rule would fire (plan step 5),
 * computed from the current form state without needing to save first. Never
 * reformats reachability/network/install raw event fields beyond naming the
 * selected event kinds - the plan's Corrections reserve incident-summary
 * wording for `AlertContext.summary` on fired alerts, which this preview
 * (a not-yet-fired rule) has no summary for yet.
 */
export function describeRule(rule: Rule): string {
  const kind = rule.kind;

  if ("MetricThreshold" in kind) {
    const m = kind.MetricThreshold;
    const series = m.series.trim() || "the metric";
    return `Alert when ${series} is ${COMPARISON_WORD[m.comparison]} ${m.threshold} for ${formatDuration(m.for_ms)}.`;
  }

  if ("Reachability" in kind) {
    const r = kind.Reachability;
    const target = r.target_id ? `target ${r.target_id}` : "any monitored target";
    const kinds = r.kinds.length ? r.kinds.join(", ") : "any reachability event";
    return `Alert on ${kinds} for ${target}.`;
  }

  if ("NetworkActivity" in kind) {
    const n = kind.NetworkActivity;
    const app = n.app_identity_id ? `app ${n.app_identity_id}` : "any app";
    const kinds = n.kinds.length ? n.kinds.join(", ") : "any network activity event";
    return `Alert on ${kinds} for ${app}.`;
  }

  const i = kind.InstallChange;
  const source = i.source ? `from ${i.source}` : "from any source";
  const kinds = i.kinds.length ? i.kinds.join(", ") : "any install event";
  return `Alert on ${kinds} ${source}.`;
}
