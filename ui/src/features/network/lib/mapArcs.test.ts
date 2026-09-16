import { describe, expect, it } from "vitest";

import type { MapEndpointRender } from "./endpointAggregation";
import { computeArcData } from "./mapArcs";

const POINTS: MapEndpointRender = {
  kind: "points",
  points: [{ id: "e1", lat: 10, lon: 20, regionKey: "r1", regionLabel: "R1" }],
};

describe("computeArcData", () => {
  it("draws no arcs when no home location is set", () => {
    expect(computeArcData(null, POINTS)).toEqual([]);
  });

  it("draws one arc per point from the home location", () => {
    const arcs = computeArcData({ lat: 1, lon: 2 }, POINTS);
    expect(arcs).toEqual([
      { id: "e1", sourceLat: 1, sourceLon: 2, targetLat: 10, targetLon: 20, label: "R1", count: 1 },
    ]);
  });

  it("draws one arc per cluster, carrying the cluster's member count", () => {
    const clusters: MapEndpointRender = {
      kind: "clusters",
      clusters: [{ regionKey: "r1", regionLabel: "R1", lat: 5, lon: 6, count: 42 }],
    };
    const arcs = computeArcData({ lat: 1, lon: 2 }, clusters);
    expect(arcs).toEqual([
      { id: "r1", sourceLat: 1, sourceLon: 2, targetLat: 5, targetLon: 6, label: "R1", count: 42 },
    ]);
  });

  it("draws no arcs for an empty render regardless of home location", () => {
    expect(computeArcData({ lat: 1, lon: 2 }, { kind: "points", points: [] })).toEqual([]);
  });
});
