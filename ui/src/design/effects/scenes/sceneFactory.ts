import { HologramScene } from "./HologramScene";
import { NoneScene } from "./NoneScene";
import { RunesScene } from "./RunesScene";
import { SigilScene } from "./SigilScene";
import type { AmbientScene, AmbientSceneContext, SceneKind } from "./types";

/**
 * Creates the `AmbientScene` for a theme's `scene` kind. Any
 * future/unrecognised kind falls back to `NoneScene` rather than throwing -
 * a scene swap must never break rendering, even before that kind has a
 * real implementation.
 */
export function createAmbientScene(kind: SceneKind, ctx: AmbientSceneContext): AmbientScene {
  switch (kind) {
    case "sigil":
      return new SigilScene(ctx);
    case "hologram":
      return new HologramScene(ctx);
    case "runes":
      return new RunesScene(ctx);
    case "none":
    default:
      return new NoneScene();
  }
}
