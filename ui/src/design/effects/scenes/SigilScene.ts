import { Geometry, Mesh, Program, Torus, type Transform } from "ogl";
import type { OGLRenderingContext } from "ogl";

import { hexToRgb01 } from "../colorUtils";
import { buildRingParticles } from "./particleField";
import { particleFragment, particleVertex, sigilFragment, sigilVertex } from "./sigilShaders";
import type { AmbientScene, AmbientSceneContext, SceneConfig } from "./types";

/**
 * The original ambient scene (extracted from `EffectsScene` unchanged in
 * behaviour): a rotating/pulsing sigil torus plus a drifting particle
 * halo, both reading their two-colour palette and pace from the active
 * theme instead of hard-coded GLSL constants.
 */
export class SigilScene implements AmbientScene {
  #gl: OGLRenderingContext;
  #root: Transform;
  #sigil: Mesh;
  #sigilProgram: Program;
  #particles: Mesh | null = null;
  #particleProgram: Program | null = null;
  #particleCount = -1;
  #speed: number;

  constructor(ctx: AmbientSceneContext) {
    this.#gl = ctx.gl;
    this.#root = ctx.root;
    this.#speed = ctx.config.speed;

    this.#sigilProgram = new Program(this.#gl, {
      vertex: sigilVertex,
      fragment: sigilFragment,
      uniforms: {
        uTime: { value: 0 },
        uSpeed: { value: ctx.config.speed },
        uPrimary: { value: hexToRgb01(ctx.config.palette.primary) },
        uSecondary: { value: hexToRgb01(ctx.config.palette.secondary) },
      },
    });
    this.#sigil = new Mesh(this.#gl, {
      geometry: new Torus(this.#gl, {
        radius: 1.4,
        tube: 0.12,
        radialSegments: 48,
        tubularSegments: 12,
      }),
      program: this.#sigilProgram,
    });
    this.#sigil.setParent(this.#root);

    this.setParticleCount(ctx.particleCount);
  }

  setParticleCount(count: number): void {
    if (count === this.#particleCount) return;
    this.#particleCount = count;
    if (this.#particles) {
      this.#particles.setParent(null);
      this.#particles = null;
      this.#particleProgram = null;
    }
    if (count <= 0) return;

    const { positions, seeds } = buildRingParticles(count);
    this.#particleProgram = new Program(this.#gl, {
      vertex: particleVertex,
      fragment: particleFragment,
      uniforms: {
        uTime: { value: 0 },
        uSpeed: { value: this.#speed },
        uPrimary: { value: this.#sigilProgram.uniforms.uPrimary.value },
        uSecondary: { value: this.#sigilProgram.uniforms.uSecondary.value },
      },
      transparent: true,
      depthWrite: false,
    });
    this.#particles = new Mesh(this.#gl, {
      geometry: new Geometry(this.#gl, {
        position: { size: 3, data: positions },
        aSeed: { size: 1, data: seeds },
      }),
      program: this.#particleProgram,
      mode: this.#gl.POINTS,
    });
    this.#particles.setParent(this.#root);
  }

  setPalette(config: SceneConfig): void {
    this.#speed = config.speed;
    const primary = hexToRgb01(config.palette.primary);
    const secondary = hexToRgb01(config.palette.secondary);

    this.#sigilProgram.uniforms.uSpeed.value = config.speed;
    this.#sigilProgram.uniforms.uPrimary.value = primary;
    this.#sigilProgram.uniforms.uSecondary.value = secondary;
    if (this.#particleProgram) {
      this.#particleProgram.uniforms.uSpeed.value = config.speed;
      this.#particleProgram.uniforms.uPrimary.value = primary;
      this.#particleProgram.uniforms.uSecondary.value = secondary;
    }
  }

  resize(): void {
    // The sigil/particle geometry doesn't depend on viewport size - the
    // host's shared camera/aspect handles that.
  }

  update(tSec: number, active: boolean): void {
    if (active) {
      this.#sigil.rotation.y = tSec * 0.4 * this.#speed;
      this.#sigil.rotation.x = Math.sin(tSec * 0.3 * this.#speed) * 0.3;
      const pulse = 1 + 0.08 * Math.sin(tSec * 2.2 * this.#speed);
      this.#sigil.scale.set(pulse, pulse, pulse);
      this.#sigilProgram.uniforms.uTime.value = tSec;
      if (this.#particleProgram) this.#particleProgram.uniforms.uTime.value = tSec;
    }
    this.#sigil.visible = active;
    if (this.#particles) this.#particles.visible = active;
  }

  dispose(): void {
    this.#sigil.setParent(null);
    if (this.#particles) this.#particles.setParent(null);
  }
}
