import {
  Camera,
  Geometry,
  Mesh,
  Post,
  Program,
  RenderTarget,
  Renderer,
  Torus,
  Transform,
} from "ogl";
import type { OGLRenderingContext } from "ogl";

import { hexToRgb01 } from "./colorUtils";
import type { GlowRegistry } from "./GlowRegistry";
import {
  blurFragment,
  brightPassFragment,
  compositeFragment,
  glowQuadFragment,
  glowQuadVertex,
  particleFragment,
  particleVertex,
  sigilFragment,
  sigilVertex,
} from "./shaders";
import type { TierConfig } from "./tier/types";

function buildParticles(count: number): { positions: Float32Array; seeds: Float32Array } {
  const positions = new Float32Array(count * 3);
  const seeds = new Float32Array(count);
  for (let i = 0; i < count; i++) {
    const r = 1.5 + Math.random() * 2.2;
    const theta = Math.random() * Math.PI * 2;
    const y = (Math.random() - 0.5) * 2.5;
    positions[i * 3] = Math.cos(theta) * r;
    positions[i * 3 + 1] = y;
    positions[i * 3 + 2] = Math.sin(theta) * r;
    seeds[i] = Math.random();
  }
  return { positions, seeds };
}

interface GlowMeshEntry {
  geometry: Geometry;
  mesh: Mesh;
}

/**
 * OGL orchestrator for the single shared `EffectsLayer` canvas: rotating
 * sigil + drifting particles (adapted from `spikes/webview-render`'s
 * validated version), a real downscale-blur-upscale bloom pipeline (never
 * stacked CSS `filter: blur()`), and screen-space "glow quads" rendered for
 * every region in a `GlowRegistry` (the `registerGlow` scene API). All
 * three scale with the active `TierConfig` (particle count, bloom
 * downsample/on-off, DPR cap) - see `tier/types.ts`.
 *
 * A plain class (not a component) so lifecycle - creation, resize, tier
 * changes, disposal - is explicit and independent of React's render cycle;
 * `EffectsLayer.tsx` owns exactly one instance.
 */
export class EffectsScene {
  private renderer: Renderer;
  private gl: OGLRenderingContext;
  private camera: Camera;
  private scene = new Transform();
  private glowScene = new Transform();

  private sigil: Mesh;
  private sigilProgram: Program;
  private particles: Mesh | null = null;
  private particleProgram: Program | null = null;
  private particleCount = -1;

  private sceneTarget: RenderTarget | null = null;
  private bloomOutput: RenderTarget | null = null;
  private bloomPost: Post | null = null;
  private finalPost: Post | null = null;

  private glowMeshes = new Map<string, GlowMeshEntry>();
  private width = 1;
  private height = 1;
  private config: TierConfig;

  constructor(canvas: HTMLCanvasElement, initialConfig: TierConfig) {
    this.config = initialConfig;
    this.renderer = new Renderer({
      canvas,
      dpr: Math.min(window.devicePixelRatio || 1, initialConfig.dprCap),
      alpha: true,
      premultipliedAlpha: false,
      antialias: true,
    });
    this.gl = this.renderer.gl;
    this.gl.clearColor(0, 0, 0, 0);

    this.camera = new Camera(this.gl, { fov: 45 });
    this.camera.position.set(0, 0, 6);

    this.sigilProgram = new Program(this.gl, {
      vertex: sigilVertex,
      fragment: sigilFragment,
      uniforms: { uTime: { value: 0 } },
    });
    this.sigil = new Mesh(this.gl, {
      geometry: new Torus(this.gl, {
        radius: 1.4,
        tube: 0.12,
        radialSegments: 48,
        tubularSegments: 12,
      }),
      program: this.sigilProgram,
    });
    this.sigil.setParent(this.scene);

    this.setParticleCount(initialConfig.particleCount);
    // Sizing is intentionally NOT read from `canvas` here - see
    // `EffectsLayer.tsx`'s mount effect, which calls `resize()` immediately
    // after construction using the same viewport-measuring function the
    // window `resize` listener uses. Measuring the canvas itself (e.g.
    // `canvas.clientWidth`) is unsafe: OGL's `Renderer.setSize` pins inline
    // `width`/`height` px styles on the canvas, so a later read of
    // `clientWidth` just echoes back whatever size was last set instead of
    // the real viewport - which pins the canvas at its pre-layout intrinsic
    // 300x150 forever if that's what the first measurement sees.
  }

