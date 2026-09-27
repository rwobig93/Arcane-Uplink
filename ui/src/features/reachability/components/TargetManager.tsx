import { useState } from "react";

import {
  createDataTableColumnHelper,
  DataTable,
  EmptyState,
  ExportButtons,
  Panel,
} from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { useReachabilityCapabilities } from "../hooks/useReachabilityCapabilities";
import { useTargetMutations } from "../hooks/useTargetMutations";
import { useTargets } from "../hooks/useTargets";
import { targetsTable } from "../lib/export";
import { emptyTargetForm, targetFormFromTarget, type TargetFormValues } from "../lib/targetForm";
import { CheckFields } from "./CheckFields";
import { TargetFormModal } from "./TargetFormModal";

type TargetStatus = generated.reachability.TargetStatus;

/**
 * Target manager (plan step 3): a `DataTable` of configured targets with
 * add/edit (`TargetFormModal`) and delete-with-confirmation actions.
 * Agent-only per the plan's Corrections - `Configure` commands are rejected
 * by the fallback, so the add/edit/delete controls are disabled with the
 * degraded reason rather than allowing a silently-failing submission.
 */
export function TargetManager() {
  const targetsQuery = useTargets();
  const capabilities = useReachabilityCapabilities();
  const mutations = useTargetMutations();
  const [editing, setEditing] = useState<TargetFormValues | null>(null);
  const [pendingDelete, setPendingDelete] = useState<TargetStatus | null>(null);

  const targets = targetsQuery.data ?? [];
  const degradedReason = targetsQuery.degraded?.reason ?? null;
  const probeModesAvailable = capabilities.data?.probe_modes_available ?? null;

  const columnHelper = createDataTableColumnHelper<TargetStatus>();
  const columns = [
    columnHelper.accessor((row) => row.target.name, { id: "name", header: "Name" }),
    columnHelper.accessor((row) => row.target.host, { id: "host", header: "Host" }),
    columnHelper.accessor((row) => row.target.enabled, {
      id: "enabled",
      header: "Enabled",
      cell: (info) => (info.getValue() ? "yes" : "no"),
    }),
    columnHelper.accessor((row) => row, {
      id: "actions",
      header: "Actions",
      cell: (info) => {
        const status = info.getValue();
        return (
          <span className="au-reachability__target-actions">
            <button type="button" onClick={() => setEditing(targetFormFromTarget(status.target))}>
              Edit
            </button>
            <button
              type="button"
              onClick={() => void mutations.runNow(status.target.id)}
              disabled={degradedReason !== null}
            >
              Run now
            </button>
            <button type="button" onClick={() => setPendingDelete(status)}>
              Delete
            </button>
            {/* Extension point for item 5-2: export/report action for this target's incident history renders here. */}
          </span>
        );
      },
    }),
  ];

  return (
    <Panel
      title="Target manager"
      footer={
        <>
          <button
            type="button"
            onClick={() => setEditing(emptyTargetForm())}
            disabled={degradedReason !== null}
          >
            Add target
          </button>
          <ExportButtons
            label="targets"
            disabled={targets.length === 0}
            onExportCsv={() => targetsTable(targets).download("reachability-targets", "csv")}
            onExportJson={() => targetsTable(targets).download("reachability-targets", "json")}
          />
        </>
      }
    >
      {degradedReason ? (
        <EmptyState title="Target management requires the agent" description={degradedReason} />
      ) : (
        <DataTable
          data={targets}
          columns={columns}
          getRowId={(row) => row.target.id}
          emptyMessage="No targets configured"
        />
      )}

      {editing && (
        <TargetFormModal
          open
          initialValues={editing}
          probeModesAvailable={probeModesAvailable}
          degradedReason={capabilities.data?.degraded_reason ?? null}
          onCancel={() => setEditing(null)}
          onSubmit={async (target) => {
            await mutations.upsertTarget(target);
            setEditing(null);
          }}
          /* Item 19-8: only where an in-the-moment consent flow exists
             (Windows). On Linux `elevationSupported` is false, so the modal
             never renders the affordance and the polkit prompt the
             `Configure` tier already raises stays the only one. */
          onElevatedSubmit={
            mutations.elevationSupported
              ? async (target) => {
                  await mutations.upsertTargetElevated(target);
                  setEditing(null);
                }
              : undefined
          }
          extraFields={(values, set, errors) => (
            <CheckFields
              values={values.check}
              onChange={(check) => set("check", check)}
              error={errors.check}
            />
          )}
        />
      )}

      {pendingDelete && (
        <div
          className="au-reachability__confirm-delete"
          role="alertdialog"
          aria-label="Confirm delete"
        >
          <p>
            Delete target <strong>{pendingDelete.target.name}</strong>?
          </p>
          <button
            type="button"
            onClick={async () => {
              await mutations.removeTarget(pendingDelete.target.id);
              setPendingDelete(null);
            }}
          >
            Delete
          </button>
          <button type="button" onClick={() => setPendingDelete(null)}>
            Cancel
          </button>
        </div>
      )}
    </Panel>
  );
}
