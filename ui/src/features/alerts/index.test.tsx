import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";

import type { generated } from "../../app/ipc/pillars";
import { ThemeProvider } from "../../design";
import AlertsPage from "./index";

// jsdom never performs real layout, so `DataTable`'s `@tanstack/react-virtual`
// viewport measurement (`element.offsetHeight`/`offsetWidth`, per
// `@tanstack/virtual-core`'s `getRect`) always reports zero, which makes the
// virtualizer compute an empty visible range - no `<tr>`s, regardless of
// `data`. This stub (scoped to this test file only, not the read-only design
// system) gives the virtualizer a believable viewport so row content/actions
// are actually present in the DOM to assert against.
beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, "offsetHeight", {
    configurable: true,
    get: () => 1000,
  });
  Object.defineProperty(HTMLElement.prototype, "offsetWidth", {
    configurable: true,
    get: () => 1000,
  });
});

type Command = generated.alerts.Command;
type AlertRecord = generated.alerts.AlertRecord;
type ChannelView = generated.alerts.ChannelView;
type Rule = generated.alerts.Rule;
type QuietHours = generated.alerts.QuietHours;

interface Store {
  rules: Rule[];
  channels: ChannelView[];
  quietHours: QuietHours;
  alerts: AlertRecord[];
  testChannelOutcome: "ok" | "fail";
}

function makeStore(overrides: Partial<Store> = {}): Store {
  return {
    rules: [],
    channels: [
      {
        config: { id: "chan-1", name: "My webhook", enabled: true, kind: "Webhook" },
        secret_set: true,
      },
    ],
    quietHours: { enabled: false, start_minute_of_day: 0, end_minute_of_day: 0 },
    alerts: [
      {
        id: 1,
        rule_id: "rule-1",
        severity: "Warning",
        state: "Firing",
        fired_unix_ms: Date.parse("2026-09-15T10:00:00Z"),
        resolved_unix_ms: null,
        context: { summary: "CPU high", dedup_key: "cpu", details: {} },
        notifications_suppressed: false,
        acknowledged_at_unix_ms: null,
        acknowledged_by: null,
        snoozed_until_unix_ms: null,
      },
    ],
    testChannelOutcome: "ok",
    ...overrides,
  };
}

function ok<T>(data: T) {
  return { status: "ok", source: "agent", data };
}

/** Mocks the Tauri bridge's `pillar_request` command against an in-memory
 * store, mirroring the real agent's alerts pillar closely enough to drive
 * the page end to end (plan's "mocked `pillarClient`" test requirement). */
function mockAlertsBridge(store: Store, { degraded = false }: { degraded?: boolean } = {}) {
  mockIPC((cmd, rawArgs) => {
    if (cmd !== "pillar_request") return undefined;
    const args = rawArgs as { pillar: string; command: Command };
    if (args.pillar !== "alerts")
      return { status: "degraded", reason: "not requested in this test" };
    if (degraded) return { status: "degraded", reason: "no agent connected" };

    const command = args.command;
    if ("Read" in command) {
      const read = command.Read;
      if (read === "Rules") return ok({ Rules: store.rules });
      if (read === "Channels") return ok({ Channels: store.channels });
      if (read === "QuietHours") return ok({ QuietHours: store.quietHours });
      if (typeof read === "object" && "Alerts" in read) {
        const state = read.Alerts.state;
        const filtered = state ? store.alerts.filter((a) => a.state === state) : store.alerts;
        return ok({ Alerts: filtered });
      }
      if (typeof read === "object" && "ActionsLog" in read) return ok({ ActionsLog: [] });
    }
    if ("Configure" in command) {
      const cfg = command.Configure;
      if ("AcknowledgeAlert" in cfg) {
        const alert = store.alerts.find((a) => a.id === cfg.AcknowledgeAlert.alert_id);
        if (alert) {
          alert.acknowledged_at_unix_ms = Date.now();
          alert.acknowledged_by = "test-user";
        }
        return ok("Ack");
      }
      if ("SnoozeAlert" in cfg) {
        const alert = store.alerts.find((a) => a.id === cfg.SnoozeAlert.alert_id);
        if (alert) alert.snoozed_until_unix_ms = cfg.SnoozeAlert.until_unix_ms;
        return ok("Ack");
      }
      if ("UnsnoozeAlert" in cfg) {
        const alert = store.alerts.find((a) => a.id === cfg.UnsnoozeAlert.alert_id);
        if (alert) alert.snoozed_until_unix_ms = null;
        return ok("Ack");
      }
      if ("TestChannel" in cfg) {
        if (store.testChannelOutcome === "ok") return ok("Ack");
        throw { kind: "rejected", code: "NotifierFailed", message: "delivery failed" };
      }
    }
    return ok("Ack");
  });
}

function renderAlertsPage() {
  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<AlertsPage />, { wrapper: Wrapper });
}

afterEach(() => {
  clearMocks();
});

describe("AlertsPage - degraded state", () => {
  it("shows the degraded reason when the agent is not connected (alerts is agent-only)", async () => {
    mockAlertsBridge(makeStore(), { degraded: true });
    renderAlertsPage();
    expect(await screen.findByText("Alerts unavailable")).toBeInTheDocument();
    expect(await screen.findByText("no agent connected")).toBeInTheDocument();
  });
});

describe("AlertsPage - ack/snooze", () => {
  it("acknowledges an active alert and reflects the acknowledged-by state after refetch", async () => {
    const store = makeStore();
    mockAlertsBridge(store);
    renderAlertsPage();

    expect(await screen.findByText("CPU high")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Acknowledge" }));

    await waitFor(() => expect(screen.getByText(/test-user @/)).toBeInTheDocument());
    expect(screen.getByRole("button", { name: "Acknowledged" })).toBeDisabled();
  });

  it("snoozes an active alert and shows Unsnooze with the resulting snoozed-until time", async () => {
    const store = makeStore();
    mockAlertsBridge(store);
    renderAlertsPage();

    expect(await screen.findByText("CPU high")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Snooze" }));

    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Unsnooze" })).toBeInTheDocument(),
    );
    expect(store.alerts[0].snoozed_until_unix_ms).not.toBeNull();
    expect(store.alerts[0].snoozed_until_unix_ms).toBeGreaterThan(Date.now());

    fireEvent.click(screen.getByRole("button", { name: "Unsnooze" }));
    await waitFor(() => expect(store.alerts[0].snoozed_until_unix_ms).toBeNull());
  });
});

describe("AlertsPage - test-channel action", () => {
  async function openChannelEditor() {
    fireEvent.click(await screen.findByRole("tab", { name: "Channels" }));
    fireEvent.click(await screen.findByRole("button", { name: "Edit" }));
  }

  it("shows a success result when the test-send command succeeds", async () => {
    mockAlertsBridge(makeStore({ testChannelOutcome: "ok" }));
    renderAlertsPage();
    await openChannelEditor();

    fireEvent.click(screen.getByRole("button", { name: "Send test" }));
    expect(await screen.findByText("Test sent.")).toBeInTheDocument();
  });

  it("shows the failure reason inline when the test-send command fails, without echoing any secret", async () => {
    mockAlertsBridge(makeStore({ testChannelOutcome: "fail" }));
    renderAlertsPage();
    await openChannelEditor();

    fireEvent.click(screen.getByRole("button", { name: "Send test" }));
    expect(await screen.findByText("delivery failed")).toBeInTheDocument();
    expect(screen.queryByText("Test sent.")).not.toBeInTheDocument();
  });
});
