import type { AmbientScene } from "./types";

/**
 * No-op ambient scene - used for themes whose `effects.scene` is `none`
 * (high-contrast: bloom/blur softening would undermine an
 * accessibility-focused theme) and as the fallback for scene kinds not yet
 * implemented (`runes`, before a later item adds a real one). Never
 * touches the WebGL context, so swapping into/out of it is always safe.
 */
export class NoneScene implements AmbientScene {
  setParticleCount(): void {}
  setPalette(): void {}
  resize(): void {}
  update(): void {}
  dispose(): void {}
}
