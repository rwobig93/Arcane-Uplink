import { useEffect } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";

import { WidgetsClient } from "../lib/widgetsClient";

export const widgetsOverviewQueryKey = ["widgets", "overview"] as const;

/** Widget list and settings, refreshed whenever Rust announces a change (`widgets://changed`). */
export function useWidgetsOverview() {
  const queryClient = useQueryClient();
  const query = useQuery({ queryKey: widgetsOverviewQueryKey, queryFn: WidgetsClient.list });

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    WidgetsClient.onChanged(() => {
      void queryClient.invalidateQueries({ queryKey: widgetsOverviewQueryKey });
    }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [queryClient]);

  return query;
}
