import { useEffect, useState } from "react";

import type { WidgetView } from "../lib/types";
import { WidgetsClient } from "../lib/widgetsClient";

export type WidgetConfigState =
  | { status: "loading" }
  | { status: "ready"; widget: WidgetView }
  | { status: "error"; message: string };

/** This widget window's own config, kept current by `widgets://config` pushes. */
export function useWidgetConfig(id: string | undefined): WidgetConfigState {
  const [state, setState] = useState<WidgetConfigState>({ status: "loading" });

  useEffect(() => {
    if (!id) return;
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    WidgetsClient.onOwnConfig((widget) => {
      if (widget.id === id) setState({ status: "ready", widget });
    }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    });
    WidgetsClient.get(id)
      .then((widget) => {
        if (!cancelled) setState({ status: "ready", widget });
      })
      .catch((error: unknown) => {
        if (!cancelled) setState({ status: "error", message: WidgetsClient.errorMessage(error) });
      });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [id]);

  return id ? state : { status: "error", message: "No widget id in the address" };
}
