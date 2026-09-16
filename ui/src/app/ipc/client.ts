/**
 * Thin `invoke()`/`listen()` wrapper around the Tauri commands and events
 * exposed by `ui/src-tauri` (item 1-1's `ipc/mod.rs`, plus this item's
 * `tray.rs`/`platform.rs`). Every Tauri pillar item should add its own
 * typed wrapper module next to this one rather than calling `invoke`
 * directly from feature components - keeps the command-name strings in one
 * place per module.
 */
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

import type {
  AgentStatus,
  ConnectionStatus,
  IpcCommandError,
  LogLevel,
  Platform,
  SetCloseToTrayResult,
  TrayStatus,
} from "./types";

export const EVENT_CONNECTION_STATUS = "ipc://connection-status";
export const EVENT_AGENT_STATUS = "agent://status";

export function ipcConnectionStatus(): Promise<ConnectionStatus> {
  return invoke("ipc_connection_status");
}

export function agentStatus(): Promise<AgentStatus> {
  return invoke("agent_status");
}

export function agentSetLogLevel(level: LogLevel): Promise<void> {
  return invoke("agent_set_log_level", { level });
}

export function trayStatus(): Promise<TrayStatus> {
  return invoke("tray_status");
}

export function setCloseToTrayEnabled(enabled: boolean): Promise<SetCloseToTrayResult> {
  return invoke("set_close_to_tray_enabled", { enabled });
}

export function currentPlatform(): Promise<Platform> {
  return invoke("current_platform");
}

export function onConnectionStatus(
  handler: (status: ConnectionStatus) => void,
): Promise<UnlistenFn> {
  return listen<ConnectionStatus>(EVENT_CONNECTION_STATUS, (event) => handler(event.payload));
}

export function onAgentStatus(handler: (status: AgentStatus) => void): Promise<UnlistenFn> {
  return listen<AgentStatus>(EVENT_AGENT_STATUS, (event) => handler(event.payload));
}

/** Normalises anything `invoke()` rejects with into an [`IpcCommandError`]. */
export function toIpcCommandError(error: unknown): IpcCommandError {
  if (
    typeof error === "object" &&
    error !== null &&
    "kind" in error &&
    typeof (error as { kind: unknown }).kind === "string"
  ) {
    return error as IpcCommandError;
  }
  return { kind: "failed", message: error instanceof Error ? error.message : String(error) };
}
