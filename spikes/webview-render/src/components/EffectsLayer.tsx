import { useEffect, useRef } from "react";
import { Renderer, Camera, Transform, Program, Mesh, Torus, RenderTarget, Post, Geometry } from "ogl";

const PARTICLE_COUNT = 500;

const sigilVertex = /* glsl */ `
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

const sigilFragment = /* glsl */ `
  precision highp float;
  uniform float uTime;
  varying vec3 vNormal;
  void main() {
    float fres = pow(1.0 - abs(vNormal.z), 2.0);
    vec3 col = mix(vec3(0.1, 0.55, 1.0), vec3(0.7, 0.3, 1.0), 0.5 + 0.5 * sin(uTime * 0.7));
    gl_FragColor = vec4(col * (0.4 + 1.6 * fres), 1.0);
  }
`;

const particleVertex = /* glsl */ `
  attribute vec3 position;
  attribute float aSeed;
  uniform mat4 modelViewMatrix;
  uniform mat4 projectionMatrix;
  uniform float uTime;
  varying float vSeed;
  void main() {
    vSeed = aSeed;
    float angle = uTime * (0.15 + aSeed * 0.25) + aSeed * 6.2831;
    mat2 rot = mat2(cos(angle), -sin(angle), sin(angle), cos(angle));
    vec3 p = position;
    p.xz = rot * p.xz;
    p.y += sin(uTime * 0.6 + aSeed * 10.0) * 0.15;
    vec4 mvPosition = modelViewMatrix * vec4(p, 1.0);
    gl_PointSize = (2.0 + aSeed * 3.0) * (60.0 / -mvPosition.z);
    gl_Position = projectionMatrix * mvPosition;
  }
`;

const particleFragment = /* glsl */ `
  precision highp float;
  varying float vSeed;
  void main() {
    vec2 uv = gl_PointCoord - 0.5;
    float d = length(uv);
    if (d > 0.5) discard;
    float a = smoothstep(0.5, 0.0, d);
    vec3 col = mix(vec3(0.4, 0.8, 1.0), vec3(0.8, 0.5, 1.0), vSeed);
    gl_FragColor = vec4(col * a, a);
  }
`;

const brightPassFragment = /* glsl */ `
  precision highp float;
  uniform sampler2D tMap;
  varying vec2 vUv;
  void main() {
    vec4 c = texture2D(tMap, vUv);
    float b = max(max(c.r, c.g), c.b);
    gl_FragColor = c * smoothstep(0.25, 0.7, b);
  }
`;

const blurFragment = /* glsl */ `
  precision highp float;
  uniform sampler2D tMap;
  uniform vec2 uDirection;
  varying vec2 vUv;
  void main() {
    vec4 sum = vec4(0.0);
    sum += texture2D(tMap, vUv - 4.0 * uDirection) * 0.0162162162;
    sum += texture2D(tMap, vUv - 3.0 * uDirection) * 0.0540540541;
    sum += texture2D(tMap, vUv - 2.0 * uDirection) * 0.1216216216;
    sum += texture2D(tMap, vUv - 1.0 * uDirection) * 0.1945945946;
    sum += texture2D(tMap, vUv) * 0.2270270270;
    sum += texture2D(tMap, vUv + 1.0 * uDirection) * 0.1945945946;
    sum += texture2D(tMap, vUv + 2.0 * uDirection) * 0.1216216216;
    sum += texture2D(tMap, vUv + 3.0 * uDirection) * 0.0540540541;
    sum += texture2D(tMap, vUv + 4.0 * uDirection) * 0.0162162162;
    gl_FragColor = sum;
  }
`;

const compositeFragment = /* glsl */ `
  precision highp float;
  uniform sampler2D tMap;
  uniform sampler2D tBloom;
  varying vec2 vUv;
  void main() {
    vec4 scene = texture2D(tMap, vUv);
    vec4 bloom = texture2D(tBloom, vUv);
    gl_FragColor = vec4(scene.rgb + bloom.rgb * 1.4, max(scene.a, bloom.a));
  }
