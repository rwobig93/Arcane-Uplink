import { usePillarQuery, type UsePillarQueryResult } from "../../../app/ipc/pillars";
import type { ComboboxOption } from "../../../design";
import { targetStatusesToOptions } from "../lib/reachabilityTargetOptions";

/**
 * Reachability target options for the rule editor's target `Combobox`
 * (20-15), sourced directly from the `reachability` pillar's `Targets` read
 * command. Built on the generic `usePillarQuery` rather than importing the
 * reachability feature's own targets hook, mirroring `useSeriesOptions`'s
 * reasoning (17-6): every alerts hook only reaches into `app/ipc/pillars`
 * and `design`, never another feature's directory.
 */
export function useReachabilityTargetOptions(): UsePillarQueryResult<ComboboxOption[]> {
  const result = usePillarQuery("reachability", { Read: "Targets" });
  const response = result.data;
  const targets =
    response && typeof response === "object" && "Targets" in response ? response.Targets : null;
  return {
    ...result,
    data: targets ? targetStatusesToOptions(targets) : null,
  };
}
