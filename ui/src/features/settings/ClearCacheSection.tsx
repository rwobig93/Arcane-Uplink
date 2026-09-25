import { useState } from "react";

import { Badge, Modal, Panel } from "../../design";
import { uiStorageRequestReset } from "../../app/ipc/client";

type ClearCacheState =
  | { status: "idle" }
  | { status: "pending" }
  | { status: "success" }
  | { status: "error"; message: string };

/**
 * User-initiated "clear cache" action (item 16-2). Today the only thing this
 * clears is the UI's own local preference store, via the same
 * `ui_storage_request_reset` command item 14-19 uses for corruption recovery
 * - this button just supplies the `"userRequested"` reason instead of
 * `"corrupt"`, so it moves the store aside unconditionally rather than only
 * when it reads unhealthy. The name stays deliberately general in case more
 * joins it later; nothing speculative is built for that yet.
 */
export function ClearCacheSection() {
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [state, setState] = useState<ClearCacheState>({ status: "idle" });

  const confirm = () => {
    setState({ status: "pending" });
    uiStorageRequestReset("userRequested")
      .then(() => {
        setState({ status: "success" });
        setConfirmOpen(false);
      })
      .catch((error: unknown) =>
        setState({
          status: "error",
          message: error instanceof Error ? error.message : String(error),
        }),
      );
  };

  return (
    <Panel title="Cache">
      <p className="au-settings-hint">
        Clear saved UI preferences - theme, widget layout and tile configuration - if something
        looks wrong and you want a clean slate.
      </p>

      <button
        type="button"
        className="au-btn--danger"
        onClick={() => {
          setState({ status: "idle" });
          setConfirmOpen(true);
        }}
      >
        Clear cache
      </button>

      {state.status === "success" && (
        <div className="au-settings-field">
          <Badge tone="success">Cache will be cleared</Badge>
          <p className="au-settings-hint">
            Your preferences will be cleared the next time Arcane Uplink starts.
          </p>
        </div>
      )}

      {state.status === "error" && (
        <div className="au-settings-error">
          <Badge tone="danger">Failed</Badge>
          <p>{state.message}</p>
        </div>
      )}

      <Modal
        open={confirmOpen}
        onClose={() => setConfirmOpen(false)}
        title="Clear cache?"
        footer={
          <>
            <button type="button" onClick={() => setConfirmOpen(false)}>
              Cancel
            </button>
            <button
              type="button"
              className="au-btn--danger"
              disabled={state.status === "pending"}
              onClick={confirm}
            >
              {state.status === "pending" ? "Clearing..." : "Clear cache"}
            </button>
          </>
        }
      >
        <p>
          This clears your saved UI preferences - theme, widget layout and tile configuration.
          Nothing is deleted: your current settings are moved aside to a folder named with today's
          date and time, in case you need them back.
        </p>
        <p>
          This does not happen immediately. It takes effect the next time you start Arcane Uplink -
          until then, everything keeps working as it is now.
        </p>
      </Modal>
    </Panel>
  );
}
