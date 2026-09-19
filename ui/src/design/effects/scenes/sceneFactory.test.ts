import { describe, expect, it, vi } from "vitest";

// jsdom has no WebGL, so `createAmbientScene` exercising a real scene
// implementation (RunesScene, here) needs just enough of "ogl" stubbed to
// construct without touching real WebGL - same approach as
// `../EffectsScene.test.ts`. Sigil/Hologram's own extra ogl types (Torus,
// Plane) are stubbed too since `sceneFactory.ts` imports those modules
// unconditionally, even though this file never asks it to construct one.
vi.mock("ogl", () => {
  class StubProgram {
    uniforms: Record<string, { value: unknown }>;
    constructor(_gl: unknown, opts: { uniforms?: Record<string, { value: unknown }> }) {
      this.uniforms = opts.uniforms ?? {};
    }
  }
  class StubMesh {
    visible = true;
    setParent(): void {}
  }
  class StubGeometry {
    attributes = {};
  }
  class StubTorus {}
  class StubPlane {}
  return {
    Program: StubProgram,
    Mesh: StubMesh,
    Geometry: StubGeometry,
    Torus: StubTorus,
    Plane: StubPlane,
  };
});

import { NoneScene } from "./NoneScene";
import { RunesScene } from "./RunesScene";
import { createAmbientScene } from "./sceneFactory";
import type { AmbientSceneContext } from "./types";

const stubContext: AmbientSceneContext = {
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  gl: {} as any,
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  root: {} as any,
  particleCount: 0,
  config: { palette: { primary: "#ff9d52", secondary: "#ff5233" }, speed: 0.5 },
};

describe("createAmbientScene", () => {
  it('creates a `RunesScene` for "runes"', () => {
    const scene = createAmbientScene("runes", stubContext);
    expect(scene).toBeInstanceOf(RunesScene);
  });

  it("falls back to NoneScene for an unrecognised scene kind instead of throwing", () => {
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const scene = createAmbientScene("not-a-real-kind" as any, stubContext);
    expect(scene).toBeInstanceOf(NoneScene);
  });
});
