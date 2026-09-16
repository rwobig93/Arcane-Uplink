import type { FeatureCollection, Geometry } from "geojson";
import { feature } from "topojson-client";
// `world-atlas`'s Admin-0 countries topology at 1:110m scale (public domain
// Natural Earth data, ISC-licensed package) - bundled so the map never
// fetches external tiles/styles (plan step 6: "no external tile API key and
// no licence-incompatible assets").
import worldAtlas110m from "world-atlas/countries-110m.json";
import type { Topology } from "topojson-specification";

let cached: FeatureCollection<Geometry> | null = null;

/**
 * Offline low-detail country-outline basemap, converted from TopoJSON to
 * GeoJSON once and memoised (the conversion is pure and the source data
 * never changes at runtime).
 */
export function countryOutlinesGeoJson(): FeatureCollection<Geometry> {
  if (!cached) {
    const topology = worldAtlas110m as unknown as Topology;
    cached = feature(
      topology,
      topology.objects.countries,
    ) as unknown as FeatureCollection<Geometry>;
  }
  return cached;
}
