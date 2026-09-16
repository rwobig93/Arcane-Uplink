/**
 * Map endpoint capping/aggregation (plan step 7): "beyond 200 distinct
 * endpoints, cluster or aggregate by ASN/country/region rather than
 * rendering one arc per endpoint, to keep the map responsive."
 *
 * Geolocation (lat/lon) and region grouping (ASN/country) come from the
 * enrichment service (item 2-7); the network pillar's generated
 * `RemoteEndpoint` type does not carry them yet (only `ip`/`port`/`host`/
 * `host_source` - see this item's Outcome notes). This module is therefore
 * generic over a caller-supplied point shape so it's usable and unit
 * testable today, and so `NetworkMap` can start consuming enrichment fields
 * the moment they exist without changing this logic.
 */
export interface MapEndpointPoint {
  /** Stable identity for the endpoint (e.g. `ip:port`). */
  id: string;
  lat: number;
  lon: number;
  /** ASN/country/region key used to merge points once capped; endpoints
   * with no known region group under `"unknown"`. */
  regionKey: string;
  /** Human-readable label for the region (e.g. "AS15169 - US"). */
  regionLabel: string;
}

export interface MapRegionCluster {
  regionKey: string;
  regionLabel: string;
  /** Aggregate position: the mean of the cluster's member coordinates. */
  lat: number;
  lon: number;
  count: number;
}

export type MapEndpointRender =
  | { kind: "points"; points: MapEndpointPoint[] }
  | { kind: "clusters"; clusters: MapRegionCluster[] };

export const MAP_ENDPOINT_CAP = 200;

/**
 * Below the cap, render one arc per endpoint; at/beyond it, aggregate by
 * `regionKey` into one point per region so the map stays responsive
 * regardless of how many distinct endpoints are active.
 */
export function capEndpointsForMap(
  endpoints: MapEndpointPoint[],
  cap: number = MAP_ENDPOINT_CAP,
): MapEndpointRender {
  if (endpoints.length < cap) return { kind: "points", points: endpoints };

  const byRegion = new Map<
    string,
    { label: string; latSum: number; lonSum: number; count: number }
  >();
  for (const point of endpoints) {
    const existing = byRegion.get(point.regionKey);
    if (existing) {
      existing.latSum += point.lat;
      existing.lonSum += point.lon;
      existing.count += 1;
    } else {
      byRegion.set(point.regionKey, {
        label: point.regionLabel,
        latSum: point.lat,
        lonSum: point.lon,
        count: 1,
      });
    }
  }

  const clusters: MapRegionCluster[] = Array.from(byRegion.entries()).map(([regionKey, agg]) => ({
    regionKey,
    regionLabel: agg.label,
    lat: agg.latSum / agg.count,
    lon: agg.lonSum / agg.count,
    count: agg.count,
  }));

  return { kind: "clusters", clusters };
}