  /** Applies a new tier's config: DPR cap, particle count, bloom on/off + downsample. */
  setConfig(config: TierConfig): void {
    const dprChanged = config.dprCap !== this.config.dprCap;
    this.config = config;
    this.setParticleCount(config.particleCount);
    if (dprChanged) {
      this.renderer.dpr = Math.min(window.devicePixelRatio || 1, config.dprCap);
      this.renderer.setSize(this.width, this.height);
    }
    this.rebuildTargets();
  }

  resize(width: number, height: number): void {
    this.width = Math.max(1, width);
    this.height = Math.max(1, height);
    this.renderer.setSize(this.width, this.height);
    this.camera.perspective({ aspect: this.width / this.height });
    this.rebuildTargets();
  }

  private setParticleCount(count: number): void {
    if (count === this.particleCount) return;
    this.particleCount = count;
    if (this.particles) {
      this.particles.setParent(null);
      this.particles = null;
      this.particleProgram = null;
    }
    if (count <= 0) return;

    const { positions, seeds } = buildParticles(count);
    this.particleProgram = new Program(this.gl, {
      vertex: particleVertex,
      fragment: particleFragment,
      uniforms: { uTime: { value: 0 } },
      transparent: true,
      depthWrite: false,
    });
    this.particles = new Mesh(this.gl, {
      geometry: new Geometry(this.gl, {
        position: { size: 3, data: positions },
        aSeed: { size: 1, data: seeds },
      }),
      program: this.particleProgram,
      mode: this.gl.POINTS,
    });
    this.particles.setParent(this.scene);
  }

  private rebuildTargets(): void {
    this.sceneTarget = new RenderTarget(this.gl, { width: this.width, height: this.height });

    if (!this.config.bloom.enabled) {
      this.bloomOutput = null;
      this.bloomPost = null;
      this.finalPost = null;
      return;
    }

    const scale = this.config.bloom.downsample;
    const bw = Math.max(1, Math.floor(this.width / scale));
    const bh = Math.max(1, Math.floor(this.height / scale));
    this.bloomOutput = new RenderTarget(this.gl, { width: bw, height: bh });

    this.bloomPost = new Post(this.gl, { width: bw, height: bh });
    this.bloomPost.addPass({ fragment: brightPassFragment });
    this.bloomPost.addPass({
      fragment: blurFragment,
      uniforms: { uDirection: { value: [1 / bw, 0] } },
    });
    this.bloomPost.addPass({
      fragment: blurFragment,
      uniforms: { uDirection: { value: [0, 1 / bh] } },
    });

    this.finalPost = new Post(this.gl, { width: this.width, height: this.height });
    this.finalPost.addPass({
      fragment: compositeFragment,
      uniforms: { tBloom: { value: this.bloomOutput.texture } },
    });
  }

