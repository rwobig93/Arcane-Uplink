import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderHook, waitFor } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { useSeededSparkline, type UseSeededSparklineOptions } from "./useSeededSparkline";
import type { SparklinePoint } from "./useSparklineBuffer";

type SeriesPoint = generated.query.SeriesPoint;

const CPU_SERIES_KEY: generated.resources.SeriesKey = { metric: "CpuTotalPct", instance: null };

function historyReply(points: SeriesPoint[]) {
  return {
    status: "ok",
    source: "agent",
    data: { History: { key: CPU_SERIES_KEY, points } },
  };
}

function renderSeeded(options: UseSeededSparklineOptions, initialPoint: SparklinePoint | null) {
  const client = new QueryClient();
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  );
  return renderHook(
    ({ point }: { point: SparklinePoint | null }) => useSeededSparkline(point, options),
    { wrapper, initialProps: { point: initialPoint } },
  );
}

describe("useSeededSparkline", () => {
  it("shows the seeded data before the first live tick", async () => {
    mockIPC((cmd) =>
      cmd === "pillar_request"
        ? historyReply([
            { ts_unix_ms: 1_000, value: 10 },
            { ts_unix_ms: 2_000, value: 20 },
          ])
        : undefined,
    );

    const { result } = renderSeeded({ seriesKey: CPU_SERIES_KEY }, null);
    expect(result.current).toEqual([]); // no live tick has happened yet

    await waitFor(() =>
      expect(result.current).toEqual([
        { ts: 1_000, value: 10 },
        { ts: 2_000, value: 20 },
      ]),
    );
  });

  it("merges live data into the seeded buffer without duplicating a timestamp", async () => {
    mockIPC((cmd) =>
      cmd === "pillar_request"
        ? historyReply([
            { ts_unix_ms: 1_000, value: 10 },
            { ts_unix_ms: 2_000, value: 20 },
          ])
        : undefined,
    );

    const { result, rerender } = renderSeeded({ seriesKey: CPU_SERIES_KEY }, null);
    await waitFor(() => expect(result.current).toHaveLength(2));

    // Collides with the seeded point's timestamp - the live reading replaces it in place.
    rerender({ point: { ts: 2_000, value: 99 } });

    expect(result.current).toEqual([
      { ts: 1_000, value: 10 },
      { ts: 2_000, value: 99 },
    ]);
  });

  it("evicts seeded points that fall outside the fixed 5-minute window", async () => {
    mockIPC((cmd) =>
      cmd === "pillar_request"
        ? historyReply([
            { ts_unix_ms: 0, value: 1 }, // more than 5 minutes before the other point
            { ts_unix_ms: 4_800_000, value: 2 },
          ])
        : undefined,
    );

    const { result } = renderSeeded({ seriesKey: CPU_SERIES_KEY }, null);
    await waitFor(() => expect(result.current).toEqual([{ ts: 4_800_000, value: 2 }]));
  });

  it("runs live-only when there is no matching series to seed from", () => {
    const calls: unknown[] = [];
    mockIPC((cmd, args) => {
      if (cmd !== "pillar_request") return undefined;
      calls.push(args);
      return undefined;
    });

    const { result, rerender } = renderSeeded({ seriesKey: null }, null);
    rerender({ point: { ts: 1_000, value: 42 } });

    expect(result.current).toEqual([{ ts: 1_000, value: 42 }]);
    expect(calls).toEqual([]); // history was never queried
  });

  it("runs live-only when history is degraded", async () => {
    mockIPC((cmd) =>
      cmd === "pillar_request" ? { status: "degraded", reason: "NO_HISTORY" } : undefined,
    );

    const { result, rerender } = renderSeeded({ seriesKey: CPU_SERIES_KEY }, null);
    await waitFor(() => expect(result.current).toEqual([]));

    rerender({ point: { ts: 1_000, value: 42 } });
    expect(result.current).toEqual([{ ts: 1_000, value: 42 }]);
  });
});
