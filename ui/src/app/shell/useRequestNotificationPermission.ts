import { useEffect } from "react";
import { isPermissionGranted, requestPermission } from "@tauri-apps/plugin-notification";

/**
 * Requests OS notification permission once on startup so alert toasts
 * (`ui/src-tauri/src/notifications.rs`) can actually show once the alerts
 * pillar (1-3) starts emitting them. Best-effort and silent - a denied
 * permission just means toasts won't show, never a crash.
 */
export function useRequestNotificationPermission(): void {
  useEffect(() => {
    isPermissionGranted()
      .then((granted) => (granted ? undefined : requestPermission()))
      .catch(() => {});
  }, []);
}