  /** Syncs glow quad meshes to the registry's current regions and repositions them from live DOM rects. */
  private syncGlowMeshes(registry: GlowRegistry, glowIntensity: number): void {
    const regions = registry.list();
    const activeIds = new Set(regions.map((r) => r.id));

    for (const [id, entry] of this.glowMeshes) {
      if (!activeIds.has(id)) {
        entry.mesh.setParent(null);
        this.glowMeshes.delete(id);
      }
    }

    for (const region of regions) {
      const rect = region.getRect();
      if (!rect || rect.width <= 0 || rect.height <= 0) continue;

      let entry = this.glowMeshes.get(region.id);
      if (!entry) {
        const geometry = new Geometry(this.gl, {
          position: { size: 2, data: new Float32Array(8), usage: this.gl.DYNAMIC_DRAW },
          uv: { size: 2, data: new Float32Array([0, 0, 1, 0, 0, 1, 1, 1]) },
          index: { data: new Uint16Array([0, 1, 2, 1, 3, 2]) },
        });
        const program = new Program(this.gl, {
          vertex: glowQuadVertex,
          fragment: glowQuadFragment,
          uniforms: { uColor: { value: [1, 1, 1] }, uIntensity: { value: 0 } },
          transparent: true,
          depthTest: false,
          depthWrite: false,
        });
        const mesh = new Mesh(this.gl, { geometry, program });
        mesh.setParent(this.glowScene);
        entry = { geometry, mesh };
        this.glowMeshes.set(region.id, entry);
      }

      const pad = Math.max(24, Math.min(rect.width, rect.height) * 0.25);
      const left = rect.left - pad;
      const right = rect.right + pad;
      const top = rect.top - pad;
      const bottom = rect.bottom + pad;
      const toNdcX = (x: number) => (x / this.width) * 2 - 1;
      const toNdcY = (y: number) => 1 - (y / this.height) * 2;

      const posAttr = entry.geometry.attributes.position;
      const data = posAttr.data as Float32Array;
      data[0] = toNdcX(left);
      data[1] = toNdcY(bottom);
      data[2] = toNdcX(right);
      data[3] = toNdcY(bottom);
      data[4] = toNdcX(left);
      data[5] = toNdcY(top);
      data[6] = toNdcX(right);
      data[7] = toNdcY(top);
      entry.geometry.updateAttribute(posAttr);

      const [r, g, b] = hexToRgb01(region.color);
      entry.mesh.program.uniforms.uColor.value = [r, g, b];
      entry.mesh.program.uniforms.uIntensity.value = region.intensity * glowIntensity;
    }
  }

  /**
   * Renders one frame. `tSec` is a monotonically increasing seconds
   * timestamp; `active` gates the ambient sigil/particle animation (false
   * while `prefers-reduced-motion` is set - glow regions still render
   * since they reflect real, non-ambient UI state, not decoration).
   */
  render(tSec: number, registry: GlowRegistry, glowIntensity: number, active: boolean): void {
    if (active) {
      this.sigil.rotation.y = tSec * 0.4;
      this.sigil.rotation.x = Math.sin(tSec * 0.3) * 0.3;
      const pulse = 1 + 0.08 * Math.sin(tSec * 2.2);
      this.sigil.scale.set(pulse, pulse, pulse);
      this.sigilProgram.uniforms.uTime.value = tSec;
      if (this.particleProgram) this.particleProgram.uniforms.uTime.value = tSec;
    }
    this.sigil.visible = active;
    if (this.particles) this.particles.visible = active;

    this.syncGlowMeshes(registry, glowIntensity);

    if (!this.sceneTarget) return;

    if (this.config.bloom.enabled && this.bloomPost && this.finalPost && this.bloomOutput) {
      this.renderer.render({ scene: this.scene, camera: this.camera, target: this.sceneTarget });
      // Glow quads composite straight onto the same target so they both feed the bloom pass and show at full res.
      this.renderer.render({
        scene: this.glowScene,
        camera: this.camera,
        target: this.sceneTarget,
        clear: false,
      });
      this.bloomPost.render({ texture: this.sceneTarget.texture, target: this.bloomOutput });
      this.finalPost.render({ texture: this.sceneTarget.texture });
    } else {
      this.renderer.render({ scene: this.scene, camera: this.camera });
      this.renderer.render({ scene: this.glowScene, camera: this.camera, clear: false });
    }
  }

  dispose(): void {
    for (const entry of this.glowMeshes.values()) entry.mesh.setParent(null);
    this.glowMeshes.clear();
    this.sigil.setParent(null);
    if (this.particles) this.particles.setParent(null);
  }
}
