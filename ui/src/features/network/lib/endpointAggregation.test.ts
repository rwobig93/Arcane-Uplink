import { describe, expect, it } from "vitest";

import { MAP_ENDPOINT_CAP, capEndpointsForMap, type MapEndpointPoint } from "./endpointAggregation";

function syntheticEndpoints(count: number, regions: number): MapEndpointPoint[] {
  return Array.from({ length: count }, (_, i) => {
    const region = i % regions;
    return {
      id: `endpoint-${i}`,
      lat: region * 10,
      lon: region * 10,
      regionKey: `region-${region}`,
      regionLabel: `Region ${region}`,
    };
  });
}

describe("capEndpointsForMap", () => {
  it("renders one point per endpoint below the cap", () => {
    const endpoints = syntheticEndpoints(150, 5);
    const result = capEndpointsForMap(endpoints);
    expect(result).toEqual({ kind: "points", points: endpoints });
  });

  it("aggregates into region clusters at/beyond the cap", () => {
    const endpoints = syntheticEndpoints(500, 5);
    const result = capEndpointsForMap(endpoints);
    expect(result.kind).toBe("clusters");
    if (result.kind !== "clusters") throw new Error("expected clusters");
    expect(result.clusters).toHaveLength(5);
    expect(result.clusters.reduce((sum, c) => sum + c.count, 0)).toBe(500);
  });

  it("averages a cluster's coordinates from its members", () => {
    const endpoints: MapEndpointPoint[] = [
      { id: "a", lat: 0, lon: 0, regionKey: "r", regionLabel: "R" },
      { id: "b", lat: 10, lon: 10, regionKey: "r", regionLabel: "R" },
    ];
    const result = capEndpointsForMap(endpoints, 1);
    expect(result).toEqual({
      kind: "clusters",
      clusters: [{ regionKey: "r", regionLabel: "R", lat: 5, lon: 5, count: 2 }],
    });
  });

  it("uses MAP_ENDPOINT_CAP (200) as the default threshold", () => {
    const belowCap = syntheticEndpoints(MAP_ENDPOINT_CAP - 1, 3);
    expect(capEndpointsForMap(belowCap).kind).toBe("points");

    const atCap = syntheticEndpoints(MAP_ENDPOINT_CAP, 3);
    expect(capEndpointsForMap(atCap).kind).toBe("clusters");
  });
});
