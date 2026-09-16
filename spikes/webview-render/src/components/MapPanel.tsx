import "maplibre-gl/dist/maplibre-gl.css";
import { Map as MaplibreMap } from "maplibre-gl";
import { MapboxOverlay } from "@deck.gl/mapbox";
import { ArcLayer } from "@deck.gl/layers";
import { useEffect, useRef } from "react";

const ARC_COUNT = 40;
const CENTER: [number, number] = [-0.1, 51.5];

// Deliberately tile-free (single flat background layer): the spike's map
// stress-test is about MapLibre's compositor + deck.gl's WebGL overlay
// render cost, not network tile fetch/decoding, and it keeps the
// measurement run reproducible without a network dependency. See
// temp/research/spike-0-2-results.md for the caveat.
// (typed loosely as `object` - maplibre-gl's `StyleSpecification` type
// isn't part of its public export surface in this version)
const OFFLINE_STYLE = {
  version: 8,
  sources: {},
  layers: [
    {
      id: "bg",
      type: "background",
      paint: { "background-color": "#0a1420" },
    },
  ],
} as const;

function randomArcs() {
  return Array.from({ length: ARC_COUNT }, (_, i) => {
    const a = (i / ARC_COUNT) * Math.PI * 2;
    const r = 2 + Math.random() * 3;
    return {
      source: CENTER,
      target: [CENTER[0] + Math.cos(a) * r, CENTER[1] + Math.sin(a) * r * 0.6] as [number, number],
    };
  });
}

// MapLibre GL JS map + deck.gl ArcLayer overlay (a few dozen animated
// arcs), per spike step 6.
export default function MapPanel() {
  const hostRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!hostRef.current) return;

    const map = new MaplibreMap({
      container: hostRef.current,
      // eslint-disable-next-line @typescript-eslint/no-explicit-any
      style: OFFLINE_STYLE as any,
      center: CENTER,
      zoom: 4,
      attributionControl: false,
    });

    const arcs = randomArcs();
    // Non-interleaved (deck.gl's own overlay canvas) rather than
    // `interleaved: true`: interleaved mode crashed on `getViewport`
    // reading `.height` of an undefined transform against this MapLibre
    // version/minimal-style combo (see temp/research/spike-0-2-results.md
    // caveat). Overlay mode still exercises a second continuously
    // repainting WebGL context composited over the map, which is what the
    // stress test needs.
    const overlay = new MapboxOverlay({
      layers: [
        new ArcLayer({
          id: "spike-arcs",
          data: arcs,
          getSourcePosition: (d: (typeof arcs)[number]) => d.source,
          getTargetPosition: (d: (typeof arcs)[number]) => d.target,
          getSourceColor: [63, 208, 255, 200],
          getTargetColor: [180, 107, 255, 200],
          getWidth: 2,
          // Keeps deck.gl's WebGL context repainting continuously instead
          // of only on camera-change, matching the "everything animating
          // at once" worst case the rest of the page exercises.
          _animate: true,
        }),
      ],
    });
    map.addControl(overlay);

    return () => {
      map.remove();
    };
  }, []);

  return <div className="map-wrap" ref={hostRef} />;
}
