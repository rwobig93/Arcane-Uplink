import type { MapEndpointRender } from "./endpointAggregation";
import type { HomeLocation } from "../store/homeLocationStore";

export interface ArcDatum {
  id: string;
  sourceLat: number;
  sourceLon: number;
  targetLat: number;
  targetLon: number;
  label: string;
  count: number;
}

/**
 * Arc source/target pairs for deck.gl's `ArcLayer`, from the home location
 * to each rendered point/cluster. Per the plan's "Home location" decision:
 * "Without a home location the map draws endpoints without arcs" - this
 * returns `[]` whenever `home` is `null`, which is the single source of
 * truth `NetworkMap` reads from, so that requirement is verified by a plain
 * unit test (see `mapArcs.test.ts`) without needing to mount MapLibre/WebGL
 * in jsdom.
 */
export function computeArcData(home: HomeLocation | null, render: MapEndpointRender): ArcDatum[] {
  if (!home) return [];

  if (render.kind === "points") {
    return render.points.map((point) => ({
      id: point.id,
      sourceLat: home.lat,
      sourceLon: home.lon,
      targetLat: point.lat,
      targetLon: point.lon,
      label: point.regionLabel,
      count: 1,
    }));
  }

  return render.clusters.map((cluster) => ({
    id: cluster.regionKey,
    sourceLat: home.lat,
    sourceLon: home.lon,
    targetLat: cluster.lat,
    targetLon: cluster.lon,
    label: cluster.regionLabel,
    count: cluster.count,
  }));
}
