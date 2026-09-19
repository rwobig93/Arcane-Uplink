import { beforeEach, describe, expect, it, vi } from "vitest";

type StubProgramInstance = { uniforms: Record<string, { value: unknown }> };

// jsdom has no WebGL - stub just enough of "ogl" for `RunesScene`'s own
// Program/Mesh/Geometry construction, same approach as
// `../EffectsScene.test.ts`. `programInstances` records every constructed
// `Program` in call order (rock first, ember second when particles are
// on) so the tests below can assert on its uniforms - `RunesScene` keeps
// its programs in true private (`#`) fields, unreachable any other way.
const programInstances: StubProgramInstance[] = [];

vi.mock("ogl", () => {
  class StubProgram {
    uniforms: Record<string, { value: unknown }>;
    constructor(_gl: unknown, opts: { uniforms?: Record<string, { value: unknown }> }) {
      this.uniforms = opts.uniforms ?? {};
      programInstances.push(this);
    }
  }
  class StubMesh {
    visible = true;
    setParent(): void {}
  }
  class StubGeometry {
    attributes = {};
  }
  return { Program: StubProgram, Mesh: StubMesh, Geometry: StubGeometry };
});

import { RunesScene } from "./RunesScene";
import type { AmbientSceneContext } from "./types";

function makeContext(particleCount = 0): AmbientSceneContext {
  return {
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    gl: { POINTS: 0 } as any,
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    root: {} as any,
    particleCount,
    config: { palette: { primary: "#ff9d52", secondary: "#ff5233" }, speed: 0.5 },
  };
}

describe("RunesScene", () => {
  let scene: RunesScene;
  let rock: StubProgramInstance;

  beforeEach(() => {
    programInstances.length = 0;
    scene = new RunesScene(makeContext(0));
    rock = programInstances[0];
  });

  it("seeds the rock shader's palette/speed uniforms from the theme config at construction", () => {
    expect(rock.uniforms.uSpeed.value).toBe(0.5);
    expect(rock.uniforms.uPrimary.value).toEqual([1, 157 / 255, 82 / 255]);
    expect(rock.uniforms.uSecondary.value).toEqual([1, 82 / 255, 51 / 255]);
  });

  it("slows the fade rate at zero particle budget (low tier) and restores it above zero", () => {
    expect(rock.uniforms.uFadeRate.value).toBe(0.35);

    scene.setParticleCount(150);
    expect(rock.uniforms.uFadeRate.value).toBe(1);

    scene.setParticleCount(0);
    expect(rock.uniforms.uFadeRate.value).toBe(0.35);
  });

  it("builds a second (ember) program only once the particle budget is above zero", () => {
    expect(programInstances).toHaveLength(1);

    scene.setParticleCount(150);
    expect(programInstances).toHaveLength(2);

    scene.setParticleCount(0);
    expect(programInstances).toHaveLength(2); // no new program on teardown
  });

  it("advances time and marks the rock active while `update` runs active", () => {
    scene.update(12.5, true);
    expect(rock.uniforms.uTime.value).toBe(12.5);
    expect(rock.uniforms.uActive.value).toBe(1);
  });

  it("freezes time and dims the rock instead of hiding it when `update` runs inactive", () => {
    scene.update(5, true);
    scene.update(999, false);
    // `uTime` stays at the last active value - the shader itself renders a
    // static, dimly-lit frame from `uActive`, so nothing here needs to keep
    // advancing time or hide the mesh (see the class doc comment: unlike
    // Sigil/Hologram, the rock mesh is never toggled invisible).
    expect(rock.uniforms.uTime.value).toBe(5);
    expect(rock.uniforms.uActive.value).toBe(0);
  });

  it("propagates a new palette/speed onto the running rock shader", () => {
    scene.setPalette({ palette: { primary: "#000000", secondary: "#ffffff" }, speed: 2 });
    expect(rock.uniforms.uSpeed.value).toBe(2);
    expect(rock.uniforms.uPrimary.value).toEqual([0, 0, 0]);
    expect(rock.uniforms.uSecondary.value).toEqual([1, 1, 1]);
  });

  it("updates the resolution uniform on resize so the grid stays aspect-correct", () => {
    scene.resize(1920, 1080);
    expect(rock.uniforms.uResolution.value).toEqual([1920, 1080]);
  });

  it("disposes without throwing", () => {
    expect(() => scene.dispose()).not.toThrow();
  });
});