`;

/**
 * One shared full-window WebGL effects layer (bloom + rotating/pulsing rune
 * sigil + ~500 drifting particles), per spike step 4. Uses a manual
 * downscale -> blur -> upscale bloom pipeline via OGL's `Post` helper
 * instead of stacked CSS `filter: blur()` (a known 15-30fps killer).
 */
export default function EffectsLayer() {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;

    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const renderer = new Renderer({ canvas, dpr, alpha: true, premultipliedAlpha: false, antialias: true });
    const gl = renderer.gl;
    gl.clearColor(0, 0, 0, 0);

    const camera = new Camera(gl, { fov: 45 });
    camera.position.set(0, 0, 6);

    const scene = new Transform();

    const sigilProgram = new Program(gl, {
      vertex: sigilVertex,
      fragment: sigilFragment,
      uniforms: { uTime: { value: 0 } },
      transparent: false,
    });
    const sigil = new Mesh(gl, { geometry: new Torus(gl, { radius: 1.4, tube: 0.12, radialSegments: 48, tubularSegments: 12 }), program: sigilProgram });
    sigil.setParent(scene);

    const positions = new Float32Array(PARTICLE_COUNT * 3);
    const seeds = new Float32Array(PARTICLE_COUNT);
    for (let i = 0; i < PARTICLE_COUNT; i++) {
      const r = 1.5 + Math.random() * 2.2;
      const theta = Math.random() * Math.PI * 2;
      const y = (Math.random() - 0.5) * 2.5;
      positions[i * 3] = Math.cos(theta) * r;
      positions[i * 3 + 1] = y;
      positions[i * 3 + 2] = Math.sin(theta) * r;
      seeds[i] = Math.random();
    }
    const particleGeometry = new Geometry(gl, {
      position: { size: 3, data: positions },
      aSeed: { size: 1, data: seeds },
    });
    const particleProgram = new Program(gl, {
      vertex: particleVertex,
      fragment: particleFragment,
      uniforms: { uTime: { value: 0 } },
      transparent: true,
      depthWrite: false,
    });
    const particles = new Mesh(gl, { geometry: particleGeometry, program: particleProgram, mode: gl.POINTS });
    particles.setParent(scene);

    let sceneTarget = new RenderTarget(gl, { width: canvas.clientWidth, height: canvas.clientHeight });
    const bloomScale = 4;
    let bloomWidth = Math.max(1, Math.floor(canvas.clientWidth / bloomScale));
    let bloomHeight = Math.max(1, Math.floor(canvas.clientHeight / bloomScale));
    let bloomOutput = new RenderTarget(gl, { width: bloomWidth, height: bloomHeight });

    let bloomPost = new Post(gl, { width: bloomWidth, height: bloomHeight });
    bloomPost.addPass({ fragment: brightPassFragment });
    bloomPost.addPass({ fragment: blurFragment, uniforms: { uDirection: { value: [1 / bloomWidth, 0] } } });
    bloomPost.addPass({ fragment: blurFragment, uniforms: { uDirection: { value: [0, 1 / bloomHeight] } } });

    let finalPost = new Post(gl, { width: canvas.clientWidth, height: canvas.clientHeight });
    finalPost.addPass({ fragment: compositeFragment, uniforms: { tBloom: { value: bloomOutput.texture } } });

    const resize = () => {
      const w = canvas.clientWidth || window.innerWidth;
      const h = canvas.clientHeight || window.innerHeight;
      renderer.setSize(w, h);
      camera.perspective({ aspect: w / h });
      sceneTarget = new RenderTarget(gl, { width: w, height: h });
      bloomWidth = Math.max(1, Math.floor(w / bloomScale));
      bloomHeight = Math.max(1, Math.floor(h / bloomScale));
      bloomOutput = new RenderTarget(gl, { width: bloomWidth, height: bloomHeight });
      bloomPost = new Post(gl, { width: bloomWidth, height: bloomHeight });
      bloomPost.addPass({ fragment: brightPassFragment });
      bloomPost.addPass({ fragment: blurFragment, uniforms: { uDirection: { value: [1 / bloomWidth, 0] } } });
      bloomPost.addPass({ fragment: blurFragment, uniforms: { uDirection: { value: [0, 1 / bloomHeight] } } });
      finalPost = new Post(gl, { width: w, height: h });
      finalPost.addPass({ fragment: compositeFragment, uniforms: { tBloom: { value: bloomOutput.texture } } });
    };
    window.addEventListener("resize", resize);

    let raf = 0;
    const start = performance.now();
    const loop = () => {
      const t = (performance.now() - start) / 1000;
      sigil.rotation.y = t * 0.4;
      sigil.rotation.x = Math.sin(t * 0.3) * 0.3;
      const pulse = 1 + 0.08 * Math.sin(t * 2.2);
      sigil.scale.set(pulse, pulse, pulse);
      sigilProgram.uniforms.uTime.value = t;
      particleProgram.uniforms.uTime.value = t;

      renderer.render({ scene, camera, target: sceneTarget });
      bloomPost.render({ texture: sceneTarget.texture, target: bloomOutput });
      finalPost.render({ texture: sceneTarget.texture });

      raf = requestAnimationFrame(loop);
    };
    resize();
    raf = requestAnimationFrame(loop);

    return () => {
      cancelAnimationFrame(raf);
      window.removeEventListener("resize", resize);
    };
  }, []);

  return <canvas className="effects-canvas" ref={canvasRef} />;
}
