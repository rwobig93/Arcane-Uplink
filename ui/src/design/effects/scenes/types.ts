import type { OGLRenderingContext } from "ogl";
import type { Transform } from "ogl";

/**
 * Ambient background scenes `EffectsScene` (the host) can swap between.
 * `createAmbientScene` falls back to `NoneScene` for any kind without a
 * matching case, so a scene swap never crashes even for an unrecognised
 * value.
 */
export type SceneKind = "sigil" | "hologram" | "runes" | "none";

/** Two accent colours (CSS hex) a scene mixes between for its ambient motion. */
export interface ScenePalette {
  primary: string;
  secondary: string;
}

/** Palette + pace a running `AmbientScene` reads - everything about a theme's scene except which kind it is. */
export interface SceneConfig {
  palette: ScenePalette;
  /** Multiplier on the scene's own animation pace; 1 = the scene's default pace. */
  speed: number;
}

/** The full per-theme effects descriptor stored on `Theme.effects` (`tokens/themes.ts`). */
export interface ThemeEffectsConfig extends SceneConfig {
  scene: SceneKind;
}

/** Everything an `AmbientScene` needs to construct itself once. */
export interface AmbientSceneContext {
  gl: OGLRenderingContext;
  /** Transform every scene mesh is parented under; the host renders this through its bloom pass, so scenes never touch the renderer/bloom pipeline directly. */
  root: Transform;
  particleCount: number;
  config: SceneConfig;
}

/**
 * One ambient background scene (sigil, hologram, ...). `EffectsScene` owns
 * exactly one active instance at a time, swapping it when the theme's
 * `scene` kind changes without recreating the WebGL context/canvas - see
 * `sceneFactory.ts`.
 */
export interface AmbientScene {
  /** Rebuilds particle/point geometry for the tier's particle budget; 0 disables particles entirely. */
  setParticleCount(count: number): void;
  setPalette(config: SceneConfig): void;
  resize(width: number, height: number): void;
  /**
   * Advances time-based uniforms/transforms. `active` is false during
   * `prefers-reduced-motion` or while the document is hidden - scenes must
   * hide (not just freeze) their meshes then, so no static frame is left
   * behind either.
   */
  update(tSec: number, active: boolean): void;
  dispose(): void;
}
