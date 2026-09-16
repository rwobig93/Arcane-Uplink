import type { generated } from "../../../app/ipc/pillars";

type Command = generated.alerts.Command;
type Topic = generated.alerts.Topic;
type Response = generated.alerts.Response;
type EventQuery = generated.query.EventQuery;
type Rule = generated.alerts.Rule;
type ChannelConfig = generated.alerts.ChannelConfig;
type ConfigureCommand = generated.alerts.ConfigureCommand;
type QuietHours = generated.alerts.QuietHours;
type Secret = generated.alerts.Secret;

/**
 * Typed command/topic builders for the `alerts` pillar, kept separate from
 * the hooks that call them (`hooks/`) so the wire shape is defined once and
 * is trivially unit-testable - mirrors `ui/src/features/network/api/networkClient.ts`.
 * Per the plan's Corrections, `alerts` is agent-only end to end: every
 * command here can come back `{status: "degraded"}` from the bridge when no
 * agent is connected (the fallback never serves this pillar).
 */

/**
 * Lookback window + row cap for alert/actions-log history reads. This item's
 * success criteria don't call for a dedicated range picker (unlike
 * resources/network/reachability), so a generous fixed window stands in for
 * "recent history".
 */
export const ALERTS_HISTORY_LOOKBACK_MS = 90 * 24 * 60 * 60 * 1000;
export const ALERTS_HISTORY_LIMIT = 200;

function historyQuery(nowMs: number): EventQuery {
  return {
    range: { start_unix_ms: nowMs - ALERTS_HISTORY_LOOKBACK_MS, end_unix_ms: nowMs },
    limit: ALERTS_HISTORY_LIMIT,
  };
}

export const alertsCommands = {
  rules: (): Command => ({ Read: "Rules" }),
  channels: (): Command => ({ Read: "Channels" }),
  quietHours: (): Command => ({ Read: "QuietHours" }),
  activeAlerts: (nowMs: number = Date.now()): Command => ({
    Read: { Alerts: { query: historyQuery(nowMs), state: "Firing" } },
  }),
  alertHistory: (nowMs: number = Date.now()): Command => ({
    Read: { Alerts: { query: historyQuery(nowMs), state: null } },
  }),
  actionsLog: (nowMs: number = Date.now()): Command => ({
    Read: { ActionsLog: { query: historyQuery(nowMs) } },
  }),
  upsertRule: (rule: Rule): ConfigureCommand => ({ UpsertRule: rule }),
  deleteRule: (ruleId: string): ConfigureCommand => ({ DeleteRule: { rule_id: ruleId } }),
  upsertChannel: (channel: ChannelConfig): ConfigureCommand => ({ UpsertChannel: channel }),
  deleteChannel: (channelId: string): ConfigureCommand => ({
    DeleteChannel: { channel_id: channelId },
  }),
  setChannelSecret: (channelId: string, secret: Secret): ConfigureCommand => ({
    SetChannelSecret: { channel_id: channelId, secret },
  }),
  testChannel: (channelId: string): ConfigureCommand => ({
    TestChannel: { channel_id: channelId },
  }),
  setQuietHours: (quietHours: QuietHours): ConfigureCommand => ({ SetQuietHours: quietHours }),
  acknowledgeAlert: (alertId: number): ConfigureCommand => ({
    AcknowledgeAlert: { alert_id: alertId },
  }),
  snoozeAlert: (alertId: number, untilUnixMs: number): ConfigureCommand => ({
    SnoozeAlert: { alert_id: alertId, until_unix_ms: untilUnixMs },
  }),
  unsnoozeAlert: (alertId: number): ConfigureCommand => ({ UnsnoozeAlert: { alert_id: alertId } }),
};

export const alertsTopics = {
  lifecycle: (): Topic => "Lifecycle",
};

type ResponseKey = "Rules" | "Channels" | "QuietHours" | "Alerts" | "ActionsLog";

/**
 * Narrows an `alerts` pillar `Response` (which includes the bare string
 * `"Ack"`) down to one tagged variant's payload, or `null` when the reply is
 * absent/a different variant - keeps every read hook's result `Data | null`.
 */
export function pickAlertsResponse<V>(data: Response | null, key: ResponseKey): V | null {
  if (!data || typeof data !== "object" || !(key in data)) return null;
  return (data as Record<ResponseKey, V>)[key];
}
