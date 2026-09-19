import { Geometry, Mesh, Program, type Transform } from "ogl";
import type { OGLRenderingContext } from "ogl";

import { hexToRgb01 } from "../colorUtils";
import { buildFieldParticles } from "./particleField";
import { emberFragment, emberVertex, rockFragment, rockVertex } from "./runesShaders";
import type { AmbientScene, AmbientSceneContext, SceneConfig } from "./types";

/**
 * The Runes theme's ambient scene: a full-screen procedural rock background
 * (`rockFragment` - value-noise stone with cracks and a sparse SDF-glyph
 * rune grid, each glyph fading on its own staggered timer with an
 * occasional pulse travelling along its strokes) plus a field of drifting
 * ember particles - all reading `uPrimary`/`uSecondary`/`uSpeed` from the
 * theme's `effects` palette (see `runesShaders.ts`).
 *
 * Unlike `SigilScene`/`HologramScene`, the rock mesh stays visible even
 * when `update`'s `active` is false: the plan calls for reduced motion to
 * show "static rock with the runes dimly lit" rather than nothing, so the
 * shader itself freezes its animated glow into a single dim, unmoving
 * value (`uActive` uniform) instead of the scene hiding its mesh.
 */
export class RunesScene implements AmbientScene {
  #gl: OGLRenderingContext;
  #root: Transform;
  #speed: number;

  #rock: Mesh;
  #rockProgram: Program;

  #embers: Mesh | null = null;
  #emberProgram: Program | null = null;
  #particleCount = -1;

  constructor(ctx: AmbientSceneContext) {
    this.#gl = ctx.gl;
    this.#root = ctx.root;
    this.#speed = ctx.config.speed;

    const primary = hexToRgb01(ctx.config.palette.primary);
    const secondary = hexToRgb01(ctx.config.palette.secondary);

    this.#rockProgram = new Program(this.#gl, {
      vertex: rockVertex,
      fragment: rockFragment,
      uniforms: {
        uTime: { value: 0 },
        uSpeed: { value: ctx.config.speed },
        uActive: { value: 1 },
        uFadeRate: { value: 1 },
        uResolution: { value: [1, 1] },
        uPrimary: { value: primary },
        uSecondary: { value: secondary },
      },
      transparent: false,
      depthTest: false,
      depthWrite: false,
    });
    this.#rock = new Mesh(this.#gl, {
      geometry: new Geometry(this.#gl, {
        position: { size: 2, data: new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]) },
        uv: { size: 2, data: new Float32Array([0, 0, 1, 0, 0, 1, 1, 1]) },
        index: { data: new Uint16Array([0, 1, 2, 1, 3, 2]) },
      }),
      program: this.#rockProgram,
    });
    this.#rock.setParent(this.#root);

    this.setParticleCount(ctx.particleCount);
  }

  setParticleCount(count: number): void {
    if (count === this.#particleCount) return;
    this.#particleCount = count;
    // Low tier (0 particle budget) also slows the rune glow fades - the
    // plan's "low tier renders a static rock texture with slow fades and
    // no bloom" (bloom itself is disabled by `EffectsScene`/`TierConfig`,
    // never here).
    this.#rockProgram.uniforms.uFadeRate.value = count > 0 ? 1 : 0.35;

    if (this.#embers) {
      this.#embers.setParent(null);
      this.#embers = null;
      this.#emberProgram = null;
    }
    if (count <= 0) return;

    const { positions, seeds } = buildFieldParticles(count);
    this.#emberProgram = new Program(this.#gl, {
      vertex: emberVertex,
      fragment: emberFragment,
      uniforms: {
        uTime: { value: 0 },
        uSpeed: { value: this.#speed },
        uPrimary: { value: this.#rockProgram.uniforms.uPrimary.value },
        uSecondary: { value: this.#rockProgram.uniforms.uSecondary.value },
      },
      transparent: true,
      depthWrite: false,
    });
    this.#embers = new Mesh(this.#gl, {
      geometry: new Geometry(this.#gl, {
        position: { size: 3, data: positions },
        aSeed: { size: 1, data: seeds },
      }),
      program: this.#emberProgram,
      mode: this.#gl.POINTS,
    });
    this.#embers.setParent(this.#root);
  }

  setPalette(config: SceneConfig): void {
    this.#speed = config.speed;
    const primary = hexToRgb01(config.palette.primary);
    const secondary = hexToRgb01(config.palette.secondary);

    this.#rockProgram.uniforms.uSpeed.value = config.speed;
    this.#rockProgram.uniforms.uPrimary.value = primary;
    this.#rockProgram.uniforms.uSecondary.value = secondary;

    if (this.#emberProgram) {
      this.#emberProgram.uniforms.uSpeed.value = config.speed;
      this.#emberProgram.uniforms.uPrimary.value = primary;
      this.#emberProgram.uniforms.uSecondary.value = secondary;
    }
  }

  resize(width: number, height: number): void {
    // Aspect-corrects the rune grid so cells stay square instead of
    // stretching with the viewport - the only scene here whose background
    // is screen-space (NDC quad), so it's also the only one that needs the
    // real pixel size.
    this.#rockProgram.uniforms.uResolution.value = [width, height];
  }

  update(tSec: number, active: boolean): void {
    this.#rockProgram.uniforms.uActive.value = active ? 1 : 0;
    if (active) {
      this.#rockProgram.uniforms.uTime.value = tSec;
      if (this.#emberProgram) this.#emberProgram.uniforms.uTime.value = tSec;
    }
    // The rock+glyph background stays visible either way (static, dimly-lit
    // runes under reduced motion instead of vanishing); only the decorative
    // ember particles hide, same as every other scene's extras.
    if (this.#embers) this.#embers.visible = active;
  }

  dispose(): void {
    this.#rock.setParent(null);
    if (this.#embers) this.#embers.setParent(null);
  }
}
