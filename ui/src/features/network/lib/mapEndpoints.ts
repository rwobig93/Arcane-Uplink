import type { generated } from "../../../app/ipc/pillars";
import type { MapEndpointPoint } from "./endpointAggregation";

type FlowStat = generated.network.FlowStat;
type RemoteEndpoint = generated.network.RemoteEndpoint;

/**
 * Region a map point clusters into once past `MAP_ENDPOINT_CAP` (plan step
 * 7: "aggregate by ASN/country/region"). ASN is preferred over country
 * because it is the finer grouping; an endpoint with neither groups under a
 * single explicit "unknown" bucket rather than being dropped.
 */
export function endpointRegion(remote: RemoteEndpoint): { key: string; label: string } {
  const country = remote.geo?.country_code ?? null;
  if (remote.asn) {
    const asn = `AS${remote.asn.number}${remote.asn.org ? ` - ${remote.asn.org}` : ""}`;
    return { key: `asn:${remote.asn.number}`, label: country ? `${asn} (${country})` : asn };
  }
  if (country) return { key: `country:${country}`, label: country };
  return { key: "unknown", label: "Unknown region" };
}

/**
 * Geolocated map points for the live flows (plan step 6), one per distinct
 * `ip:port` endpoint.
 *
 * An endpoint is plotted only when enrichment supplied *both* coordinates.
 * Private/bogon addresses are never looked up, and degraded/fallback mode
 * has no enrichment at all, so those simply do not appear on the map -
 * they are never placed at `0,0`, which is a real position off West Africa
 * and would draw a false arc there.
 */
export function mapEndpointsFromFlows(flows: FlowStat[]): MapEndpointPoint[] {
  const byId = new Map<string, MapEndpointPoint>();

  for (const flow of flows) {
    const { geo } = flow.remote;
    if (!geo || geo.lat === null || geo.lon === null) continue;

    const id = `${flow.remote.ip}:${flow.remote.port}`;
    if (byId.has(id)) continue;

    const region = endpointRegion(flow.remote);
    byId.set(id, {
      id,
      lat: geo.lat,
      lon: geo.lon,
      regionKey: region.key,
      regionLabel: region.label,
    });
  }

  return Array.from(byId.values());
}
