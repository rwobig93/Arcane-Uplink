export interface ActionRegistryEntry {
  id: "Notify" | "BlockApp" | "KillProcess" | "Throttle" | "RunScript";
  label: string;
  /** Only `Notify` has a real `ActionHandler` today (`uplink-core::Action`).
   * The rest are reserved future variants (documented, unimplemented) - kept
   * here, disabled, so the rule editor's "Actions" list doesn't need rework
   * once they're implemented. */
  implemented: boolean;
}

export const ACTION_REGISTRY: ActionRegistryEntry[] = [
  { id: "Notify", label: "Notify", implemented: true },
  { id: "BlockApp", label: "Block app (not yet available)", implemented: false },
  { id: "KillProcess", label: "Kill process (not yet available)", implemented: false },
  { id: "Throttle", label: "Throttle (not yet available)", implemented: false },
  { id: "RunScript", label: "Run script (not yet available)", implemented: false },
];
