export interface ParticleField {
  positions: Float32Array;
  seeds: Float32Array;
}

/** Scatters `count` points in the sigil's particle halo - a ring/torus-shaped band around the origin. */
export function buildRingParticles(count: number): ParticleField {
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

/** Scatters `count` points through a box volume in front of the camera - the hologram's flickering glyph field. */
export function buildFieldParticles(count: number): ParticleField {
  const positions = new Float32Array(count * 3);
  const seeds = new Float32Array(count);
  for (let i = 0; i < count; i++) {
    positions[i * 3] = (Math.random() - 0.5) * 6;
    positions[i * 3 + 1] = (Math.random() - 0.5) * 3 + 0.3;
    positions[i * 3 + 2] = (Math.random() - 0.5) * 5 - 1;
    seeds[i] = Math.random();
  }
  return { positions, seeds };
}
