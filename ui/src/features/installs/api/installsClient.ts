import type { generated } from "../../../app/ipc/pillars";

type Command = generated.installs.Command;
type Response = generated.installs.Response;
type PackageSourceKind = generated.installs.PackageSourceKind;
type EventQuery = generated.query.EventQuery;

/**
 * Typed command builders for the `installs` pillar, kept separate from the
 * hooks that call them (`hooks/`) so the wire shape is defined once and is
 * trivially unit-testable. Mirrors `ui/src-tauri/src/ipc/pillars/mod.rs` via
 * `ui/src/app/ipc/pillars/generated/installs`. Every command is `Read`-tier -
 * this feature has no configure/act affordance.
 */
export const installsCommands = {
  capabilities: (): Command => ({ Read: "Capabilities" }),
  inventory: (source: PackageSourceKind | null = null): Command => ({
    Read: { Inventory: { source } },
  }),
  events: (query: EventQuery, source: PackageSourceKind | null = null): Command => ({
    Read: { Events: { query, source } },
  }),
  reliability: (query: EventQuery): Command => ({ Read: { Reliability: { query } } }),
};

type ResponseKey = "Inventory" | "Events" | "Capabilities" | "Settings" | "Reliability";

/**
 * Narrows an `installs` pillar `Response` (which includes the bare string
 * `"Ack"`) down to one tagged variant's payload, or `null` when the reply is
 * absent/a different variant - used by every read hook so `usePillarQuery`
 * results stay `Data | null` (never a stale/mismatched variant).
 */
export function pickResponse<V>(data: Response | null, key: ResponseKey): V | null {
  if (!data || typeof data !== "object" || !(key in data)) return null;
  return (data as Record<ResponseKey, V>)[key];
}
