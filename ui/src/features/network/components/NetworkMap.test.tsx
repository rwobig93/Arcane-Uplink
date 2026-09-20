import { act, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../../design";
import { NetworkMap } from "./NetworkMap";
import { MapSupport } from "./mapSupport";

/**
 * jsdom has neither WebGL2 nor `ResizeObserver`, so both are stubbed per
 * test below rather than relying on the real MapLibre/browser behaviour -
 * this file exercises `NetworkMap`'s own fallback/resize wiring (plan
 * `temp/todo/6-2-network-map-blank.md`), not MapLibre itself.
 *
 * The mock keeps MapLibre's listeners so a test can drive the `load`/`idle`
 * events that decide whether the map is healthy. That matters for item 9-6:
 * the black-box defect was a map that fired `load`, raised no `error`, and
 * then never reached `idle` because its worker asset was served as
 * `index.html`. A mock that only counts `on()` calls cannot express that.
 */
const mapConstructorSpy = vi.fn();
let constructorError: Error | null = null;
const resize = vi.fn();
const remove = vi.fn();
const addControl = vi.fn();
const listeners = new Map<string, ((...args: unknown[]) => void)[]>();
const on = vi.fn((event: string, handler: (...args: unknown[]) => void) => {
  listeners.set(event, [...(listeners.get(event) ?? []), handler]);
});
// `NetworkMap.tsx` calls `setWorkerUrl` at module scope, i.e. while the
// mock factory below is still running, so this one spy has to exist before
// the hoisted `vi.mock` rather than alongside the others.
const { setWorkerUrl } = vi.hoisted(() => ({ setWorkerUrl: vi.fn() }));

function emit(event: string, ...args: unknown[]) {
  act(() => {
    for (const handler of listeners.get(event) ?? []) handler(...args);
  });
}

vi.mock("maplibre-gl", () => {
  class MockMap {
    on = on;
    addControl = addControl;
    addSource = vi.fn();
    addLayer = vi.fn();
    setPixelRatio = vi.fn();
    remove = remove;
    resize = resize;

    constructor(options: unknown) {
      mapConstructorSpy(options);
      if (constructorError) throw constructorError;
    }
  }
  return { Map: MockMap, setWorkerUrl };
});

// deck.gl's overlay wants a real GL context as soon as it is attached; these
// tests only care that `NetworkMap` builds and attaches one, and that a
// throw from doing so is not swallowed.
vi.mock("@deck.gl/maplibre", () => ({
  MapLibreOverlay: class {
    setProps = vi.fn();
  },
}));

/**
 * `NetworkMap.tsx` calls `MapSupport.configureWorker()` at module scope, so
 * the call has already happened by the time any hook below runs - capture it
 * here rather than trying to observe it per test.
 */
const workerUrlsSetAtImport = setWorkerUrl.mock.calls.map((call) => call[0]);

class MockResizeObserver {
  static instances: MockResizeObserver[] = [];
  observe = vi.fn();
  unobserve = vi.fn();
  disconnect = vi.fn();
  private readonly callback: ResizeObserverCallback;

  constructor(callback: ResizeObserverCallback) {
    this.callback = callback;
    MockResizeObserver.instances.push(this);
  }

  trigger() {
    this.callback([], this as unknown as ResizeObserver);
  }
}

function renderMap() {
  return render(
    <ThemeProvider>
      <NetworkMap endpoints={[]} />
    </ThemeProvider>,
  );
}

/**
 * Runs out the map's load watchdog, flushing the promises it chains, then
 * hands the timers back so Testing Library's own async helpers work
 * normally.
 */
async function runOutLoadWatchdog() {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(MapSupport.LOAD_TIMEOUT_MS + 1);
  });
  vi.useRealTimers();
}

