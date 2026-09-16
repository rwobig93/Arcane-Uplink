import { afterEach, describe, expect, it } from "vitest";

import { mockOffsetDimensions, restoreOffsetDimensions } from "./mockOffsetDimensions";

describe("mockOffsetDimensions", () => {
  afterEach(() => {
    restoreOffsetDimensions();
  });

  it("stubs offsetHeight/offsetWidth to the given fixed values", () => {
    mockOffsetDimensions(480, 800);
    const el = document.createElement("div");
    expect(el.offsetHeight).toBe(480);
    expect(el.offsetWidth).toBe(800);
  });

  it("defaults offsetWidth to 1000 when not given", () => {
    mockOffsetDimensions(200);
    const el = document.createElement("div");
    expect(el.offsetWidth).toBe(1000);
  });

  it("restores the original descriptors", () => {
    const el = document.createElement("div");
    expect(el.offsetHeight).toBe(0);
    mockOffsetDimensions(300);
    expect(el.offsetHeight).toBe(300);
    restoreOffsetDimensions();
    expect(el.offsetHeight).toBe(0);
  });
});
