import { useCallback, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";

import { WidgetsClient } from "../lib/widgetsClient";
import { widgetsOverviewQueryKey } from "./useWidgetsOverview";

export interface WidgetActions {
  busy: boolean;
  error: string | null;
  run: (action: () => Promise<unknown>) => void;
}

/** Runs one management call at a time, surfacing its error and refreshing the list afterwards. */
export function useWidgetActions(): WidgetActions {
  const queryClient = useQueryClient();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const run = useCallback(
    (action: () => Promise<unknown>) => {
      setBusy(true);
      setError(null);
      action()
        .catch((err: unknown) => setError(WidgetsClient.errorMessage(err)))
        .finally(() => {
          setBusy(false);
          void queryClient.invalidateQueries({ queryKey: widgetsOverviewQueryKey });
        });
    },
    [queryClient],
  );

  return { busy, error, run };
}
