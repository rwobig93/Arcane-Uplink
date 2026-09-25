import { create } from "zustand";

export interface HistoryGroupsState {
  /**
   * Per group/sub-group id open state, overriding each group's default -
   * kept in a module-level store (not `localStorage`-persisted) so it
   * survives switching Resources tabs for the rest of the session. Shared
   * between History's own groups (`HistoryView.tsx`) and Overview's "Cores"
   * panel (`CpuHeatmap.tsx`, item 14-11 Decision 3) since both key off the
   * same per-core-CPU collapsible concept (`CPU_CORES_SUBGROUP_ID`) - one
   * store means the open/closed choice is consistent regardless of which
   * tab the user is on.
   */
  openOverrides: Record<string, boolean>;
  setOpen: (id: string, open: boolean) => void;
}

export const useHistoryGroupsStore = create<HistoryGroupsState>((set) => ({
  openOverrides: {},
  setOpen: (id, open) => set((s) => ({ openOverrides: { ...s.openOverrides, [id]: open } })),
}));
