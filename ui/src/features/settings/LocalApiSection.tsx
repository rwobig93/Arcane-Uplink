import { useState } from "react";
import { useQueryClient } from "@tanstack/react-query";

import { Badge, Panel } from "../../design";
import { usePillarQuery } from "../../app/ipc/pillars";
import { useConfigureCommand } from "../../app/ipc/useConfigureCommand";
import {
  agentCommands,
  DEFAULT_LOCAL_API_PORT,
  exampleRequest,
  localApiClient,
  pickLocalApiView,
} from "./localApiClient";
import { validateLocalApiPort } from "./validation";

/**
 * Local REST API settings (item 5-4 step 4).
 *
 * The token is write-only, following the alerts channel-secret pattern
 * (`ui/src/features/alerts/components/ChannelForm.tsx`): a freshly minted
 * token is shown **once**, held only in component state, and can never be
 * retrieved again - the agent has no command that returns a stored one, and
 * `LocalApiView` reports only `token_set`. Nothing here ever renders a token
 * that came from the agent's view, and the example request always carries a
 * placeholder rather than a real value.
 */
export function LocalApiSection() {
  const queryClient = useQueryClient();
  const { data, loading, degraded } = usePillarQuery("agent", agentCommands.localApi());
  const view = pickLocalApiView(data);

  // `null` means "not edited yet - follow the agent's value".
  const [enabledInput, setEnabledInput] = useState<boolean | null>(null);
  const [portInput, setPortInput] = useState<string | null>(null);
  // The one and only copy of a freshly minted token, dropped on dismiss.
  const [mintedToken, setMintedToken] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  const enabled = enabledInput ?? view?.config.enabled ?? false;
  const savedPort = view?.config.port ?? DEFAULT_LOCAL_API_PORT;
  const port = portInput ?? String(savedPort);
  const portCheck = validateLocalApiPort(Number(port));

  const invalidate = () => {
    void queryClient.invalidateQueries({
      queryKey: ["pillar", "agent", agentCommands.localApi()],
    });
  };

  const { state: saveState, run: save } = useConfigureCommand(async () => {
    await localApiClient.setConfig({ enabled, port: Number(port) });
    // Fall back to the agent's own state as the source of truth.
    setEnabledInput(null);
    setPortInput(null);
    invalidate();
  });

  const { state: rotateState, run: rotate } = useConfigureCommand(async () => {
    const token = await localApiClient.rotateToken();
    setMintedToken(token);
    setCopied(false);
    invalidate();
  });

  const copy = async (value: string) => {
    try {
      await navigator.clipboard.writeText(value);
      setCopied(true);
    } catch {
      // Clipboard permission can be refused; the value stays selectable.
      setCopied(false);
    }
  };

  return (
    <Panel title="Local REST API">
      <p className="au-settings-hint">
        An optional read-only HTTP API for local scripts and dashboards. It binds{" "}
        <code>127.0.0.1</code> only, is never reachable from another machine, serves monitoring data
        only, and is disabled until you turn it on.
      </p>

      {degraded ? (
        <p className="au-settings-hint">
          Connect to the agent to view or change the local API settings.
        </p>
      ) : (
        <>
          <div className="au-settings-field au-settings-field--row">
            <Badge tone={view?.listening ? "success" : "neutral"}>
              {view?.listening ? "Listening" : "Not listening"}
            </Badge>
            <Badge tone={view?.token_set ? "success" : "warning"}>
              {view?.token_set ? "Token set" : "No token"}
            </Badge>
            {loading && <span>Loading...</span>}
          </div>

          {view?.problem && <p className="au-settings-error">{view.problem}</p>}

          <div className="au-settings-field au-settings-field--row">
            <label htmlFor="local-api-enabled">
              <input
                id="local-api-enabled"
                type="checkbox"
                checked={enabled}
                onChange={(e) => setEnabledInput(e.target.checked)}
              />
              Enable the local REST API
            </label>
          </div>

          <div className="au-settings-field">
            <label htmlFor="local-api-port">Port</label>
            <div className="au-settings-field--row">
              <input
                id="local-api-port"
                type="number"
                value={port}
                onChange={(e) => setPortInput(e.target.value)}
              />
              <button
                type="button"
                disabled={!portCheck.valid || saveState.status === "pending"}
                onClick={() => void save()}
              >
                {saveState.status === "pending" ? "Applying..." : "Apply"}
              </button>
            </div>
            {!portCheck.valid && <p className="au-settings-error">{portCheck.error}</p>}
            {saveState.status === "success" && <Badge tone="success">Applied</Badge>}
            {saveState.status === "error" && (
              <div className="au-settings-error">
                <Badge tone="danger">Failed</Badge>
                <p>{saveState.message}</p>
                {saveState.elevationGuidance && <p>{saveState.elevationGuidance}</p>}
              </div>
            )}
          </div>

          <div className="au-settings-field">
            <label>Access token</label>
            {mintedToken ? (
              <div className="au-settings-token">
                <p className="au-settings-hint">
                  Copy this token now - it is shown once and cannot be retrieved again. Generating a
                  new one immediately stops the previous token working.
                </p>
                <div className="au-settings-field--row">
                  <input
                    aria-label="New local API token"
                    className="au-settings-token__value"
                    type="text"
                    readOnly
                    value={mintedToken}
                  />
                  <button type="button" onClick={() => void copy(mintedToken)}>
                    {copied ? "Copied" : "Copy"}
                  </button>
                  <button type="button" onClick={() => setMintedToken(null)}>
                    Done
                  </button>
                </div>
              </div>
            ) : (
              <div className="au-settings-field--row">
                <span>
                  {view?.token_set
                    ? "A token is set. It cannot be displayed again - generate a new one to replace it."
                    : "No token yet. Generate one before enabling the API."}
                </span>
                <button
                  type="button"
                  disabled={rotateState.status === "pending"}
                  onClick={() => void rotate()}
                >
                  {rotateState.status === "pending"
                    ? "Generating..."
                    : view?.token_set
                      ? "Generate new token"
                      : "Generate token"}
                </button>
              </div>
            )}
            {rotateState.status === "error" && (
              <div className="au-settings-error">
                <Badge tone="danger">Failed</Badge>
                <p>{rotateState.message}</p>
                {rotateState.elevationGuidance && <p>{rotateState.elevationGuidance}</p>}
              </div>
            )}
          </div>

          <div className="au-settings-field">
            <label>Example request</label>
            <div className="au-settings-field--row">
              <code className="au-settings-example">{exampleRequest(savedPort)}</code>
              <button type="button" onClick={() => void copy(exampleRequest(savedPort))}>
                Copy
              </button>
            </div>
          </div>
        </>
      )}
    </Panel>
  );
}
