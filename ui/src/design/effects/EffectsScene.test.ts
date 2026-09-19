import { beforeEach, describe, expect, it, vi } from "vitest";

// jsdom has no WebGL, so `Renderer`'s real constructor throws (`canvas.
// getContext("webgl2"/"webgl")` returns null) - stub just enough of "ogl"
// for `EffectsScene`'s own bloom/glow-quad pipeline to construct without
// touching real WebGL. None of these stubs are exercised by real render
// calls in this file (no test calls `.render()`).
vi.mock("ogl", () => {
  class StubTransform {
    setParent(): void {}
  }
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
    attributes = { position: { data: new Float32Array(8) } };
    updateAttribute(): void {}
  }
  class StubRenderTarget {
    texture = {};
  }
  class StubPost {
    addPass(): void {}
    render(): void {}
  }
  class StubCamera {
    position = { set: () => {} };
    perspective(): void {}
  }
  class StubRenderer {
    gl: Record<string, unknown>;
    dpr = 1;
    constructor() {
      this.gl = { clearColor: () => {}, POINTS: 0, DYNAMIC_DRAW: 0 };
    }
    setSize(): void {}
    render(): void {}
  }
  return {
    Renderer: StubRenderer,
    Camera: StubCamera,
    Transform: StubTransform,
    Mesh: StubMesh,
    Geometry: StubGeometry,
    Program: StubProgram,
    RenderTarget: StubRenderTarget,
    Post: StubPost,
  };
});

const sceneInstances: Array<{
  kind: string;
  ctx: unknown;
  setParticleCount: ReturnType<typeof vi.fn>;
  setPalette: ReturnType<typeof vi.fn>;
  resize: ReturnType<typeof vi.fn>;
  update: ReturnType<typeof vi.fn>;
  dispose: ReturnType<typeof vi.fn>;
}> = [];

// `EffectsScene`'s own orchestration (swap on theme change, apply tier
// config to whichever scene is active) is what this file tests - the real
// `SigilScene`/`HologramScene` classes are exercised indirectly through
// `createAmbientScene` in normal app use, not needed here.
vi.mock("./scenes", () => ({
  createAmbientScene: vi.fn((kind: string, ctx: unknown) => {
    const instance = {
      kind,
      ctx,
      setParticleCount: vi.fn(),
      setPalette: vi.fn(),
      resize: vi.fn(),
      update: vi.fn(),
      dispose: vi.fn(),
    };
    sceneInstances.push(instance);
    return instance;
  }),
}));

import { EffectsScene } from "./EffectsScene";
import { createAmbientScene } from "./scenes";
import { TIER_CONFIGS } from "./tier/types";
import { themes } from "../tokens/themes";

describe("EffectsScene ambient scene swapping", () => {
  beforeEach(() => {
    sceneInstances.length = 0;
    vi.mocked(createAmbientScene).mockClear();
  });

  it("swaps the ambient scene when the theme's scene kind changes", () => {
    const arcaneEffects = themes.arcane.effects;
    const hologramEffects = themes.hologram.effects;
    expect(arcaneEffects).toBeDefined();
    expect(hologramEffects).toBeDefined();

    const canvas = document.createElement("canvas");
    const scene = new EffectsScene(canvas, TIER_CONFIGS.full, arcaneEffects!);

    expect(createAmbientScene).toHaveBeenCalledTimes(1);
    expect(createAmbientScene).toHaveBeenLastCalledWith("sigil", expect.anything());
    const first = sceneInstances[0];

    scene.setTheme(hologramEffects!);

    expect(first.dispose).toHaveBeenCalledTimes(1);
    expect(createAmbientScene).toHaveBeenCalledTimes(2);
    expect(createAmbientScene).toHaveBeenLastCalledWith("hologram", expect.anything());
  });

  it("does not recreate the scene when the theme changes but the scene kind stays the same", () => {
    const arcaneEffects = themes.arcane.effects!;
    const canvas = document.createElement("canvas");
    const scene = new EffectsScene(canvas, TIER_CONFIGS.full, arcaneEffects);
    const active = sceneInstances[0];

    scene.setTheme({ ...arcaneEffects, speed: 2 });

    expect(createAmbientScene).toHaveBeenCalledTimes(1);
    expect(active.dispose).not.toHaveBeenCalled();
    expect(active.setPalette).toHaveBeenCalledWith({ palette: arcaneEffects.palette, speed: 2 });
  });

  it('renders no ambient scene for high-contrast (`scene: "none"`)', () => {
    const highContrastEffects = themes["high-contrast"].effects;
    expect(highContrastEffects).toBeDefined();

    const canvas = document.createElement("canvas");
    new EffectsScene(canvas, TIER_CONFIGS.full, highContrastEffects!);

    expect(createAmbientScene).toHaveBeenCalledWith("none", expect.anything());
  });

  it("applies the tier config's particle count to whichever scene is active", () => {
    const arcaneEffects = themes.arcane.effects!;
    const canvas = document.createElement("canvas");
    const scene = new EffectsScene(canvas, TIER_CONFIGS.full, arcaneEffects);
    const active = sceneInstances[0];

    scene.setConfig(TIER_CONFIGS.minimal);

    expect(active.setParticleCount).toHaveBeenCalledWith(TIER_CONFIGS.minimal.particleCount);
  });

  it("passes the current tier's particle count to a newly swapped-in scene", () => {
    const arcaneEffects = themes.arcane.effects!;
    const hologramEffects = themes.hologram.effects!;
    const canvas = document.createElement("canvas");
    const scene = new EffectsScene(canvas, TIER_CONFIGS.minimal, arcaneEffects);

    scene.setTheme(hologramEffects);

    const ctxArg = vi.mocked(createAmbientScene).mock.calls[1][1] as { particleCount: number };
    expect(ctxArg.particleCount).toBe(TIER_CONFIGS.minimal.particleCount);
  });
});
