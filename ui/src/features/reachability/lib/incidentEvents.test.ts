import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import {
  blamedHopOf,
  eventKindOf,
  eventRecordKey,
  latestBlamedHop,
  latestPathChange,
  liveIncidentRecord,
  mergeEventRecords,
} from "./incidentEvents";

type ReachabilityEvent = generated.reachability.ReachabilityEvent;
type ReachabilityEventRecord = generated.reachability.ReachabilityEventRecord;

function record(event: ReachabilityEvent, summary = "summary"): ReachabilityEventRecord {
  return { event, summary };
}

const endpointDown = (ts: number, targetId = "t1"): ReachabilityEvent => ({
  EndpointDown: {
    target_id: targetId,
    consecutive_failures: 3,
    blamed_hop: { ttl: 5, address: "10.0.0.5", enrichment: null },
    ts_unix_ms: ts,
  },
});

const endpointRecovered = (ts: number, targetId = "t1"): ReachabilityEvent => ({
  EndpointRecovered: { target_id: targetId, down_for_ms: 1000, ts_unix_ms: ts },
});

describe("eventKindOf", () => {
  it("returns the payload-free discriminant for every event kind", () => {
    expect(eventKindOf(endpointDown(1))).toBe("EndpointDown");
    expect(eventKindOf(endpointRecovered(1))).toBe("EndpointRecovered");
  });
});

describe("eventRecordKey / mergeEventRecords", () => {
  it("dedupes identical records from history and a later fetch by kind/target/timestamp", () => {
    const history = [record(endpointDown(1000))];
    const refetched = [record(endpointDown(1000)), record(endpointRecovered(2000))];
    const merged = mergeEventRecords(history, refetched);
    expect(merged).toHaveLength(2);
    expect(new Set(merged.map(eventRecordKey)).size).toBe(2);
  });

  it("sorts merged records newest first", () => {
    const merged = mergeEventRecords(
      [record(endpointDown(1000))],
      [record(endpointRecovered(3000))],
    );
    expect(merged.map((r) => eventKindOf(r.event))).toEqual(["EndpointRecovered", "EndpointDown"]);
  });

  it("does not drop a history record absent from a newer, narrower fetch", () => {
    const merged = mergeEventRecords([record(endpointDown(1000))], []);
    expect(merged).toHaveLength(1);
  });
});

describe("liveIncidentRecord", () => {
  it("returns the summarised record streamed by the Events topic", () => {
    const incident = record(endpointDown(1000), "t1 unreachable; loss begins at hop 5");
    expect(liveIncidentRecord({ Incident: incident })).toEqual(incident);
  });

  it("returns null for the legacy summary-less payload, so the caller refetches instead", () => {
    expect(liveIncidentRecord({ Reachability: endpointDown(1000) })).toBeNull();
  });
});

describe("blamedHopOf / latestBlamedHop", () => {
  it("extracts the blamed hop from EndpointDown", () => {
    expect(blamedHopOf(endpointDown(1))).toEqual({ ttl: 5, address: "10.0.0.5", enrichment: null });
  });

  it("returns null for an event that names no hop", () => {
    expect(blamedHopOf(endpointRecovered(1))).toBeNull();
  });

  it("picks the most recent blamed hop for the given target, ignoring other targets", () => {
    const records = [
      record(endpointDown(2000, "t1")),
      record({
        HopFailure: {
          target_id: "t1",
          hop: { ttl: 9, address: "10.0.0.9", enrichment: null },
          consecutive_failures: 4,
          ts_unix_ms: 1000,
        },
      }),
      record(endpointDown(5000, "t2")),
    ];
    expect(latestBlamedHop(records, "t1")).toEqual({
      ttl: 5,
      address: "10.0.0.5",
      enrichment: null,
    });
    expect(latestBlamedHop(records, "t3")).toBeNull();
  });
});

describe("latestPathChange", () => {
  it("returns the most recent PathChanged payload for a target", () => {
    const change: ReachabilityEvent = {
      PathChanged: { target_id: "t1", baseline: ["a"], observed: ["b"], ts_unix_ms: 1000 },
    };
    expect(latestPathChange([record(change)], "t1")).toEqual(change.PathChanged);
  });

  it("returns null when no PathChanged event exists for the target", () => {
    expect(latestPathChange([record(endpointDown(1))], "t1")).toBeNull();
  });
});
