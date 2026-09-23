import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import * as themeContext from "../../../design/theme/ThemeContext";
import { ThemeProvider } from "../../../design";
import { ResourceRing, type RingSpec } from "./OverviewHud";

/**
 * `seriesKey: null` throughout - these tests target `ResourceRing`'s own `React.memo` boundary,
 * not `useSeededSparkline`'s history back-fill (already covered by `OverviewHud.test.tsx`), so
 * every fixture here deliberately skips the history query (`seriesKey === null` disables it - see
 * `useSeededSparkline`) rather than needing `mockIPC`.
 */
const BASE_SPEC: RingSpec = {
  key: "test",
  label: "Test",
  value: 42,
  ts: 1_000,
  status: "success",
  seriesKey: null,
};

/**
 * `client` is created once per `renderRing` call and captured by `Wrapper`'s closure, not
 * instantiated inside `Wrapper`'s own body - `render(..., { wrapper })` re-invokes `Wrapper` on
 * every `rerender()` (the same reason `ThemeProvider` always re-executes there too), and a fresh
 * `QueryClient` each time would change `QueryClientProvider`'s context value identity, which
 * forces every `useQuery` consumer (`useSeededSparkline` inside `ResourceRing`) to re-render
 * regardless of `ResourceRing`'s own `React.memo` bailout - context updates always propagate
 * through memo boundaries to their consumers. Mirrors `OverviewHud.test.tsx`'s `renderHud`.
 */
function renderRing(spec: RingSpec) {
  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<ResourceRing spec={spec} />, { wrapper: Wrapper });
}

/**
 * Render-count spy for `ResourceRing`'s memoisation tests (13-6), the same technique as
 * `CpuHeatmap.test.tsx`: `Gauge` (`ResourceRing`'s own child) calls `useTheme` unconditionally on
 * every genuine execution and never otherwise, so spying on it is an exact, content-independent
 * signal of whether `ResourceRing`'s memoised subtree actually re-rendered. `React.Profiler`'s
 * `onRender` is not used here - see `CpuHeatmap.test.tsx`'s helper docs for why it isn't a reliable
 * per-subtree bailout signal under `rerender()`. Spied via its source module
 * (`design/theme/ThemeContext`) rather than the `design` barrel, since `Gauge` imports `useTheme`
 * directly from that source module, bypassing the barrel re-export.
 */
function renderCountSpy() {
  return vi.spyOn(themeContext, "useTheme");
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("ResourceRing", () => {
  // 13-6: `OverviewHud` rebuilds a fresh `RingSpec` object literal for every ring on every
  // render (the snapshot itself is a new object every 1 Hz tick), so a plain `React.memo` would
  // be a no-op - these assert the custom comparator actually engages on the primitive fields it
  // reads (and, in the other direction, never masks a real change to this ring's own value).
  describe("re-render memoisation", () => {
    it("does not re-render when its own spec fields are unchanged, only the object reference", () => {
      const spy = renderCountSpy();
      const view = renderRing({ ...BASE_SPEC });
      const callsBefore = spy.mock.calls.length;
      // A fresh spec object with identical values - simulates OverviewHud rebuilding `rings`
      // because a *different* ring (e.g. GPU) changed, while this ring's own value did not.
      view.rerender(<ResourceRing spec={{ ...BASE_SPEC }} />);
      expect(spy.mock.calls.length).toBe(callsBefore);
    });

    it("re-renders when its own value changes", () => {
      const spy = renderCountSpy();
      const view = renderRing({ ...BASE_SPEC });
      const callsBefore = spy.mock.calls.length;
      view.rerender(<ResourceRing spec={{ ...BASE_SPEC, value: 55 }} />);
      expect(spy.mock.calls.length).toBeGreaterThan(callsBefore);
    });

    it("re-renders on a genuine tick (ts changes) even when the value hasn't moved", () => {
      // Documents the sparkline constraint from the plan: `useSeededSparkline`/`useSparklineBuffer`
      // merge a new point into history during their own render pass, so a ring must still
      // re-render on a new `ts` (a real tick) or that tick's point would silently never reach the
      // sparkline buffer. Uses an unknown (`null`) value throughout so the sparkline buffer never
      // gains a real point and `TimeSeries` never builds a live `uPlot` chart - keeping this test
      // scoped to the re-render assertion, not chart construction (already exercised for real data
      // only in `TimeSeries.test.tsx`, which mocks `uplot` itself).
      const unknownSpec: RingSpec = { ...BASE_SPEC, value: null, status: "info" };
      const spy = renderCountSpy();
      const view = renderRing({ ...unknownSpec, ts: 1_000 });
      const callsBefore = spy.mock.calls.length;
      view.rerender(<ResourceRing spec={{ ...unknownSpec, ts: 2_000 }} />);
      expect(spy.mock.calls.length).toBeGreaterThan(callsBefore);
    });

    it("re-renders when its own value goes from a number to unknown (null)", () => {
      const spy = renderCountSpy();
      const view = renderRing({ ...BASE_SPEC });
      const callsBefore = spy.mock.calls.length;
      view.rerender(<ResourceRing spec={{ ...BASE_SPEC, value: null, status: "info" }} />);
      expect(spy.mock.calls.length).toBeGreaterThan(callsBefore);
    });

    it("re-renders when its own value goes from unknown (null) back to a number", () => {
      const spy = renderCountSpy();
      const view = renderRing({ ...BASE_SPEC, value: null, status: "info" });
      const callsBefore = spy.mock.calls.length;
      view.rerender(<ResourceRing spec={{ ...BASE_SPEC }} />);
      expect(spy.mock.calls.length).toBeGreaterThan(callsBefore);
    });

    it("does not re-render when two unknown (null) readings repeat", () => {
      const spy = renderCountSpy();
      const nullSpec: RingSpec = { ...BASE_SPEC, value: null, ts: null, status: "info" };
      const view = renderRing({ ...nullSpec });
      const callsBefore = spy.mock.calls.length;
      view.rerender(<ResourceRing spec={{ ...nullSpec }} />);
      expect(spy.mock.calls.length).toBe(callsBefore);
    });
  });
});
