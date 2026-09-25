import type { generated } from "../../../app/ipc/pillars";
import { ACTION_REGISTRY } from "../lib/actionsRegistry";
import { RULE_FIELD_HELP } from "../lib/fieldHelp";
import { FieldHelp } from "./FieldHelp";

type ChannelView = generated.alerts.ChannelView;

export interface ActionsListProps {
  channels: ChannelView[];
  selectedChannelIds: string[];
  onToggleChannel: (channelId: string) => void;
}

/**
 * Registry-driven "Actions" list (plan step 4): every `uplink-core::Action`
 * variant is listed, but only `Notify` is selectable/visible as real
 * behaviour today - it maps 1:1 onto `Rule.channels` (each selected channel
 * yields one `Action::Notify`). The reserved future variants
 * (`BlockApp`/`KillProcess`/`Throttle`/`RunScript`) render as disabled
 * entries only, so this component needs no rework once they're implemented.
 */
export function ActionsList({ channels, selectedChannelIds, onToggleChannel }: ActionsListProps) {
  return (
    <fieldset className="au-alerts__actions-list">
      <legend className="au-alerts__label-row">
        Actions
        <FieldHelp label="Actions" description={RULE_FIELD_HELP.actions} />
      </legend>
      {ACTION_REGISTRY.map((entry) => (
        <div
          key={entry.id}
          className={
            entry.implemented
              ? "au-alerts__action-entry"
              : "au-alerts__action-entry au-alerts__action-entry--disabled"
          }
        >
          <span>{entry.label}</span>
          {entry.id === "Notify" && entry.implemented && (
            <div className="au-alerts__action-channels">
              {channels.length === 0 ? (
                <span>No notification channels configured yet.</span>
              ) : (
                channels.map((channel) => (
                  <label key={channel.config.id} className="au-alerts__checkbox-label">
                    <input
                      type="checkbox"
                      checked={selectedChannelIds.includes(channel.config.id)}
                      onChange={() => onToggleChannel(channel.config.id)}
                    />
                    {channel.config.name}
                  </label>
                ))
              )}
            </div>
          )}
        </div>
      ))}
    </fieldset>
  );
}
