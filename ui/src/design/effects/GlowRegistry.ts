export interface GlowOptions {
  /** CSS colour (hex or rgb) - converted to linear RGB for the shader. */
  color: string;
  /** 0-1 multiplier; scaled by the active theme's `glowIntensity` (0 for high-contrast). */
  intensity?: number;
}

export interface GlowRegion {
  id: string;
  getRect: () => DOMRect | null;
  color: string;
  intensity: number;
}

let nextId = 0;

/**
 * Plain registry of "glow regions" - the `EffectsLayer` scene API from plan
 * step 5 (`effectsLayer.registerGlow(regionRef, options)` /
 * `unregisterGlow(id)`), kept independent of OGL/React so it's trivially
 * unit-testable and so `EffectsScene` can just read `.list()` each frame.
 */
export class GlowRegistry {
  private regions = new Map<string, GlowRegion>();

  register(getRect: () => DOMRect | null, options: GlowOptions): string {
    const id = `glow-${++nextId}`;
    this.regions.set(id, { id, getRect, color: options.color, intensity: options.intensity ?? 1 });
    return id;
  }

  update(id: string, options: Partial<GlowOptions>): void {
    const region = this.regions.get(id);
    if (!region) return;
    if (options.color !== undefined) region.color = options.color;
    if (options.intensity !== undefined) region.intensity = options.intensity;
  }

  unregister(id: string): void {
    this.regions.delete(id);
  }

  list(): GlowRegion[] {
    return [...this.regions.values()];
  }

  get size(): number {
    return this.regions.size;
  }
}
