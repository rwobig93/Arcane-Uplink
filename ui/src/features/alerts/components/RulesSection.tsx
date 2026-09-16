import { useState } from "react";

import { Badge, createDataTableColumnHelper, DataTable, Modal } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { useChannels } from "../hooks/useAlertsQueries";
import { useDeleteRule, useUpsertRule } from "../hooks/useRuleActions";
import { describeRule } from "../lib/rulePreview";
import { RULE_KIND_LABELS, ruleKindTag } from "../lib/ruleKinds";
import { RuleEditor } from "./RuleEditor";

type Rule = generated.alerts.Rule;

const columnHelper = createDataTableColumnHelper<Rule>();

/** Rule list + editor modal (plan steps 4-5). */
export function RulesSection({ rules }: { rules: Rule[] }) {
  const channelsResult = useChannels();
  const channels = channelsResult.data ?? [];
  const [editingRule, setEditingRule] = useState<Rule | null>(null);
  const [isAdding, setIsAdding] = useState(false);
  const { state: saveState, run: saveRule, reset: resetSave } = useUpsertRule();
  const { run: deleteRule } = useDeleteRule();

  const closeEditor = () => {
    setEditingRule(null);
    setIsAdding(false);
    resetSave();
  };

  const onSave = (rule: Rule) => {
    void saveRule(rule).then(closeEditor);
  };

  const columns = [
    columnHelper.accessor((row) => row.name, { id: "name", header: "Name" }),
    columnHelper.accessor((row) => row.kind, {
      id: "kind",
      header: "Kind",
      cell: (info) => RULE_KIND_LABELS[ruleKindTag(info.getValue())],
    }),
    columnHelper.accessor((row) => row.severity, {
      id: "severity",
      header: "Severity",
    }),
    columnHelper.accessor((row) => row.enabled, {
      id: "enabled",
      header: "Enabled",
      cell: (info) => (
        <Badge tone={info.getValue() ? "success" : "neutral"}>
          {info.getValue() ? "Enabled" : "Disabled"}
        </Badge>
      ),
    }),
    columnHelper.accessor((row) => row, {
      id: "preview",
      header: "Fires when",
      cell: (info) => describeRule(info.getValue()),
    }),
    columnHelper.accessor((row) => row, {
      id: "actions",
      header: "Actions",
      cell: (info) => {
        const rule = info.getValue();
        return (
          <div className="au-alerts__row-actions">
            <button type="button" onClick={() => setEditingRule(rule)}>
              Edit
            </button>
            <button type="button" onClick={() => void deleteRule(rule.id)}>
              Delete
            </button>
          </div>
        );
      },
    }),
  ];

  return (
    <div className="au-alerts__section">
      <div className="au-alerts__section-toolbar">
        <button type="button" onClick={() => setIsAdding(true)}>
          Add rule
        </button>
      </div>
      <DataTable
        data={rules}
        columns={columns}
        getRowId={(row) => row.id}
        height={420}
        emptyMessage="No rules configured yet"
      />
      <Modal
        open={isAdding || editingRule !== null}
        onClose={closeEditor}
        title={editingRule ? "Edit rule" : "Add rule"}
      >
        <RuleEditor
          initialRule={editingRule ?? undefined}
          channels={channels}
          saveState={saveState}
          onSave={onSave}
          onCancel={closeEditor}
        />
      </Modal>
    </div>
  );
}
