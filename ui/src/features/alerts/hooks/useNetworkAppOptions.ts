import { usePillarQuery, type UsePillarQueryResult } from "../../../app/ipc/pillars";
import type { ComboboxOption } from "../../../design";
import { appTrafficToOptions } from "../lib/networkAppOptions";

/**
 * Network app options for the rule editor's app `Combobox` (20-15), sourced
 * directly from the `network` pillar's `Live` read command (the same source
 * the network feature's own live table uses). Built on the generic
 * `usePillarQuery` rather than importing the network feature's hook,
 * mirroring `useSeriesOptions`'s reasoning (17-6): every alerts hook only
 * reaches into `app/ipc/pillars` and `design`, never another feature's
 * directory.
 */
export function useNetworkAppOptions(): UsePillarQueryResult<ComboboxOption[]> {
  const result = usePillarQuery("network", { Read: "Live" });
  const response = result.data;
  const apps =
    response && typeof response === "object" && "Live" in response ? response.Live.apps : null;
  return {
    ...result,
    data: apps ? appTrafficToOptions(apps) : null,
  };
}
