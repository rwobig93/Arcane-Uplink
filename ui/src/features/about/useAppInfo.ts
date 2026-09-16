import { useEffect, useState } from "react";
import { getName, getVersion } from "@tauri-apps/api/app";

export interface UseAppInfoResult {
  name: string | null;
  version: string | null;
  loading: boolean;
  /** Set only if the `plugin:app` IPC round-trip itself fails; `name`/`version` stay `null`. */
  error: string | null;
}

/**
 * App display name + version straight from Tauri's own `plugin:app` bridge,
 * which reads `productName`/`version` from `ui/src-tauri/tauri.conf.json` -
 * the app's actual source of truth for its shipped version, not
 * `ui/package.json` (which only versions the pnpm package and isn't read by
 * Tauri's bundler/updater). Both calls are IPC round-trips, so callers see
 * `loading: true` until they resolve rather than a fabricated placeholder.
 */
export function useAppInfo(): UseAppInfoResult {
  const [name, setName] = useState<string | null>(null);
  const [version, setVersion] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    // Runs exactly once (empty deps below): `loading`/`error` already start
    // at their "nothing resolved yet" defaults, so there's nothing to reset
    // here - only the resolved values need setting, from the `.then`/`.catch`
    // callbacks below (never synchronously in the effect body itself).
    let cancelled = false;

    Promise.all([getName(), getVersion()])
      .then(([appName, appVersion]) => {
        if (cancelled) return;
        setName(appName);
        setVersion(appVersion);
      })
      .catch((err: unknown) => {
        if (cancelled) return;
        setError(err instanceof Error ? err.message : String(err));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, []);

  return { name, version, loading, error };
}
