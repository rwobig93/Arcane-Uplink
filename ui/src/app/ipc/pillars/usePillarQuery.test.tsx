import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderHook, waitFor } from "@testing-library/react";
import { emit } from "@tauri-apps/api/event";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { describe, expect, it } from "vitest";

import { EVENT_PILLAR_MODE } from "./PillarClient";
import type { PillarReply, PillarTypes, RouteMode } from "./types";
import { usePillarQuery } from "./usePillarQuery";

type ResourcesReply = PillarReply<PillarTypes["resources"]["response"]>;

const SETTINGS: PillarTypes["resources"]["response"] = {
  Settings: {
    sample_interval_ms: 1000,
    process_interval_ms: 2000,
    top_n_processes: 10,
    gpu_enabled: true,
    smart_enabled: false,
  },
};

function createWrapper() {
  const client = new QueryClient();
  return ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  );
}

function renderSettingsQuery() {
  return renderHook(() => usePillarQuery("resources", { Read: "Settings" }), {
    wrapper: createWrapper(),
  });
}

describe("usePillarQuery", () => {
  it("maps ok replies to data and source", async () => {
    const calls: unknown[] = [];
    mockIPC((cmd, args) => {
      if (cmd !== "pillar_request") return undefined;
      calls.push({ cmd, args });
      return { status: "ok", source: "fallback", data: SETTINGS } satisfies ResourcesReply;
    });
    const { result } = renderSettingsQuery();
    expect(result.current.loading).toBe(true);
    expect(result.current.receivedAtMs).toBeNull();
    await waitFor(() =>
      expect(result.current).toMatchObject({
        loading: false,
        error: null,
        degraded: null,
        data: SETTINGS,
        source: "fallback",
      }),
    );
    // Stamped from TanStack Query's own `dataUpdatedAt` (Decision 4), not a
    // second `Date.now()` call - just needs to be a real, recent timestamp.
    expect(result.current.receivedAtMs).not.toBeNull();
    expect(result.current.receivedAtMs).toBeLessThanOrEqual(Date.now());
    expect(calls).toEqual([
      { cmd: "pillar_request", args: { pillar: "resources", command: { Read: "Settings" } } },
    ]);
  });

  it("maps degraded replies to null data", async () => {
    mockIPC(
      () =>
        ({
          status: "degraded",
          reason: "history is recorded by the agent",
        }) satisfies ResourcesReply,
    );
    const { result } = renderSettingsQuery();
    await waitFor(() =>
      expect(result.current).toMatchObject({
        loading: false,
        error: null,
        degraded: { reason: "history is recorded by the agent" },
        data: null,
        source: null,
      }),
    );
    // No data received means no receive time, same as `data`/`source`.
    expect(result.current.receivedAtMs).toBeNull();
  });

  it("exposes typed bridge errors", async () => {
    mockIPC((cmd) =>
      cmd === "pillar_request"
        ? Promise.reject({ kind: "tierNotAllowed", tier: "Configure", mode: "fallback" })
        : undefined,
    );
    const { result } = renderSettingsQuery();
    await waitFor(() =>
      expect(result.current).toMatchObject({
        loading: false,
        error: { kind: "tierNotAllowed", tier: "Configure", mode: "fallback" },
        data: null,
      }),
    );
  });

  it("refetches when the bridge switches route", async () => {
    let mode: RouteMode = "fallback";
    mockIPC(
      (cmd) =>
        cmd === "pillar_request"
          ? ({ status: "ok", source: mode, data: SETTINGS } satisfies ResourcesReply)
          : undefined,
      { shouldMockEvents: true },
    );
    const { result } = renderSettingsQuery();
    await waitFor(() => expect(result.current.source).toBe("fallback"));
    mode = "agent";
    await waitFor(async () => {
      await emit(EVENT_PILLAR_MODE, "agent");
      expect(result.current.source).toBe("agent");
    });
  });

  it("does not reject unhandled when unmounted after the event plugin internals are torn down", async () => {
    mockIPC((cmd) =>
      cmd === "pillar_request"
        ? ({ status: "ok", source: "fallback", data: SETTINGS } satisfies ResourcesReply)
        : undefined,
    );
    const rejections: unknown[] = [];
    const onRejection = (reason: unknown) => rejections.push(reason);
    process.on("unhandledRejection", onRejection);

    const { result, unmount } = renderSettingsQuery();
    await waitFor(() => expect(result.current.loading).toBe(false));

    // Mirrors the real failure this guards against: `clearMocks()` (test
    // teardown) can strip the mocked event-plugin internals before this
    // hook's `onModeChange` listener is torn down on unmount.
    const internals = (
      window as unknown as { __TAURI_EVENT_PLUGIN_INTERNALS__?: Record<string, unknown> }
    ).__TAURI_EVENT_PLUGIN_INTERNALS__;
    delete internals?.unregisterListener;

    unmount();
    await new Promise((resolve) => setTimeout(resolve, 0));

    process.off("unhandledRejection", onRejection);
    expect(rejections).toEqual([]);
  });

  it("does not request when disabled", async () => {
    const calls: string[] = [];
    mockIPC((cmd) => {
      calls.push(cmd);
    });
    const { result } = renderHook(
      () => usePillarQuery("resources", { Read: "Settings" }, { enabled: false }),
      { wrapper: createWrapper() },
    );
    await waitFor(() => expect(result.current.loading).toBe(false));
    expect(calls).not.toContain("pillar_request");
  });
});
