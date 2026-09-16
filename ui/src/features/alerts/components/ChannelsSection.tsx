import { useState } from "react";

import { Badge, createDataTableColumnHelper, DataTable, Modal } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import {
  useDeleteChannel,
  useSetChannelSecret,
  useTestChannel,
  useUpsertChannel,
} from "../hooks/useChannelActions";
import { CHANNEL_KIND_LABELS, channelKindTag } from "../lib/channelKinds";
import { ChannelForm } from "./ChannelForm";

type ChannelConfig = generated.alerts.ChannelConfig;
type ChannelView = generated.alerts.ChannelView;

const columnHelper = createDataTableColumnHelper<ChannelView>();

/** Notification channel configuration list + form (plan steps 6-8). */
export function ChannelsSection({ channels }: { channels: ChannelView[] }) {
  const [editingChannel, setEditingChannel] = useState<ChannelView | null>(null);
  const [isAdding, setIsAdding] = useState(false);
  const { state: saveState, run: saveChannel, reset: resetSave } = useUpsertChannel();
  const { state: secretState, run: setSecret, reset: resetSecret } = useSetChannelSecret();
  const { state: testState, run: testChannel, reset: resetTest } = useTestChannel();
  const { run: deleteChannel } = useDeleteChannel();

  const closeForm = () => {
    setEditingChannel(null);
    setIsAdding(false);
    resetSave();
    resetSecret();
    resetTest();
  };

  const onSave = (channel: ChannelConfig) => {
    void saveChannel(channel).then(() => {
      // Keep the form open after creating/editing config so the user can
      // immediately set the secret and send a test, matching the write-once
      // secret flow (plan steps 7-8) without a second round trip to reopen.
      if (isAdding) {
        setIsAdding(false);
        setEditingChannel({ config: channel, secret_set: false });
      }
    });
  };

  const columns = [
    columnHelper.accessor((row) => row.config.name, { id: "name", header: "Name" }),
    columnHelper.accessor((row) => row.config.kind, {
      id: "kind",
      header: "Type",
      cell: (info) => CHANNEL_KIND_LABELS[channelKindTag(info.getValue())],
    }),
    columnHelper.accessor((row) => row.config.enabled, {
      id: "enabled",
      header: "Enabled",
      cell: (info) => (
        <Badge tone={info.getValue() ? "success" : "neutral"}>
          {info.getValue() ? "Enabled" : "Disabled"}
        </Badge>
      ),
    }),
    columnHelper.accessor((row) => row.secret_set, {
      id: "secret",
      header: "Secret",
      cell: (info) => (
        <Badge tone={info.getValue() ? "success" : "warning"}>
          {info.getValue() ? "Set" : "Not set"}
        </Badge>
      ),
    }),
    columnHelper.accessor((row) => row, {
      id: "actions",
      header: "Actions",
      cell: (info) => {
        const channel = info.getValue();
        return (
          <div className="au-alerts__row-actions">
            <button type="button" onClick={() => setEditingChannel(channel)}>
              Edit
            </button>
            <button type="button" onClick={() => void deleteChannel(channel.config.id)}>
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
          Add channel
        </button>
      </div>
      <DataTable
        data={channels}
        columns={columns}
        getRowId={(row) => row.config.id}
        height={420}
        emptyMessage="No notification channels configured yet"
      />
      <Modal
        open={isAdding || editingChannel !== null}
        onClose={closeForm}
        title={editingChannel ? "Edit channel" : "Add channel"}
      >
        <ChannelForm
          initialChannel={editingChannel ?? undefined}
          saveState={saveState}
          secretState={secretState}
          testState={testState}
          onSave={onSave}
          onSetSecret={(channelId, secret) => setSecret(channelId, secret)}
          onTest={(channelId) => void testChannel(channelId)}
          onCancel={closeForm}
        />
      </Modal>
    </div>
  );
}
