/**
 * State layer split (plan step 4):
 *
 * - **TanStack Query** (`connectionStatus.ts`, `agentStatus.ts`) owns
 *   anything derived from the IPC client: an initial `invoke()` read seeds
 *   the query cache, then a Tauri event subscription
 *   (`ipc://connection-status` / `agent://status`) pushes updates straight
 *   into the cache via `queryClient.setQueryData` - no polling. Use this for
 *   any future pillar data fetched/subscribed over IPC.
 * - **Zustand** (`uiStore.ts`) owns local-only UI state that has nothing to
 *   do with the agent: theme selection, effects-tier override, sidebar
 *   collapsed state, and the close-to-tray preference (persisted to
 *   `localStorage` - the *effective* value, ANDed with tray availability,
 *   still only takes effect after the Rust side confirms a tray exists; see
 *   `ui/src-tauri/src/tray.rs`).
 *
 * Boundary rule: if a value can change because the agent pushed something,
 * it belongs in a Query; if it only ever changes because the user clicked
 * something in this window, it belongs in the Zustand store.
 */
export { queryClient } from "./queryClient";
export { useConnectionStatus } from "./connectionStatus";
export { useAgentStatus } from "./agentStatus";
export { useUiStore } from "./uiStore";
