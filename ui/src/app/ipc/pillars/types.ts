/**
 * Frontend mirrors of the pillar bridge wire types in
 * `ui/src-tauri/src/ipc/pillars/mod.rs`, typed per pillar over the
 * `cargo xtask gen-ts` output in `./generated`.
 */
import type * as generated from "./generated";

interface PillarShape<Command, Response, Topic, Event> {
  command: Command;
  response: Response;
  topic: Topic;
  event: Event;
}

export interface PillarTypes {
  agent: PillarShape<
    generated.agent.Command,
    generated.agent.Response,
    generated.agent.Topic,
    generated.agent.Event
  >;
  alerts: PillarShape<
    generated.alerts.Command,
    generated.alerts.Response,
    generated.alerts.Topic,
    generated.alerts.Event
  >;
  installs: PillarShape<
    generated.installs.Command,
    generated.installs.Response,
    generated.installs.Topic,
    generated.installs.Event
  >;
  network: PillarShape<
    generated.network.Command,
    generated.network.Response,
    generated.network.Topic,
    generated.network.Event
  >;
  reachability: PillarShape<
    generated.reachability.Command,
    generated.reachability.Response,
    generated.reachability.Topic,
    generated.reachability.Event
  >;
  resources: PillarShape<
    generated.resources.Command,
    generated.resources.Response,
    generated.resources.Topic,
    generated.resources.Event
  >;
  updates: PillarShape<
    generated.updates.Command,
    generated.updates.Response,
    generated.updates.Topic,
    generated.updates.Event
  >;
}

export type PillarName = keyof PillarTypes;

/** Mirrors `RouteMode`: who served the value. */
export type RouteMode = "agent" | "fallback";

export interface Degraded {
  reason: string;
}

/** Mirrors `PillarError` (`#[serde(tag = "kind", rename_all = "camelCase")]`). */
export type PillarError =
  | { kind: "notConnected" }
  | { kind: "unknownPillar"; pillar: string }
  | { kind: "badRequest"; message: string }
  | { kind: "tierNotAllowed"; tier: generated.core.TsPermissionTier; mode: RouteMode }
  | { kind: "rejected"; code: string; message: string }
  | { kind: "failed"; message: string };

/** Mirrors `PillarReply` (`#[serde(tag = "status")]`). */
export type PillarReply<Data> =
  { status: "ok"; source: RouteMode; data: Data } | { status: "degraded"; reason: string };

/** Mirrors `PillarMessage` (`#[serde(tag = "kind")]`). */
export type PillarMessage<Event> =
  | { kind: "event"; source: RouteMode; data: Event }
  | { kind: "degraded"; reason: string }
  | { kind: "error"; error: PillarError };

/** Hook state; `data` is `null` whenever the value is unknown (loading, degraded or failed). */
export interface PillarState<Data> {
  loading: boolean;
  error: PillarError | null;
  degraded: Degraded | null;
  data: Data | null;
  source: RouteMode | null;
  /**
   * Client receive time (`Date.now()`), i.e. when this `data` arrived in the
   * UI - `null` whenever `data` is `null` (loading, degraded or failed never
   * carry a receive time, matching `data`'s own null-while-unknown rule).
   * Distinct from any server-side sample timestamp a pillar's own payload
   * may carry (e.g. `ResourceSnapshot.ts_unix_ms`) - this field answers
   * "when did the UI get this", not "when did the agent sample it".
   */
  receivedAtMs: number | null;
}
