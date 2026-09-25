import { usePillarQuery, type UsePillarQueryResult } from "../../../app/ipc/pillars";
import type { ComboboxOption } from "../../../design";
import { seriesDescriptorsToOptions } from "../lib/seriesOptions";

/**
 * Metric series options for the rule editor's series `Combobox` (17-6),
 * sourced from the same `resources` pillar `ListSeries` read command as the
 * History screen's `ui/src/features/resources/hooks/useSeriesList.ts`.
 *
 * Built directly on the generic `usePillarQuery` rather than importing that
 * hook: every other alerts hook only reaches into `app/ipc/pillars` and
 * `design`, never another feature's directory (`ui/src/features/alerts/**`
 * is this item's owned scope), and `usePillarQuery` itself is not
 * resources-feature-scoped - its TanStack Query key is
 * `["pillar", "resources", command]` and it needs no resources-only
 * provider, just the app-level `QueryClientProvider` every feature already
 * sits under. So this is the same seam `useSeriesList` uses, just reached
 * from the alerts side of it instead of duplicating a second IPC path.
 *
 * `ListSeries` only returns series that have been sampled at least once
 * (plan Decision: "assists, does not restrict") - callers must treat a
 * value missing from this list as "not currently reporting yet", not
 * "invalid".
 */
export function useSeriesOptions(): UsePillarQueryResult<ComboboxOption[]> {
  const result = usePillarQuery("resources", { Read: "ListSeries" });
  const response = result.data;
  const descriptors =
    response && typeof response === "object" && "Series" in response ? response.Series : null;
  return {
    ...result,
    data: descriptors ? seriesDescriptorsToOptions(descriptors) : null,
  };
}
