import { useState } from "react";

import type { generated } from "../../../app/ipc/pillars";
import type { ConfigureCommandState } from "../../../app/ipc/useConfigureCommand";
import {
  RULE_KIND_LABELS,
  RULE_KIND_TAGS,
  defaultRuleKind,
  ruleKindTag,
  type RuleKindTag,
} from "../lib/ruleKinds";
import { RULE_FIELD_HELP } from "../lib/fieldHelp";
import { validateRule } from "../lib/ruleValidation";
import { ActionsList } from "./ActionsList";
import { FieldHelp } from "./FieldHelp";
import { RuleKindFields } from "./RuleKindFields";
import { RulePreviewPanel } from "./RulePreviewPanel";

type Rule = generated.alerts.Rule;
type Severity = generated.alerts.Severity;
type ChannelView = generated.alerts.ChannelView;

const SEVERITIES: Severity[] = ["Info", "Warning", "Critical"];

function blankRule(): Rule {
  return {
    id: crypto.randomUUID(),
    name: "",
    enabled: true,
    severity: "Warning",
    kind: defaultRuleKind("MetricThreshold"),
    channels: [],
    cooldown_secs: 300,
  };
}

export interface RuleEditorProps {
  initialRule?: Rule;
  channels: ChannelView[];
  saveState: ConfigureCommandState;
  onSave: (rule: Rule) => void;
  onCancel: () => void;
}

/**
 * Rule editor (plan step 4): a form supporting every `RuleKind` variant with
 * kind-specific fields shown conditionally, inline validation, a registry-
 * driven "Actions" list, and a plain-language preview (plan step 5).
 */
export function RuleEditor({
  initialRule,
  channels,
  saveState,
  onSave,
  onCancel,
}: RuleEditorProps) {
  const [rule, setRule] = useState<Rule>(initialRule ?? blankRule());
  const errors = validateRule(rule);
  const hasErrors = Object.keys(errors).length > 0;
  const kindTag = ruleKindTag(rule.kind);

  const onKindTagChange = (tag: RuleKindTag) => {
    setRule({ ...rule, kind: defaultRuleKind(tag) });
  };

  const onToggleChannel = (channelId: string) => {
    setRule({
      ...rule,
      channels: rule.channels.includes(channelId)
        ? rule.channels.filter((id) => id !== channelId)
        : [...rule.channels, channelId],
    });
  };

  return (
    <form
      className="au-alerts__rule-editor"
      onSubmit={(e) => {
        e.preventDefault();
        if (!hasErrors) onSave(rule);
      }}
    >
      <div className="au-alerts__field">
        <span className="au-alerts__label-row">
          <label htmlFor="rule-name">Name</label>
          <FieldHelp label="Name" description={RULE_FIELD_HELP.name} />
        </span>
        <input
          id="rule-name"
          type="text"
          value={rule.name}
          onChange={(e) => setRule({ ...rule, name: e.target.value })}
        />
        {errors.name && <p className="au-alerts__error">{errors.name}</p>}
      </div>

      <div className="au-alerts__field au-alerts__field-row">
        <span className="au-alerts__label-row">
          <label htmlFor="rule-enabled">
            <input
              id="rule-enabled"
              type="checkbox"
              checked={rule.enabled}
              onChange={(e) => setRule({ ...rule, enabled: e.target.checked })}
            />
            Enabled
          </label>
          <FieldHelp label="Enabled" description={RULE_FIELD_HELP.enabled} />
        </span>
        <span className="au-alerts__label-row">
          <label htmlFor="rule-severity">Severity</label>
          <FieldHelp label="Severity" description={RULE_FIELD_HELP.severity} />
        </span>
        <select
          id="rule-severity"
          value={rule.severity}
          onChange={(e) => setRule({ ...rule, severity: e.target.value as Severity })}
        >
          {SEVERITIES.map((severity) => (
            <option key={severity} value={severity}>
              {severity}
            </option>
          ))}
        </select>
        <span className="au-alerts__label-row">
          <label htmlFor="rule-cooldown">Cooldown (seconds)</label>
          <FieldHelp label="Cooldown (seconds)" description={RULE_FIELD_HELP.cooldown} />
        </span>
        <input
          id="rule-cooldown"
          type="number"
          min={0}
          value={rule.cooldown_secs}
          onChange={(e) => setRule({ ...rule, cooldown_secs: Number(e.target.value) })}
        />
      </div>
      {errors.cooldown_secs && <p className="au-alerts__error">{errors.cooldown_secs}</p>}

      <div className="au-alerts__field">
        <span className="au-alerts__label-row">
          <label htmlFor="rule-kind">Rule kind</label>
          <FieldHelp label="Rule kind" description={RULE_FIELD_HELP.ruleKind} />
        </span>
        <select
          id="rule-kind"
          value={kindTag}
          onChange={(e) => onKindTagChange(e.target.value as RuleKindTag)}
        >
          {RULE_KIND_TAGS.map((tag) => (
            <option key={tag} value={tag}>
              {RULE_KIND_LABELS[tag]}
            </option>
          ))}
        </select>
      </div>

      <RuleKindFields
        kind={rule.kind}
        onChange={(kind) => setRule({ ...rule, kind })}
        errors={errors}
      />

      <ActionsList
        channels={channels}
        selectedChannelIds={rule.channels}
        onToggleChannel={onToggleChannel}
      />
      {errors.channels && <p className="au-alerts__error">{errors.channels}</p>}

      <RulePreviewPanel rule={rule} />

      {saveState.status === "error" && (
        <div className="au-alerts__error">
          <p>{saveState.message}</p>
          {saveState.elevationGuidance && <p>{saveState.elevationGuidance}</p>}
        </div>
      )}

      <div className="au-alerts__form-actions">
        <button type="submit" disabled={hasErrors || saveState.status === "pending"}>
          {saveState.status === "pending" ? "Saving..." : "Save rule"}
        </button>
        <button type="button" onClick={onCancel}>
          Cancel
        </button>
      </div>
    </form>
  );
}
