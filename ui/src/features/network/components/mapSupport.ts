/**
 * WebGL2 capability probe and error reporting for `NetworkMap`.
 *
 * Root cause (see `temp/todo/6-2-network-map-blank.md`): MapLibre GL JS v6
 * requires a WebGL2 context and throws `GPUInitializationError` *synchronously*
 * from `new Map()` (`_setupPainter`'s `canvas.getContext("webgl2")` returning
 * `null`) when only WebGL1 - or nothing - is available. Before this fix
 * `NetworkMap` had no try/catch around that constructor and no `error`
 * handler, so on a WebGL1-only machine the throw was uncaught: there is no
 * `ErrorBoundary` anywhere in this app, so an uncaught error thrown from a
 * mount effect leaves the map's panel (or the whole app, depending on where
 * React aborts) blank with nothing in the UI explaining why.
 *
 * This is *not* the same as "no WebGL at all": the app's shared
 * `EffectsLayer` (`design/effects/EffectsScene.ts`) uses `ogl`, whose
 * `Renderer` requests `webgl2` but silently falls back to plain `webgl` if
 * that fails (`ogl/src/core/Renderer.js`), so the effects canvas keeps
 * working on WebGL1-only hardware/drivers while MapLibre - which has no such
 * fallback - does not. That's why "the effects layer renders WebGL on this
 * machine" doesn't rule out a WebGL2 gap for the map specifically.
 */
export class MapSupport {
  private static readonly WEBGL2_REASON =
    "This map needs WebGL2, which your graphics driver or browser does not provide. " +
    "Other WebGL effects in this app can still work on WebGL1, but MapLibre (the map " +
    "library) requires WebGL2 specifically.";

  /** Best-effort WebGL2 probe via a throwaway canvas (mirrors `gpuDetection.ts`'s pattern). */
  static hasWebgl2(): boolean {
    try {
      const canvas = document.createElement("canvas");
      return canvas.getContext("webgl2") !== null;
    } catch {
      return false;
    }
  }

  /** The reason to show when WebGL2 support is missing entirely, before construction is attempted. */
  static webgl2UnsupportedReason(): string {
    return MapSupport.WEBGL2_REASON;
  }

  /** Human-readable reason for a MapLibre construction/runtime failure, for `EmptyState`. */
  static describeError(error: unknown): string {
    if (error instanceof Error) {
      if (error.name === "GPUInitializationError" || /webgl2/i.test(error.message)) {
        return MapSupport.WEBGL2_REASON;
      }
      return error.message;
    }
    if (typeof error === "string") return error;
    return "The map failed to initialize for an unknown reason.";
  }

  /**
   * Dev-only console diagnostic the user can paste back when the map is
   * still blank. Never runs in production builds (`import.meta.env.DEV`).
   */
  static logDiagnostic(error: unknown): void {
    if (!import.meta.env.DEV) return;
    const canvas = document.createElement("canvas");
    let webgl1: boolean;
    try {
      webgl1 = canvas.getContext("webgl") !== null;
    } catch {
      webgl1 = false;
    }
    console.group("[NetworkMap] diagnostic");
    console.info("webgl2 supported:", MapSupport.hasWebgl2());
    console.info("webgl1 supported:", webgl1);
    console.info("userAgent:", typeof navigator === "undefined" ? "n/a" : navigator.userAgent);
    console.info("error:", error);
    console.groupEnd();
  }
}
