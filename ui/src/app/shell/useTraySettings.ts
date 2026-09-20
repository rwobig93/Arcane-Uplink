import { useCallback, useEffect, useState } from "react";

import { setCloseToTrayEnabled as pushCloseToTrayEnabled, trayStatus } from "../ipc/client";
import { useUiStore } from "../store/uiStore";

export interface TraySettings {
  /** `null` until the host has answered - the toggles stay disabled until then. */
  trayCreated: boolean | null;
  closeToTrayEnabled: boolean;
  trayVisibleConfirmed: boolean;
  setCloseToTrayEnabled: (enabled: boolean) => void;
  setTrayVisibleConfirmed: (confirmed: boolean) => void;
}

/**
 * Reads the host's close-to-tray preference and writes it back on an
 * explicit user gesture.
 *
 * The host owns the preference (`ui/src-tauri/src/tray_settings.rs`) and has
 * already loaded it before the first window can be closed. This hook must
 * therefore never push a value the user did not just choose: an on-mount
 * "sync my local copy to the host" push is exactly what used to overwrite
 * the host's correct value with a webview default, leaving the close guard
 * disarmed and quitting the whole app when the window was closed.
 *
 * `trayVisibleConfirmed` stays local (it gates the toggle in Settings, it is
 * not a thing the close guard reads) and is treated as implied whenever the
 * host reports close-to-tray already on, so a cleared `localStorage` cannot
 * make Settings contradict the host.
 */
export function useTraySettings(): TraySettings {
  const [trayCreated, setTrayCreated] = useState<boolean | null>(null);
  const [closeToTrayEnabled, setCloseToTrayEnabledState] = useState(false);
  const trayVisibleConfirmed = useUiStore((s) => s.trayVisibleConfirmed);
  const setTrayVisibleConfirmedState = useUiStore((s) => s.setTrayVisibleConfirmed);

  useEffect(() => {
    let cancelled = false;
    trayStatus()
      .then((status) => {
        if (cancelled) return;
        setTrayCreated(status.created);
        setCloseToTrayEnabledState(status.closeToTrayEnabled);
        if (status.closeToTrayEnabled) setTrayVisibleConfirmedState(true);
      })
      .catch(() => {
        if (!cancelled) setTrayCreated(false);
      });
    return () => {
      cancelled = true;
    };
  }, [setTrayVisibleConfirmedState]);

  const setCloseToTrayEnabled = useCallback((enabled: boolean) => {
    setCloseToTrayEnabledState(enabled);
    pushCloseToTrayEnabled(enabled)
      .then((result) => setCloseToTrayEnabledState(result.applied))
      .catch(() => setCloseToTrayEnabledState(false));
  }, []);

  const setTrayVisibleConfirmed = useCallback(
    (confirmed: boolean) => {
      setTrayVisibleConfirmedState(confirmed);
      // Withdrawing the confirmation must disarm the guard too, or the user
      // could be left with a window that hides into a tray they cannot see.
      if (!confirmed) setCloseToTrayEnabled(false);
    },
    [setCloseToTrayEnabled, setTrayVisibleConfirmedState],
  );

  return {
    trayCreated,
    closeToTrayEnabled,
    trayVisibleConfirmed,
    setCloseToTrayEnabled,
    setTrayVisibleConfirmed,
  };
}
