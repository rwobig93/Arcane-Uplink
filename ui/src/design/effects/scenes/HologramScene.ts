import { Geometry, Mesh, Plane, Program, type Transform } from "ogl";
import type { OGLRenderingContext } from "ogl";

import { hexToRgb01 } from "../colorUtils";
import { buildFieldParticles } from "./particleField";
import {
  glyphFragment,
  glyphVertex,
  gridFragment,
  gridVertex,
  scanlineFragment,
  scanlineVertex,
} from "./hologramShaders";
import type { AmbientScene, AmbientSceneContext, SceneConfig } from "./types";

/**
 * The Hologram theme's ambient scene: a faint perspective grid floor with a
 * slow depth sweep, a full-screen scanline overlay, and a field of
 * flickering glyph particles - all reading `uPrimary`/`uSecondary`/`uSpeed`
 * from the theme's `effects` palette (see `hologramShaders.ts`).
 */
export class HologramScene implements AmbientScene {
  #gl: OGLRenderingContext;
  #root: Transform;
  #speed: number;

  #grid: Mesh;
  #gridProgram: Program;
  #scanlines: Mesh;
  #scanlineProgram: Program;

  #glyphs: Mesh | null = null;
  #glyphProgram: Program | null = null;
  #particleCount = -1;

  constructor(ctx: AmbientSceneContext) {
    this.#gl = ctx.gl;
    this.#root = ctx.root;
    this.#speed = ctx.config.speed;

    const primary = hexToRgb01(ctx.config.palette.primary);
    const secondary = hexToRgb01(ctx.config.palette.secondary);

    this.#gridProgram = new Program(this.#gl, {
      vertex: gridVertex,
      fragment: gridFragment,
      uniforms: {
        uTime: { value: 0 },
        uSpeed: { value: ctx.config.speed },
        uPrimary: { value: primary },
        uSecondary: { value: secondary },
      },
      transparent: true,
      depthWrite: false,
    });
    this.#grid = new Mesh(this.#gl, {
      geometry: new Plane(this.#gl, { width: 10, height: 8, widthSegments: 1, heightSegments: 1 }),
      program: this.#gridProgram,
    });
    this.#grid.rotation.x = -Math.PI / 2;
    this.#grid.position.set(0, -1.4, -1.5);
    this.#grid.setParent(this.#root);

    this.#scanlineProgram = new Program(this.#gl, {
      vertex: scanlineVertex,
      fragment: scanlineFragment,
      uniforms: {
        uTime: { value: 0 },
        uSpeed: { value: ctx.config.speed },
        uPrimary: { value: primary },
      },
      transparent: true,
      depthTest: false,
      depthWrite: false,
    });
    this.#scanlines = new Mesh(this.#gl, {
      geometry: new Geometry(this.#gl, {
        position: { size: 2, data: new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]) },
        uv: { size: 2, data: new Float32Array([0, 0, 1, 0, 0, 1, 1, 1]) },
        index: { data: new Uint16Array([0, 1, 2, 1, 3, 2]) },
      }),
      program: this.#scanlineProgram,
    });
    this.#scanlines.setParent(this.#root);

    this.setParticleCount(ctx.particleCount);
  }

  setParticleCount(count: number): void {
    if (count === this.#particleCount) return;
    this.#particleCount = count;
    if (this.#glyphs) {
      this.#glyphs.setParent(null);
      this.#glyphs = null;
      this.#glyphProgram = null;
    }
    if (count <= 0) return;

    const { positions, seeds } = buildFieldParticles(count);
    this.#glyphProgram = new Program(this.#gl, {
      vertex: glyphVertex,
      fragment: glyphFragment,
      uniforms: {
        uTime: { value: 0 },
        uSpeed: { value: this.#speed },
        uPrimary: { value: this.#gridProgram.uniforms.uPrimary.value },
        uSecondary: { value: this.#gridProgram.uniforms.uSecondary.value },
      },
      transparent: true,
      depthWrite: false,
    });
    this.#glyphs = new Mesh(this.#gl, {
      geometry: new Geometry(this.#gl, {
        position: { size: 3, data: positions },
        aSeed: { size: 1, data: seeds },
      }),
      program: this.#glyphProgram,
      mode: this.#gl.POINTS,
    });
    this.#glyphs.setParent(this.#root);
  }

  setPalette(config: SceneConfig): void {
    this.#speed = config.speed;
    const primary = hexToRgb01(config.palette.primary);
    const secondary = hexToRgb01(config.palette.secondary);

    this.#gridProgram.uniforms.uSpeed.value = config.speed;
    this.#gridProgram.uniforms.uPrimary.value = primary;
    this.#gridProgram.uniforms.uSecondary.value = secondary;

    this.#scanlineProgram.uniforms.uSpeed.value = config.speed;
    this.#scanlineProgram.uniforms.uPrimary.value = primary;

    if (this.#glyphProgram) {
      this.#glyphProgram.uniforms.uSpeed.value = config.speed;
      this.#glyphProgram.uniforms.uPrimary.value = primary;
      this.#glyphProgram.uniforms.uSecondary.value = secondary;
    }
  }

  resize(): void {
    // The grid/scanline/glyph geometry doesn't depend on viewport size -
    // the scanline quad is already NDC-space and the host's shared camera
    // handles the grid's perspective.
  }

  update(tSec: number, active: boolean): void {
    if (active) {
      this.#gridProgram.uniforms.uTime.value = tSec;
      this.#scanlineProgram.uniforms.uTime.value = tSec;
      if (this.#glyphProgram) this.#glyphProgram.uniforms.uTime.value = tSec;
    }
    this.#grid.visible = active;
    this.#scanlines.visible = active;
    if (this.#glyphs) this.#glyphs.visible = active;
  }

  dispose(): void {
    this.#grid.setParent(null);
    this.#scanlines.setParent(null);
    if (this.#glyphs) this.#glyphs.setParent(null);
  }
}
