import { cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../theme/ThemeProvider";
import { EffectsLayer } from "./EffectsLayer";

// `ui/src/test/setup.ts` globally replaces `EffectsLayer` with a passthrough
// (real WebGL can't run under jsdom) - undo that just for this file, since
// it's specifically testing `EffectsLayer`'s own resize wiring against a
// mocked `EffectsScene` instead.
vi.unmock("./EffectsLayer");

const resize = vi.fn();

// `EffectsScene` does real WebGL work (unavailable in jsdom) - this test
// only cares about what `EffectsLayer` passes to `resize()`, per
// `EffectsScene.ts`'s constructor comment on why the canvas itself must
// never be the size source.
vi.mock("./EffectsScene", () => ({
  EffectsScene: vi.fn().mockImplementation(function MockEffectsScene(this: object) {
    Object.assign(this, {
      resize,
      setConfig: vi.fn(),
      setTheme: vi.fn(),
      dispose: vi.fn(),
      render: vi.fn(),
    });
  }),
}));

describe("EffectsLayer sizing", () => {
  const originalClientWidth = Object.getOwnPropertyDescriptor(Element.prototype, "clientWidth");
  const originalClientHeight = Object.getOwnPropertyDescriptor(Element.prototype, "clientHeight");
  const originalInnerWidth = window.innerWidth;
  const originalInnerHeight = window.innerHeight;

  beforeEach(() => {
    resize.mockClear();
  });

  afterEach(() => {
    cleanup();
    if (originalClientWidth)
      Object.defineProperty(Element.prototype, "clientWidth", originalClientWidth);
    if (originalClientHeight) {
      Object.defineProperty(Element.prototype, "clientHeight", originalClientHeight);
    }
    Object.defineProperty(window, "innerWidth", { value: originalInnerWidth, configurable: true });
    Object.defineProperty(window, "innerHeight", {
      value: originalInnerHeight,
      configurable: true,
    });
  });

  it("resizes the scene to the window viewport, not the canvas's own stale intrinsic size", () => {
    // The exact trap from the bug report: a canvas measured before layout
    // (or after OGL has pinned inline `width`/`height` px styles on it)
    // reports its old/intrinsic 300x150 size, while the window is the real
    // full-window viewport size.
    Object.defineProperty(Element.prototype, "clientWidth", { value: 300, configurable: true });
    Object.defineProperty(Element.prototype, "clientHeight", { value: 150, configurable: true });
    Object.defineProperty(window, "innerWidth", { value: 1280, configurable: true });
    Object.defineProperty(window, "innerHeight", { value: 800, configurable: true });

    render(
      <ThemeProvider>
        <EffectsLayer />
      </ThemeProvider>,
    );

    expect(resize).toHaveBeenCalledWith(1280, 800);
  });
});
