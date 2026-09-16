import { ArcLayer } from "@deck.gl/layers";
import { MapLibreOverlay } from "@deck.gl/maplibre";
import { Map as MapLibreMap } from "maplibre-gl";
import "maplibre-gl/dist/maplibre-gl.css";
import { useEffect, useRef } from "react";

import { useEffectsTier, useTheme } from "../../../design";
import { useHomeLocationStore } from "../store/homeLocationStore";
import { capEndpointsForMap, type MapEndpointPoint } from "../lib/endpointAggregation";
import { computeArcData } from "../lib/mapArcs";
import { countryOutlinesGeoJson } from "./basemap";
import "./networkMap.css";

export interface NetworkMapProps {
  /** Geolocated active/recent endpoints, from `mapEndpointsFromFlows` -
   * only endpoints whose enrichment supplied both coordinates. */
  endpoints: MapEndpointPoint[];
}

const COUNTRIES_SOURCE_ID = "au-network-countries";

/**
 * World map of active connections (plan step 6): MapLibre GL JS with a
 * bundled offline country-outline basemap (no external tile/style URL - see
 * `basemap.ts`) and a deck.gl `ArcLayer` drawing one arc per endpoint (or
 * per region cluster beyond `MAP_ENDPOINT_CAP`, plan step 7) from the
 * configured home location. deck.gl is mounted via `@deck.gl/maplibre`'s
 * `MapLibreOverlay` in interleaved mode, which renders into MapLibre's own
 * WebGL2 context rather than creating a separate canvas (plan caveat: keep
 * the app to the shared `EffectsLayer` context plus this one, never a
 * third). Without a home location, `computeArcData` returns `[]` and no
 * arcs are drawn - only the base map and (if present) endpoint points.
 */
export function NetworkMap({ endpoints }: NetworkMapProps) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const mapRef = useRef<MapLibreMap | null>(null);
  const overlayRef = useRef<MapLibreOverlay | null>(null);
  const homeLocation = useHomeLocationStore((s) => s.homeLocation);
  const { config } = useEffectsTier();
  const { theme } = useTheme();

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;

    const map = new MapLibreMap({
      container,
      style: {
        version: 8,
        sources: {},
        layers: [
          {
            id: "background",
            type: "background",
            paint: { "background-color": theme.colors.background.base },
          },
        ],
      },
      center: [0, 20],
      zoom: 1,
      pixelRatio: Math.min(window.devicePixelRatio || 1, config.dprCap),
      attributionControl: false,
    });
    mapRef.current = map;

    map.on("load", () => {
      map.addSource(COUNTRIES_SOURCE_ID, { type: "geojson", data: countryOutlinesGeoJson() });
      map.addLayer({
        id: `${COUNTRIES_SOURCE_ID}-fill`,
        type: "fill",
        source: COUNTRIES_SOURCE_ID,
        paint: { "fill-color": theme.colors.background.panel, "fill-opacity": 0.6 },
      });
      map.addLayer({
        id: `${COUNTRIES_SOURCE_ID}-line`,
        type: "line",
        source: COUNTRIES_SOURCE_ID,
        paint: { "line-color": theme.colors.border.default, "line-width": 0.5 },
      });

      const overlay = new MapLibreOverlay({ interleaved: true, layers: [] });
      map.addControl(overlay);
      overlayRef.current = overlay;
    });

    return () => {
      overlayRef.current = null;
      map.remove();
      mapRef.current = null;
    };
    // Map/overlay are created once; theme/tier/data updates are pushed via
    // the effects below rather than recreating the WebGL context.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    mapRef.current?.setPixelRatio(Math.min(window.devicePixelRatio || 1, config.dprCap));
  }, [config.dprCap]);

  useEffect(() => {
    const overlay = overlayRef.current;
    if (!overlay) return;

    if (config.mapOverlay === "hidden") {
      overlay.setProps({ layers: [] });
      return;
    }

    const render = capEndpointsForMap(endpoints);
    const arcs = computeArcData(homeLocation, render);
    const widthScale = config.mapOverlay === "reduced" ? 1 : 2;

    overlay.setProps({
      layers: [
        new ArcLayer({
          id: "au-network-arcs",
          data: arcs,
          getSourcePosition: (d) => [d.sourceLon, d.sourceLat],
          getTargetPosition: (d) => [d.targetLon, d.targetLat],
          getSourceColor: [...hexToRgb(theme.colors.accent.secondary), 180],
          getTargetColor: [...hexToRgb(theme.colors.accent.primary), 180],
          getWidth: (d) => Math.min(8, 1 + Math.log2(d.count + 1)) * widthScale,
        }),
      ],
    });
  }, [
    endpoints,
    homeLocation,
    config.mapOverlay,
    theme.colors.accent.primary,
    theme.colors.accent.secondary,
  ]);

  return (
    <div
      ref={containerRef}
      className="au-network-map"
      role="img"
      aria-label="Network endpoint map"
    />
  );
}

function hexToRgb(hex: string): [number, number, number] {
  const match = /^#?([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(hex);
  if (!match) return [255, 255, 255];
  return [parseInt(match[1], 16), parseInt(match[2], 16), parseInt(match[3], 16)];
}