beforeEach(() => {
  constructorError = null;
  mapConstructorSpy.mockClear();
  resize.mockClear();
  remove.mockClear();
  on.mockClear();
  addControl.mockReset();
  listeners.clear();
  MockResizeObserver.instances = [];
  vi.stubGlobal("ResizeObserver", MockResizeObserver);
  // jsdom always reports no WebGL2 support; force it "on" here so these
  // tests exercise MapLibre construction/resize, not the no-WebGL2 path
  // (covered separately below).
  vi.spyOn(MapSupport, "hasWebgl2").mockReturnValue(true);
  vi.spyOn(MapSupport, "logDiagnostic").mockImplementation(() => {});
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("NetworkMap error handling", () => {
  it("shows the failure reason in an EmptyState when the MapLibre constructor throws", async () => {
    constructorError = Object.assign(new Error("WebGL2 not supported"), {
      name: "GPUInitializationError",
    });

    renderMap();

    await waitFor(() => expect(screen.getByText("Map unavailable")).toBeInTheDocument());
    expect(screen.getByText(/WebGL2/)).toBeInTheDocument();
    // Never a bare/blank box - the container div is not rendered once the map fails.
    expect(document.querySelector(".au-network-map")).not.toBeInTheDocument();
  });

  it("shows the no-WebGL2 reason without ever attempting to construct the map", async () => {
    vi.spyOn(MapSupport, "hasWebgl2").mockReturnValue(false);

    renderMap();

    await waitFor(() => expect(screen.getByText("Map unavailable")).toBeInTheDocument());
    expect(mapConstructorSpy).not.toHaveBeenCalled();
  });

  it("resizes the map whenever the container's ResizeObserver fires (e.g. a 0px-high mount)", async () => {
    renderMap();

    await waitFor(() => expect(MockResizeObserver.instances.length).toBe(1));
    resize.mockClear();

    MockResizeObserver.instances[0].trigger();

    expect(resize).toHaveBeenCalledTimes(1);
  });

  it("shows an EmptyState when building the map's layers or overlay throws", async () => {
    addControl.mockImplementation(() => {
      throw new Error("deck.gl overlay rejected this MapLibre version");
    });

    renderMap();
    // MapLibre's `Evented` swallows a throw out of a listener, so without the
    // component's own try/catch this failure is invisible.
    emit("load");

    await waitFor(() => expect(screen.getByText("Map unavailable")).toBeInTheDocument());
    expect(screen.getByText("deck.gl overlay rejected this MapLibre version")).toBeInTheDocument();
  });
});

describe("NetworkMap worker wiring (item 9-6)", () => {
  it("hands MapLibre a bundler-emitted worker URL before any map is constructed", () => {
    // MapLibre v6 resolves its worker with `new URL("./maplibre-gl-worker.mjs",
    // import.meta.url)` inside its own dist, which Vite cannot see - so unless
    // the app sets the URL the file is never emitted and the worker silently
    // never starts.
    expect(MapSupport.workerUrl()).toMatch(/maplibre-gl-worker/);
    expect(workerUrlsSetAtImport).toContain(MapSupport.workerUrl());
  });

  it("surfaces a map that loads but never renders as an EmptyState, with the worker's content type", async () => {
    vi.useFakeTimers();
    // Exactly what Tauri's asset protocol answered for the missing worker:
    // HTTP 200 with the SPA's index.html.
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue({
        ok: true,
        headers: new Headers({ "content-type": "text/html" }),
      }),
    );

    renderMap();
    // MapLibre reports success ...
    emit("load");
    // ... and then never reaches `idle`, because its worker never replied.
    await runOutLoadWatchdog();

    await waitFor(() => expect(screen.getByText("Map unavailable")).toBeInTheDocument());
    expect(screen.getByText(/served as "text\/html" instead of JavaScript/)).toBeInTheDocument();
  });

  it("reports a worker asset that is missing outright", async () => {
    vi.useFakeTimers();
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue({ ok: false, status: 404, headers: new Headers() }),
    );

    renderMap();
    emit("load");
    await runOutLoadWatchdog();

    await waitFor(() => expect(screen.getByText("Map unavailable")).toBeInTheDocument());
    expect(screen.getByText(/HTTP 404/)).toBeInTheDocument();
  });

  it("leaves a map that reaches idle alone", async () => {
    vi.useFakeTimers();
    const fetchSpy = vi.fn();
    vi.stubGlobal("fetch", fetchSpy);

    renderMap();
    emit("load");
    emit("idle");
    await runOutLoadWatchdog();

    expect(screen.queryByText("Map unavailable")).not.toBeInTheDocument();
    expect(document.querySelector(".au-network-map")).toBeInTheDocument();
    expect(fetchSpy).not.toHaveBeenCalled();
  });
});
