import { ArcLayer } from "@deck.gl/layers";
import { MapLibreOverlay } from "@deck.gl/maplibre";
import { Map as MapLibreMap, type ErrorEvent as MapLibreErrorEvent } from "maplibre-gl";
import "maplibre-gl/dist/maplibre-gl.css";
import { useEffect, useRef, useState } from "react";

import { EmptyState, useEffectsTier, useTheme } from "../../../design";
import { useHomeLocationStore } from "../store/homeLocationStore";
import { capEndpointsForMap, type MapEndpointPoint } from "../lib/endpointAggregation";
import { computeArcData } from "../lib/mapArcs";
import { countryOutlinesGeoJson } from "./basemap";
import { MapSupport } from "./mapSupport";
import "./networkMap.css";

// MapLibre v6 will not start its worker unless the bundler hands over the
// worker URL (see `mapSupport.ts`); without this the map paints its
// background layer, reports no error at all, and looks like a black box.
// Module scope so it runs once, before any `new MapLibreMap()` below.
MapSupport.configureWorker();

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
  // Set instead of a black box (plan 6-2) when WebGL2 is unavailable or
  // MapLibre's constructor/runtime throws - see `mapSupport.ts` for why
  // this can happen even though the app's other WebGL effects work. The
  // WebGL2 check itself runs as a lazy initial-state computation (not in
  // the mount effect below, which only ever runs when the container is
  // rendered - i.e. once this is already `null`) so it's never a
  // synchronous `setState` inside an effect body.
  const [mapError, setMapError] = useState<string | null>(() =>
    MapSupport.hasWebgl2() ? null : MapSupport.webgl2UnsupportedReason(),
  );

  // Centralised dev-console diagnostic (plan step 3): fires once per
  // distinct failure, from whichever source set `mapError` (the WebGL2
  // check above, the constructor's `catch`, or the runtime `error` event
  // below), instead of scattering `logDiagnostic` calls through each path.
  useEffect(() => {
    if (mapError) MapSupport.logDiagnostic(mapError);
  }, [mapError]);

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;

    let map: MapLibreMap;
    try {
      map = new MapLibreMap({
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
    } catch (error) {
      // Deferred a tick (not a synchronous `setState` in the effect body)
      // per `react-hooks/set-state-in-effect` - same as the subscription-style
      // `map.on("error", ...)` handler below, just for a failure that's
      // already known by the time the constructor returns.
      queueMicrotask(() => setMapError(MapSupport.describeError(error)));
      return;
    }
    mapRef.current = map;

    map.on("error", (e: MapLibreErrorEvent) => {
      setMapError(MapSupport.describeError(e.error));
    });

    // A map that never finishes loading is the failure this component used
    // to render as a featureless black rectangle: MapLibre fired `load`,
    // kept `mapError` at `null`, and painted only the background layer
    // because its worker was never served (see `mapSupport.ts`). `idle`
    // means "everything the style asked for is loaded and drawn", so
    // anything that leaves the map short of that now surfaces a reason
    // through the same `EmptyState` as every other map failure.
    let disposed = false;
    const loadTimeout = window.setTimeout(() => {
      void MapSupport.describeLoadFailure().then((reason) => {
        if (!disposed) setMapError(reason);
      });
    }, MapSupport.LOAD_TIMEOUT_MS);
    map.on("idle", () => {
      window.clearTimeout(loadTimeout);
    });

    map.on("load", () => {
      // MapLibre's `Evented` dispatcher swallows a throw out of a listener:
      // no `error` event, no unhandled rejection, just a half-built map. So
      // route it into `mapError` explicitly rather than letting it vanish.
      try {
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
      } catch (error) {
        window.clearTimeout(loadTimeout);
        setMapError(MapSupport.describeError(error));
      }
    });

    // The container is 0px high on some mounts (e.g. still inside a layout
    // pass, or a parent transitioning from `display: none`), which leaves
    // MapLibre's internal canvas at 0x0 and the map visibly blank with no
    // error at all. `map.resize()` re-reads the container's current size,
    // so re-running it on every observed size change - not just once - keeps
    // the map correctly sized through later layout changes too.
    const resizeObserver = new ResizeObserver(() => {
      map.resize();
    });
    resizeObserver.observe(container);

    return () => {
      disposed = true;
      window.clearTimeout(loadTimeout);
      resizeObserver.disconnect();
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

  if (mapError) {
    return <EmptyState title="Map unavailable" description={mapError} />;
  }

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
