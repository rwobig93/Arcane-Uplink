import "@testing-library/jest-dom/vitest";
import { afterEach, beforeEach, vi } from "vitest";
import { cleanup, configure } from "@testing-library/react";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";

/**
 * `App.tsx`'s `AppShell` and every route in `ui/src/app/routes.tsx` are
 * `React.lazy`-loaded (item 7-5), so the first render of `<App>` in a given
 * test file has to wait on a real dynamic `import()` (module transform +
 * evaluation) before its content replaces `RouteFallback`. Testing
 * Library's default `findBy*`/`waitFor` timeout (1000ms) is tuned for
 * synchronous-ish UI updates, not cold module loads - under `vitest run`'s
 * full-suite worker parallelism that cold load can occasionally exceed
 * 1000ms even though it always resolves well within a few seconds. Raise
 * the default so those awaits wait for the real work instead of racing it;
 * this doesn't weaken any assertion, it just gives legitimate async work
 * enough time to finish.
 */
configure({ asyncUtilTimeout: 5000 });

/**
 * jsdom has no WebGL, so the design system's `EffectsLayer` (real OGL/WebGL
 * canvas) can't run in unit tests - `useGlowRegion` is explicitly a no-op
 * without an `<EffectsLayer>` mounted (see
 * `ui/src/design/effects/EffectsLayerContext.tsx`), so replacing it with a
 * passthrough here is safe: every other design-system component (Panel,
 * ThemeProvider, EffectsTierProvider, etc.) still runs for real.
 */
vi.mock("../design/effects/EffectsLayer", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../design/effects/EffectsLayer")>();
  return {
    ...actual,
    EffectsLayer: (props: { children?: unknown }) => props.children,
  };
});

/**
 * Global Tauri API mocks for every test (per
 * https://v2.tauri.app/develop/tests/mocking/) - individual test files can
 * still call `mockIPC` again to override specific commands. Defaults are
 * chosen to be the "nothing connected yet, nothing dangerous" state so
 * tests that don't care about IPC still render without unhandled
 * rejections.
 */
function defaultIpcHandler(cmd: string): unknown {
  switch (cmd) {
    case "ipc_connection_status":
      return { state: "disconnected", lastError: null, retryInMs: 1000 };
    case "tray_status":
      return { created: false, closeToTrayEnabled: false };
    case "set_close_to_tray_enabled":
      return { applied: false };
    case "current_platform":
      return "windows";
    case "agent_set_log_level":
      return undefined;
    case "plugin:autostart|is_enabled":
      return false;
    case "plugin:autostart|enable":
    case "plugin:autostart|disable":
      return undefined;
    case "plugin:notification|is_permission_granted":
      return true;
    default:
      return undefined;
  }
}

// jsdom has no `window.matchMedia` - needed at module-load time by `uplot`
// (imported transitively via the design system's barrel export) and by the
// design system's own `usePrefersReducedMotion`/`useIsDocumentVisible`
// hooks. A minimal non-matching stub is enough for tests, which don't
// exercise media-query-driven behaviour directly.
if (typeof window !== "undefined" && !window.matchMedia) {
  window.matchMedia = (query: string) => ({
    matches: false,
    media: query,
    onchange: null,
    addListener: () => {},
    removeListener: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
    dispatchEvent: () => false,
  });
}

// `ui/src/app/shell/Titlebar.tsx` calls `getCurrentWindow()` at module scope
// (once, on first import), which happens before any `beforeEach` hook runs -
// so the window mock has to be established here too, not only per-test.
mockWindows("main");

beforeEach(() => {
  mockWindows("main");
  mockIPC((cmd) => defaultIpcHandler(cmd));
});

afterEach(async () => {
  // Testing Library auto-registers its own `afterEach(cleanup)` the moment a
  // test file imports `@testing-library/react`, but hooks registered from
  // `setupFiles` (this file) turn out to run *before* a test file's own
  // per-file hooks regardless of relative registration order (verified
  // empirically - it's not a plain LIFO stack across the two scopes). Left
  // implicit, that means `clearMocks()` below would already have deleted
  // `window.__TAURI_EVENT_PLUGIN_INTERNALS__`/`window.__TAURI_INTERNALS__
  // .invoke` by the time components actually unmount, so any hook that
  // calls the real Tauri `unlisten()` from its effect cleanup (e.g.
  // `onConnectionStatus`, `useWidgetFeed`) throws "... is not a function" as
  // an unhandled rejection. Call `cleanup()` explicitly first so unmounts -
  // and their effect cleanups - always run while the mocks are still live;
  // Testing Library's own auto-cleanup then simply finds nothing left to
  // unmount.
  cleanup();
  // A `listen()` call that was still in flight at unmount time resolves its
  // promise a tick or two later and calls the real `unlisten()` then (see
  // each hook's `cancelled` guard) - flush the microtask queue so that
  // still lands against live mocks before `clearMocks()` runs.
  await new Promise((resolve) => setTimeout(resolve, 0));
  clearMocks();
});
