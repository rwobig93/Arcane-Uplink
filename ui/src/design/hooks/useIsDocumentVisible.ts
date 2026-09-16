import { useSyncExternalStore } from "react";

function subscribe(callback: () => void): () => void {
  if (typeof document === "undefined") return () => {};
  document.addEventListener("visibilitychange", callback);
  return () => document.removeEventListener("visibilitychange", callback);
}

function getSnapshot(): boolean {
  if (typeof document === "undefined") return true;
  return document.visibilityState === "visible";
}

function getServerSnapshot(): boolean {
  return true;
}

/**
 * Live `document.visibilityState` as a boolean, per plan step 8
 * (visibility-based pausing): `EffectsLayer` and any other continuous
 * animation loop should stop scheduling work while this is `false` rather
 * than merely hiding the result.
 */
export function useIsDocumentVisible(): boolean {
  return useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot);
}
