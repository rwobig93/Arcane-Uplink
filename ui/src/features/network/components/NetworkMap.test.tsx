import { render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../../design";
import { NetworkMap } from "./NetworkMap";
import { MapSupport } from "./mapSupport";

/**
 * jsdom has neither WebGL2 nor `ResizeObserver`, so both are stubbed per
 * test below rather than relying on the real MapLibre/browser behaviour -
 * this file exercises `NetworkMap`'s own fallback/resize wiring (plan
 * `temp/todo/6-2-network-map-blank.md`), not MapLibre itself.
 */
const mapConstructorSpy = vi.fn();
let constructorError: Error | null = null;
const resize = vi.fn();
const remove = vi.fn();
const on = vi.fn();

vi.mock("maplibre-gl", () => {
  class MockMap {
    on = on;
    addControl = vi.fn();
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
  return { Map: MockMap };
});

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

beforeEach(() => {
  constructorError = null;
  mapConstructorSpy.mockClear();
  resize.mockClear();
  remove.mockClear();
  on.mockClear();
  MockResizeObserver.instances = [];
  vi.stubGlobal("ResizeObserver", MockResizeObserver);
  // jsdom always reports no WebGL2 support; force it "on" here so these
  // tests exercise MapLibre construction/resize, not the no-WebGL2 path
  // (covered separately below).
  vi.spyOn(MapSupport, "hasWebgl2").mockReturnValue(true);
  vi.spyOn(MapSupport, "logDiagnostic").mockImplementation(() => {});
});

afterEach(() => {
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
});
