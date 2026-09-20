import { useRef } from "react";
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { EffectsLayerContext, useGlowRegion, type EffectsLayerApi } from "./EffectsLayerContext";

/**
 * jsdom has no real `ResizeObserver` - this fake captures one entry per
 * `new ResizeObserver(...)` call (mirroring `TimeSeries.test.tsx`'s own
 * fake) so a test can trigger a specific region's resize callback and
 * assert `disconnect()` on unmount.
 */
interface FakeResizeObserverEntry {
  element: Element | null;
  trigger: () => void;
  disconnect: ReturnType<typeof vi.fn<() => void>>;
}

let roEntries: FakeResizeObserverEntry[] = [];

class FakeResizeObserver {
  #entry: FakeResizeObserverEntry;
  constructor(callback: () => void) {
    this.#entry = { element: null, trigger: callback, disconnect: vi.fn() };
    roEntries.push(this.#entry);
  }
  observe(element: Element): void {
    this.#entry.element = element;
  }
  unobserve(): void {}
  disconnect(): void {
    this.#entry.disconnect();
  }
}

function makeApi(): { api: EffectsLayerApi; getRects: Map<string, () => DOMRect | null> } {
  const getRects = new Map<string, () => DOMRect | null>();
  let nextId = 0;
  const api: EffectsLayerApi = {
    registerGlow: (getRect) => {
      const id = `glow-${++nextId}`;
      getRects.set(id, getRect);
      return id;
    },
    unregisterGlow: (id) => {
      getRects.delete(id);
    },
    updateGlow: () => {},
  };
  return { api, getRects };
}

function GlowPanel({ testId }: { testId: string }) {
  const ref = useRef<HTMLDivElement>(null);
  useGlowRegion(ref, { color: "#ffffff" });
  return <div ref={ref} data-testid={testId} />;
}

describe("useGlowRegion - rect caching (item 9-10, forced reflow fix)", () => {
  beforeEach(() => {
    roEntries = [];
    vi.stubGlobal("ResizeObserver", FakeResizeObserver);
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("measures once on registration and never again just from being read every animation frame", () => {
    const spy = vi.spyOn(Element.prototype, "getBoundingClientRect");
    const { api, getRects } = makeApi();
    render(
      <EffectsLayerContext.Provider value={api}>
        <GlowPanel testId="a" />
      </EffectsLayerContext.Provider>,
    );

    expect(spy).toHaveBeenCalledTimes(1);
    const getRect = [...getRects.values()][0];

    // Simulate `EffectsScene.syncGlowMeshes` reading this region's rect on
    // every animation frame - 120 frames, no observed layout change.
    for (let frame = 0; frame < 120; frame++) getRect();

    expect(spy).toHaveBeenCalledTimes(1);
  });

  it("re-measures only the region whose own element was observed to resize", () => {
    const spy = vi.spyOn(Element.prototype, "getBoundingClientRect");
    const { api } = makeApi();
    render(
      <EffectsLayerContext.Provider value={api}>
        <GlowPanel testId="a" />
        <GlowPanel testId="b" />
      </EffectsLayerContext.Provider>,
    );

    expect(spy).toHaveBeenCalledTimes(2); // one measurement per region at registration
    expect(roEntries).toHaveLength(2);

    act(() => {
      roEntries[0].trigger();
    });

    // Region a's ResizeObserver fired -> re-measured; region b untouched.
    expect(spy).toHaveBeenCalledTimes(3);
  });

  it("disconnects a region's ResizeObserver when it unregisters, so route changes do not leak observers", () => {
    const { api } = makeApi();
    const { unmount } = render(
      <EffectsLayerContext.Provider value={api}>
        <GlowPanel testId="a" />
      </EffectsLayerContext.Provider>,
    );

    expect(roEntries).toHaveLength(1);
    expect(roEntries[0].disconnect).not.toHaveBeenCalled();

    unmount();

    expect(roEntries[0].disconnect).toHaveBeenCalledTimes(1);
  });

  it("re-measures every registered region when an unrelated DOM mutation elsewhere could have moved it (no resize of its own element)", async () => {
    const spy = vi.spyOn(Element.prototype, "getBoundingClientRect");
    const { api } = makeApi();
    render(
      <EffectsLayerContext.Provider value={api}>
        <GlowPanel testId="a" />
      </EffectsLayerContext.Provider>,
    );
    expect(spy).toHaveBeenCalledTimes(1);

    // A sibling elsewhere on the page changes - the panel's own element
    // never resizes, so a `ResizeObserver` on it alone would miss this.
    const sibling = document.createElement("div");
    await act(async () => {
      document.body.appendChild(sibling);
      // MutationObserver callbacks run as a microtask.
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(spy).toHaveBeenCalledTimes(2);
    document.body.removeChild(sibling);
  });

  it("re-measures every registered region on window resize", async () => {
    const spy = vi.spyOn(Element.prototype, "getBoundingClientRect");
    const { api } = makeApi();
    render(
      <EffectsLayerContext.Provider value={api}>
        <GlowPanel testId="a" />
      </EffectsLayerContext.Provider>,
    );
    expect(spy).toHaveBeenCalledTimes(1);

    await act(async () => {
      window.dispatchEvent(new Event("resize"));
    });

    expect(spy).toHaveBeenCalledTimes(2);
  });

  it("re-measures every registered region on scroll, including a scroll inside a nested container", async () => {
    const spy = vi.spyOn(Element.prototype, "getBoundingClientRect");
    const { api } = makeApi();
    const { container } = render(
      <EffectsLayerContext.Provider value={api}>
        <div>
          <GlowPanel testId="a" />
        </div>
      </EffectsLayerContext.Provider>,
    );
    expect(spy).toHaveBeenCalledTimes(1);

    const scrollContainer = container.querySelector("div") as HTMLDivElement;
    await act(async () => {
      // Scroll events don't bubble, but a capture-phase listener on
      // `window` still observes them on any nested scroll container.
      scrollContainer.dispatchEvent(new Event("scroll"));
    });

    expect(spy).toHaveBeenCalledTimes(2);
  });
});
