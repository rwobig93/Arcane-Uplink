import { useCallback, useEffect, useState } from "react";

import { Badge } from "../../design";
import { uiStorageHealth, uiStorageRequestReset } from "../ipc/client";
import type { UiStorageHealth } from "../ipc/types";
import { deriveStoragePersistenceNotice } from "./storagePersistence";
import "./storagePersistenceBanner.css";

/**
 * Tells the user when their UI preferences are silently not being saved, and
 * offers the one repair that works (item 14-19).
 *
 * The failure this surfaces is invisible by construction: a corrupt LevelDB
 * write-ahead log inside the WebView2 profile makes every `localStorage`
 * write read back correctly *this* launch and vanish at the next one, for
 * the whole `arcane-uplink-ui-store` key - theme, effects tier, sidebar and
 * tray confirmation alike. The host detects it from LevelDB's own log
 * (`ui/src-tauri/src/webview_storage.rs`); this is the half that makes sure
 * the user is told rather than left wondering why the theme keeps resetting.
 *
 * **Nothing here may be remembered in `localStorage`.** A "already shown"
 * flag kept there would be the first casualty of the very defect being
 * reported, so the dismissal below is React state only: it lasts for this
 * launch, and the banner comes back next launch if the fault is still there.
 * That is the intended behaviour, not an oversight.
 */
export function StoragePersistenceBanner() {
  const [health, setHealth] = useState<UiStorageHealth | null>(null);
  const [dismissed, setDismissed] = useState(false);
  const [requesting, setRequesting] = useState(false);
  const [requestError, setRequestError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    uiStorageHealth()
      .then((result) => {
        if (!cancelled) setHealth(result ?? null);
      })
      // A host that cannot answer is not evidence of a fault - stay silent.
      .catch(() => {
        if (!cancelled) setHealth(null);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const requestReset = useCallback(() => {
    setRequesting(true);
    setRequestError(null);
    uiStorageRequestReset("corrupt")
      .then((result) => setHealth(result ?? null))
      .catch((error: unknown) =>
        setRequestError(error instanceof Error ? error.message : String(error)),
      )
      .finally(() => setRequesting(false));
  }, []);

  if (!health || dismissed) return null;
  const notice = deriveStoragePersistenceNotice(health);
  if (!notice) return null;

  return (
    <div
      className={`au-storage-banner au-storage-banner--${notice.tone}`}
      role={notice.tone === "warning" ? "alert" : "status"}
    >
      <Badge tone={notice.tone}>{notice.badge}</Badge>
      <div className="au-storage-banner__text">
        <strong>{notice.headline}</strong>
        <span>{notice.body}</span>
        <span className="au-storage-banner__path">
          {notice.pathLabel}: {notice.path}
        </span>
        {requestError && (
          <span className="au-storage-banner__path">Reset request failed: {requestError}</span>
        )}
      </div>
      <div className="au-storage-banner__actions">
        {notice.offerReset && (
          <button type="button" onClick={requestReset} disabled={requesting}>
            {requesting ? "Scheduling..." : "Reset preference store"}
          </button>
        )}
        <button type="button" onClick={() => setDismissed(true)}>
          Dismiss
        </button>
      </div>
    </div>
  );
}
