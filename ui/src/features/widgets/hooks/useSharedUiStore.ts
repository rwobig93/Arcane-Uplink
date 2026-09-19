import { useEffect } from "react";

import { useUiStore } from "../../../app/store/uiStore";

/**
 * Widget windows share `localStorage` with the main window; re-reading the
 * persisted UI store on `storage` events makes theme changes apply live.
 */
export function useSharedUiStore(): void {
  useEffect(() => {
    const onStorage = () => {
      void useUiStore.persist.rehydrate();
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, []);
}
