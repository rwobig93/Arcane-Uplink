import { useState } from "react";

import type { generated } from "../../../app/ipc/pillars";
import type { ConfigureCommandState } from "../../../app/ipc/useConfigureCommand";
import {
  CHANNEL_KIND_LABELS,
  CHANNEL_KIND_TAGS,
  SMTP_TLS_OPTIONS,
  channelForEdit,
  channelKindHasSecret,
  channelKindTag,
  defaultChannelKind,
  secretFieldLabel,
  storedChannelFields,
  type ChannelKindTag,
} from "../lib/channelKinds";
import { WriteOnlyField } from "./WriteOnlyField";

type ChannelConfig = generated.alerts.ChannelConfig;
type ChannelView = generated.alerts.ChannelView;

export interface ChannelFormProps {
  initialChannel?: ChannelView;
  saveState: ConfigureCommandState;
  secretState: ConfigureCommandState;
  testState: ConfigureCommandState;
  onSave: (channel: ChannelConfig) => void;
  onSetSecret: (channelId: string, secret: string) => Promise<void> | void;
  onTest: (channelId: string) => void;
  onCancel: () => void;
}

function blankChannel(): ChannelConfig {
  return {
    id: crypto.randomUUID(),
    name: "",
    enabled: true,
    kind: defaultChannelKind("DesktopToast"),
  };
}

/**
 * Channel form derived from the actual `ChannelKind` variant fields (plan
 * step 6). Secrets (webhook/Discord/Slack URLs, ntfy/Gotify tokens, SMTP
 * password) are write-only: the input starts empty, is never pre-filled
 * from `ChannelView.secret_set`, and is cleared immediately after a
 * successful save (plan steps 7-8) - only a masked "set"/"not set" badge and
 * a "Replace" action ever reflect prior state. The fields the agent withholds
 * at Read tier (ntfy topic, server URL path, SMTP username - item 4-11) follow
 * the same rule through `WriteOnlyField`.
 */
