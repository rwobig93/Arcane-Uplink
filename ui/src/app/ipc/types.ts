/**
 * Hand-written mirrors of the wire types `ui/src-tauri/src/ipc/mod.rs` (item
 * 1-1) and `crates/uplink-proto/src/agent.rs` serialise to JSON for the
 * frontend. Kept in one file so the JSON shape (`#[serde(...)]` attributes on
 * the Rust side) only has to be cross-checked in one place; there is no
 * shared codegen between the two ends yet.
 */

/** Mirrors `uplink_proto::client::ConnectionStatus` (`#[serde(tag = "state", rename_all = "camelCase")]`). */
export type ConnectionStatus =
  | { state: "connecting"; attempt: number }
  | { state: "connected"; protocolVersion: number; agentVersion: string }
  | { state: "disconnected"; lastError: string | null; retryInMs: number };

export function isConnected(status: ConnectionStatus): boolean {
  return status.state === "connected";
}

/** Mirrors `uplink_core::collector::PrivilegeMode` (externally tagged, no rename). */
export type PrivilegeMode = "Privileged" | "Degraded";

/** Mirrors `uplink_core::collector::CollectorHealth` (externally tagged, no rename). */
export type CollectorHealth =
  "Healthy" | "Starting" | { Degraded: { reason: string } } | { Unavailable: { reason: string } };

export function collectorHealthIsHealthy(health: CollectorHealth): boolean {
  return health === "Healthy";
}

export interface CollectorStatus {
  name: string;
  health: CollectorHealth;
}

/** Mirrors `uplink_proto::agent::AgentStatus` (no `rename_all`, fields stay snake_case). */
export interface AgentStatus {
  agent_version: string;
  protocol_version: number;
  uptime_secs: number;
  privilege_mode: PrivilegeMode;
  paused: boolean;
  collectors: CollectorStatus[];
}

/** Mirrors `uplink_proto::agent::LogLevel`. */
export type LogLevel = "Error" | "Warn" | "Info" | "Debug" | "Trace";

/** Mirrors `ui/src-tauri/src/ipc/mod.rs::IpcCommandError` (`#[serde(tag = "kind", rename_all = "camelCase")]`). */
export type IpcCommandError =
  | { kind: "notConnected" }
  | { kind: "rejected"; code: string; message: string }
  | { kind: "failed"; message: string };

export function isIpcCommandError(value: unknown): value is IpcCommandError {
  return (
    typeof value === "object" &&
    value !== null &&
    "kind" in value &&
    ["notConnected", "rejected", "failed"].includes((value as { kind: unknown }).kind as string)
  );
}

/** Mirrors `ui/src-tauri/src/tray.rs::TrayStatus`. */
export interface TrayStatus {
  created: boolean;
  /** The host's saved close-to-tray preference, loaded from `tray.json`
   * before the first window can be closed. The host owns this value - the
   * UI renders it rather than keeping a second copy (see
   * `ui/src-tauri/src/tray_settings.rs`). */
  closeToTrayEnabled: boolean;
}

/** Mirrors `ui/src-tauri/src/tray.rs::SetCloseToTrayResult`. */
export interface SetCloseToTrayResult {
  applied: boolean;
}

/** Mirrors `ui/src-tauri/src/platform.rs::current_platform`'s return value. */
export type Platform = "windows" | "linux" | "macos" | "unknown";

/** Mirrors `ui/src-tauri/src/webview_storage.rs::Durability`. */
export type UiStorageDurability = "durable" | "notDurable" | "unknown";

/**
 * Mirrors `ui/src-tauri/src/webview_storage.rs::ResetReason`. `"corrupt"` is
 * the guarded automatic recovery path - it only ever moves a store that
 * still reads `notDurable`. `"userRequested"` is an explicit user gesture
 * ("clear cache") and moves the store unconditionally, even if it reads
 * healthy.
 */
export type UiStorageResetReason = "corrupt" | "userRequested";

/**
 * Mirrors `ui/src-tauri/src/webview_storage.rs::UiStorageHealth` - whether
 * this launch's `localStorage` writes (i.e. everything in
 * `ui/src/app/store/uiStore.ts`) will still be there after a restart.
 *
 * `"unknown"` is the honest answer when nothing could be inspected (a first
 * launch, or a non-WebView2 engine); it is never rendered as healthy, and
 * every unresolved path is `null` rather than a fabricated value.
 */
export interface UiStorageHealth {
  durability: UiStorageDurability;
  /** The LevelDB log line proving `notDurable`, or `null`. */
  detail: string | null;
  /** The `Local Storage` directory inspected, or `null`. */
  storePath: string | null;
  /** The user asked for a reset; the next startup applies it. */
  resetPending: boolean;
  /** This launch started by moving a corrupt store aside. */
  resetApplied: boolean;
  /** Where that store was moved - nothing is ever deleted. */
  movedTo: string | null;
  /** Why the pending or just-applied reset was requested, or `null` when
   * neither `resetPending` nor `resetApplied` is set. */
  resetReason: UiStorageResetReason | null;
}
