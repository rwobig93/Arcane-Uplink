import { Panel } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { describeRule } from "../lib/rulePreview";

type Rule = generated.alerts.Rule;

/**
 * Plain-language rule preview (plan step 5): derived from the current form
 * state, no save required.
 */
export function RulePreviewPanel({ rule }: { rule: Rule }) {
  return (
    <Panel title="Preview" className="au-alerts__rule-preview">
      <p>{describeRule(rule)}</p>
    </Panel>
  );
}
