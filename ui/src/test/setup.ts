import "@testing-library/jest-dom/vitest";
import { afterEach, beforeEach, vi } from "vitest";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";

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
      return { created: false };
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

afterEach(() => {
  clearMocks();
});
