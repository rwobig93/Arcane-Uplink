/**
 * GLSL sources for `SigilScene` (adapted from `spikes/webview-render/src/
 * components/EffectsLayer.tsx`, which validated this rotating torus +
 * drifting particle halo against spike 0-2's thresholds - see
 * `temp/research/spike-0-2-results.md`). `uPrimary`/`uSecondary` come from
 * the active theme's `effects.palette` (`tokens/themes.ts`), `uSpeed` from
 * `effects.speed` - previously these two colours and the pace were
 * hard-coded GLSL constants.
 */

export const sigilVertex = /* glsl */ `
  attribute vec3 position;
  attribute vec3 normal;
  uniform mat4 modelViewMatrix;
  uniform mat4 projectionMatrix;
  uniform mat3 normalMatrix;
  varying vec3 vNormal;
  void main() {
    vNormal = normalize(normalMatrix * normal);
    gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0);
  }
`;

export const sigilFragment = /* glsl */ `
  precision highp float;
  uniform float uTime;
  uniform float uSpeed;
  uniform vec3 uPrimary;
  uniform vec3 uSecondary;
  varying vec3 vNormal;
  void main() {
    float fres = pow(1.0 - abs(vNormal.z), 2.0);
    vec3 col = mix(uPrimary, uSecondary, 0.5 + 0.5 * sin(uTime * 0.7 * uSpeed));
    gl_FragColor = vec4(col * (0.4 + 1.6 * fres), 1.0);
  }
`;

export const particleVertex = /* glsl */ `
  attribute vec3 position;
  attribute float aSeed;
  uniform mat4 modelViewMatrix;
  uniform mat4 projectionMatrix;
  uniform float uTime;
  uniform float uSpeed;
  varying float vSeed;
  void main() {
    vSeed = aSeed;
    float angle = uTime * uSpeed * (0.15 + aSeed * 0.25) + aSeed * 6.2831;
    mat2 rot = mat2(cos(angle), -sin(angle), sin(angle), cos(angle));
    vec3 p = position;
    p.xz = rot * p.xz;
    p.y += sin(uTime * uSpeed * 0.6 + aSeed * 10.0) * 0.15;
    vec4 mvPosition = modelViewMatrix * vec4(p, 1.0);
    gl_PointSize = (2.0 + aSeed * 3.0) * (60.0 / -mvPosition.z);
    gl_Position = projectionMatrix * mvPosition;
  }
`;

export const particleFragment = /* glsl */ `
  precision highp float;
  uniform vec3 uPrimary;
  uniform vec3 uSecondary;
  varying float vSeed;
  void main() {
    vec2 uv = gl_PointCoord - 0.5;
    float d = length(uv);
    if (d > 0.5) discard;
    float a = smoothstep(0.5, 0.0, d);
    vec3 col = mix(uPrimary, uSecondary, vSeed);
    gl_FragColor = vec4(col * a, a);
  }
`;
