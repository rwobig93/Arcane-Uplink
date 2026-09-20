import { setWorkerUrl } from "maplibre-gl";
// MapLibre v6 moved the tile worker into its own ES module and the shipped
// bundle resolves it at runtime with
// `new URL("./maplibre-gl-worker.mjs", import.meta.url).href`. Vite cannot
// see that statically, so the file is never emitted; under Tauri the request
// for the missing path is then answered by the asset protocol with
// `index.html` at HTTP 200, and the module worker dies on HTML-as-JS. That
// failure is silent (MapLibre only guards a *synchronous* `new Worker`
// throw), which is why the map used to paint its background layer and
// nothing else with `mapError` still `null`. `?worker&url` routes the file
// through Vite's worker pipeline so the sibling `maplibre-gl-shared.mjs`
// import it makes is bundled in - plain `?url` would emit the worker
// verbatim without that sibling. See MapLibre's v5-to-v6 migration guide.
import maplibreWorkerUrl from "maplibre-gl/dist/maplibre-gl-worker.mjs?worker&url";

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
 *
 * Second root cause (`temp/todo/9-6-network-map-black-box.md`): MapLibre v6's
 * worker has to be wired up by the bundler - see the import comment above -
 * and when it cannot start, MapLibre reports *nothing*. `configureWorker` is
 * the fix; `describeLoadFailure` is the guard that turns any future repeat of
 * that silence into a visible reason instead of a black rectangle.
 */
export class MapSupport {
  /**
   * How long the map may take to reach MapLibre's `idle` event before it is
   * treated as failed. The basemap is a bundled geojson and there is no tile
   * or style URL to fetch (`basemap.ts`), so a healthy map reaches `idle`
   * in well under a second even on a cold start - this is a safety net for
   * "never", not a race against slow loading.
   */
  static readonly LOAD_TIMEOUT_MS = 15_000;

  private static readonly STALL_REASON =
    "The map loaded its style but never finished rendering, which usually means one of " +
    "its own assets could not be loaded. Reload the app; if it keeps happening, this is a bug.";

  private static readonly WEBGL2_REASON =
    "This map needs WebGL2, which your graphics driver or browser does not provide. " +
    "Other WebGL effects in this app can still work on WebGL1, but MapLibre (the map " +
    "library) requires WebGL2 specifically.";

  private static readonly JAVASCRIPT_CONTENT_TYPE = /(java|ecma)script/i;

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

  /** The bundler-resolved URL of MapLibre's worker module. */
  static workerUrl(): string {
    return maplibreWorkerUrl;
  }

  /**
   * Hand MapLibre the worker URL the bundler emitted. Must run before any
   * `new Map()`; MapLibre reads `config.WORKER_URL` when it first acquires
   * its worker pool and falls back to the `import.meta.url` guess above when
   * it is empty.
   */
  static configureWorker(): void {
    setWorkerUrl(maplibreWorkerUrl);
  }

  /**
   * Reason to show when the map never reached `idle`. Probes the worker
   * asset first, because a worker that 404s - or that a SPA-fallback asset
   * handler answers with `index.html` at HTTP 200 - is the one failure mode
   * MapLibre reports nothing at all for.
   */
  static async describeLoadFailure(): Promise<string> {
    return (await MapSupport._probeWorkerAsset()) ?? MapSupport.STALL_REASON;
  }

  /** `null` when the worker asset looks like JavaScript, a reason string otherwise. */
  private static async _probeWorkerAsset(): Promise<string | null> {
    const url = maplibreWorkerUrl;
    try {
      const response = await fetch(url);
      if (!response.ok) {
        return `The map's worker script could not be loaded (HTTP ${response.status} for ${url}).`;
      }
      const contentType = response.headers.get("content-type") ?? "-";
      if (!MapSupport.JAVASCRIPT_CONTENT_TYPE.test(contentType)) {
        return (
          `The map's worker script was served as "${contentType}" instead of JavaScript ` +
          `(${url}), so the map could not start its worker. The asset is probably missing ` +
          "from this build."
        );
      }
      return null;
    } catch (error) {
      return `The map's worker script could not be fetched (${url}): ${MapSupport.describeError(error)}`;
    }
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