export function ChannelForm({
  initialChannel,
  saveState,
  secretState,
  testState,
  onSave,
  onSetSecret,
  onTest,
  onCancel,
}: ChannelFormProps) {
  const [channel, setChannel] = useState<ChannelConfig>(() =>
    initialChannel ? channelForEdit(initialChannel.config) : blankChannel(),
  );
  const stored = storedChannelFields(initialChannel?.config.kind);
  const [secretInput, setSecretInput] = useState("");
  const [replacingSecret, setReplacingSecret] = useState(!initialChannel);
  const isNew = !initialChannel;
  const kindTag = channelKindTag(channel.kind);
  const hasSecret = channelKindHasSecret(kindTag);
  const secretIsSet = initialChannel?.secret_set ?? false;

  const onKindTagChange = (tag: ChannelKindTag) => {
    setChannel({ ...channel, kind: defaultChannelKind(tag) });
  };

  const submitSecret = async () => {
    if (!secretInput) return;
    await onSetSecret(channel.id, secretInput);
    // Never round-trip the value the user just typed - clear immediately
    // once the save attempt resolves, success or failure.
    setSecretInput("");
  };

  return (
    <form
      className="au-alerts__channel-form"
      onSubmit={(e) => {
        e.preventDefault();
        onSave(channel);
      }}
    >
      <div className="au-alerts__field">
        <label htmlFor="channel-name">Name</label>
        <input
          id="channel-name"
          type="text"
          value={channel.name}
          onChange={(e) => setChannel({ ...channel, name: e.target.value })}
        />
      </div>

      <div className="au-alerts__field au-alerts__field-row">
        <label htmlFor="channel-enabled">
          <input
            id="channel-enabled"
            type="checkbox"
            checked={channel.enabled}
            onChange={(e) => setChannel({ ...channel, enabled: e.target.checked })}
          />
          Enabled
        </label>
        <label htmlFor="channel-kind">Type</label>
        <select
          id="channel-kind"
          value={kindTag}
          disabled={!isNew}
          onChange={(e) => onKindTagChange(e.target.value as ChannelKindTag)}
        >
          {CHANNEL_KIND_TAGS.map((tag) => (
            <option key={tag} value={tag}>
              {CHANNEL_KIND_LABELS[tag]}
            </option>
          ))}
        </select>
      </div>

      {kindTag === "Ntfy" &&
        typeof channel.kind === "object" &&
        "Ntfy" in channel.kind &&
        (() => {
          const ntfy = channel.kind.Ntfy;
          const setNtfy = (patch: Partial<typeof ntfy>) =>
            setChannel({ ...channel, kind: { Ntfy: { ...ntfy, ...patch } } });
          return (
            <div className="au-alerts__kind-fields">
              <WriteOnlyField
                id="channel-ntfy-server"
                label="Server URL"
                name="server URL"
                kept={ntfy.server_url_set}
                stored={stored.serverUrl}
                value={ntfy.server_url}
                onChange={(server_url) => setNtfy({ server_url })}
                onKeptChange={(server_url_set) => setNtfy({ server_url_set, server_url: "" })}
              />
              <WriteOnlyField
                id="channel-ntfy-topic"
                label="Topic"
                name="topic"
                kept={ntfy.topic_set}
                stored={stored.topic}
                value={ntfy.topic}
                onChange={(topic) => setNtfy({ topic })}
                onKeptChange={(topic_set) => setNtfy({ topic_set, topic: "" })}
              />
            </div>
          );
        })()}

      {kindTag === "Gotify" &&
        typeof channel.kind === "object" &&
        "Gotify" in channel.kind &&
        (() => {
          const gotify = channel.kind.Gotify;
          const setGotify = (patch: Partial<typeof gotify>) =>
            setChannel({ ...channel, kind: { Gotify: { ...gotify, ...patch } } });
          return (
            <div className="au-alerts__kind-fields">
              <WriteOnlyField
                id="channel-gotify-server"
                label="Server URL"
                name="server URL"
                kept={gotify.server_url_set}
                stored={stored.serverUrl}
                value={gotify.server_url}
                onChange={(server_url) => setGotify({ server_url })}
                onKeptChange={(server_url_set) => setGotify({ server_url_set, server_url: "" })}
              />
            </div>
          );
        })()}

      {kindTag === "Smtp" &&
        typeof channel.kind === "object" &&
        "Smtp" in channel.kind &&
        (() => {
          const smtpChannel = channel.kind as Extract<typeof channel.kind, { Smtp: unknown }>;
          const smtp = smtpChannel.Smtp;
          return (
            <div className="au-alerts__kind-fields">
              <div className="au-alerts__field au-alerts__field-row">
                <label htmlFor="channel-smtp-host">Host</label>
                <input
                  id="channel-smtp-host"
                  type="text"
                  value={smtp.host}
                  onChange={(e) =>
                    setChannel({ ...channel, kind: { Smtp: { ...smtp, host: e.target.value } } })
                  }
                />
                <label htmlFor="channel-smtp-port">Port</label>
                <input
                  id="channel-smtp-port"
                  type="number"
                  value={smtp.port}
                  onChange={(e) =>
                    setChannel({
                      ...channel,
                      kind: { Smtp: { ...smtp, port: Number(e.target.value) } },
                    })
                  }
                />
                <label htmlFor="channel-smtp-tls">TLS</label>
                <select
                  id="channel-smtp-tls"
                  value={smtp.tls}
                  onChange={(e) =>
                    setChannel({
                      ...channel,
                      kind: {
                        Smtp: { ...smtp, tls: e.target.value as (typeof SMTP_TLS_OPTIONS)[number] },
                      },
                    })
                  }
                >
                  {SMTP_TLS_OPTIONS.map((tls) => (
                    <option key={tls} value={tls}>
                      {tls}
                    </option>
                  ))}
                </select>
              </div>
              <WriteOnlyField
                id="channel-smtp-username"
                label="Username (optional)"
                name="username"
                kept={smtp.username_set}
                stored={stored.username}
                value={smtp.username ?? ""}
                onChange={(username) =>
                  setChannel({
                    ...channel,
                    kind: { Smtp: { ...smtp, username: username.trim() || null } },
                  })
                }
                onKeptChange={(username_set) =>
                  setChannel({
                    ...channel,
                    kind: { Smtp: { ...smtp, username_set, username: null } },
                  })
                }
              />
              <div className="au-alerts__field">
                <label htmlFor="channel-smtp-from">From address</label>
                <input
                  id="channel-smtp-from"
                  type="text"
                  value={smtp.from}
                  onChange={(e) =>
                    setChannel({ ...channel, kind: { Smtp: { ...smtp, from: e.target.value } } })
                  }
                />
              </div>
              <div className="au-alerts__field">
                <label htmlFor="channel-smtp-to">To addresses (comma-separated)</label>
                <input
                  id="channel-smtp-to"
                  type="text"
                  value={smtp.to.join(", ")}
                  onChange={(e) =>
                    setChannel({
                      ...channel,
                      kind: {
                        Smtp: {
                          ...smtp,
                          to: e.target.value
                            .split(",")
                            .map((v) => v.trim())
                            .filter(Boolean),
                        },
                      },
                    })
                  }
                />
              </div>
            </div>
          );
        })()}

      {hasSecret && (
        <div className="au-alerts__field au-alerts__secret-field">
          <label>{secretFieldLabel(kindTag)}</label>
          {!replacingSecret ? (
            <div className="au-alerts__field-row">
              <span>{secretIsSet ? "Secret: set" : "Secret: not set"}</span>
              <button type="button" onClick={() => setReplacingSecret(true)}>
                Replace
              </button>
            </div>
          ) : (
            <div className="au-alerts__field-row">
              <input
                type="password"
                autoComplete="off"
                value={secretInput}
                placeholder={secretFieldLabel(kindTag)}
                onChange={(e) => setSecretInput(e.target.value)}
              />
              <button type="button" disabled={!secretInput} onClick={() => void submitSecret()}>
                {secretState.status === "pending" ? "Saving..." : "Save secret"}
              </button>
              {!isNew && (
                <button type="button" onClick={() => setReplacingSecret(false)}>
                  Cancel
                </button>
              )}
            </div>
          )}
          {secretState.status === "error" && (
            <p className="au-alerts__error">{secretState.message}</p>
          )}
        </div>
      )}

      {!isNew && (
        <div className="au-alerts__field">
          <button
            type="button"
            onClick={() => onTest(channel.id)}
            disabled={testState.status === "pending"}
          >
            {testState.status === "pending" ? "Sending test..." : "Send test"}
          </button>
          {testState.status === "success" && <span>Test sent.</span>}
          {testState.status === "error" && <p className="au-alerts__error">{testState.message}</p>}
        </div>
      )}

      {saveState.status === "error" && (
        <div className="au-alerts__error">
          <p>{saveState.message}</p>
          {saveState.elevationGuidance && <p>{saveState.elevationGuidance}</p>}
        </div>
      )}

      <div className="au-alerts__form-actions">
        <button type="submit" disabled={saveState.status === "pending"}>
          {saveState.status === "pending" ? "Saving..." : "Save channel"}
        </button>
        <button type="button" onClick={onCancel}>
          Cancel
        </button>
      </div>
    </form>
  );
}
