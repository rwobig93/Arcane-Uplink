import { useEffect, useState } from "react";

import { setCloseToTrayEnabled, trayStatus } from "../ipc/client";
import { useUiStore } from "../store/uiStore";

/**
 * Keeps the Rust side's effective close-to-tray flag
 * (`ui/src-tauri/src/tray.rs`) in sync with the user's persisted
 * preference, re-derived every time it changes: effective only when the
 * tray was created *and* the user has both enabled the preference and
 * confirmed they can see the icon (see `uiStore.ts` doc comments). Also
 * exposes `trayCreated` so Settings can grey out the toggle entirely when
 * there's no tray at all.
 */
export function useSyncCloseToTray(): { trayCreated: boolean | null } {
  const [trayCreated, setTrayCreated] = useState<boolean | null>(null);
  const closeToTrayEnabled = useUiStore((s) => s.closeToTrayEnabled);
  const trayVisibleConfirmed = useUiStore((s) => s.trayVisibleConfirmed);

  useEffect(() => {
    let cancelled = false;
    trayStatus()
      .then((status) => {
        if (!cancelled) setTrayCreated(status.created);
      })
      .catch(() => {
        if (!cancelled) setTrayCreated(false);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    if (trayCreated === null) return;
    const requested = closeToTrayEnabled && trayVisibleConfirmed;
    setCloseToTrayEnabled(requested).catch(() => {});
  }, [trayCreated, closeToTrayEnabled, trayVisibleConfirmed]);

  return { trayCreated };
}
