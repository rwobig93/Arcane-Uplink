import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { defaultRuleKind, type RuleKind } from "../lib/ruleKinds";
import type { RuleValidationErrors } from "../lib/ruleValidation";
import { RuleKindFields } from "./RuleKindFields";

type SeriesDescriptor = generated.resources.SeriesDescriptor;
type TargetStatus = generated.reachability.TargetStatus;
type AppTraffic = generated.network.AppTraffic;

const KNOWN_SERIES: SeriesDescriptor[] = [
  { key: { metric: "CpuTotalPct", instance: null }, unit: "percent" },
];

const KNOWN_TARGETS: TargetStatus[] = [
  {
    target: {
      id: "target-1",
      name: "Primary DNS",
      host: "1.1.1.1",
      protocol: "Icmp",
      family: "Any",
      strategy: "Classic",
      ping_interval_secs: 30,
      trace_interval_secs: 300,
      ping_count: 4,
      timeout_ms: 2000,
      max_hops: 30,
      thresholds: { consecutive_failures: 3, latency_ms: null, loss_pct: null },
      enabled: true,
      check: null,
    },
    state: "Up",
    consecutive_failures: 0,
    last_run: null,
  },
];

const KNOWN_APPS: AppTraffic[] = [
  {
    app: {
      app_identity_id: "app-1",
      display_name: "Firefox",
      exe_path: "C:\\Program Files\\Firefox\\firefox.exe",
      pid: 1234,
      services: [],
      systemd_unit: null,
    },
    tx_bps: 0,
    rx_bps: 0,
    bytes_sent: 0,
    bytes_recv: 0,
    active_flows: 1,
  },
];

const NO_ERRORS: RuleValidationErrors = {};

/** Mocks the `resources` pillar's `ListSeries` read command only - every
 * other pillar/command degrades, which is fine here since `RuleKindFields`
 * only ever calls this one. */
function mockResourcesSeries(series: SeriesDescriptor[]) {
  mockIPC((cmd, rawArgs) => {
    if (cmd !== "pillar_request") return undefined;
    const args = rawArgs as { pillar: string; command: unknown };
    if (args.pillar !== "resources") return { status: "degraded", reason: "not mocked" };
    return { status: "ok", source: "agent", data: { Series: series } };
  });
}

/** Mocks the `reachability` pillar's `Targets` read command and the
 * `network` pillar's `Live` read command - every other pillar/command
 * degrades. */
function mockReachabilityAndNetwork(targets: TargetStatus[], apps: AppTraffic[]) {
  mockIPC((cmd, rawArgs) => {
    if (cmd !== "pillar_request") return undefined;
    const args = rawArgs as { pillar: string; command: unknown };
    if (args.pillar === "reachability") {
      return { status: "ok", source: "agent", data: { Targets: targets } };
    }
    if (args.pillar === "network") {
      const live: generated.network.LiveView = {
        ts_unix_ms: 0,
        window_ms: 5000,
        apps,
        flows: [],
        capabilities: {
          mode: "Full",
          byte_counts_available: true,
          all_processes_visible: true,
          dns_names_available: true,
          service_attribution_available: true,
          events_lost: 0,
          degraded_reason: null,
        },
      };
      return { status: "ok", source: "agent", data: { Live: live } };
    }
    return { status: "degraded", reason: "not mocked" };
  });
}

function withQueryClient(children: ReactNode) {
  const client = new QueryClient();
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

function renderMetricThresholdFields() {
  const onChange = vi.fn();
  const kind = defaultRuleKind("MetricThreshold");
  const utils = render(
    withQueryClient(<RuleKindFields kind={kind} onChange={onChange} errors={NO_ERRORS} />),
  );
  return { ...utils, onChange };
}

/** A real controlled parent, mirroring how `RuleEditor` actually drives
 * `RuleKindFields` - needed for the two tests below where the series
 * combobox's own committed value has to round-trip back into `kind` so the
 * "not currently reporting" check (which reads the `kind` prop, not the
 * `Combobox`'s internal display text) has something real to evaluate. */
function ControlledMetricThresholdFields({ onCommit }: { onCommit: (kind: RuleKind) => void }) {
  const [kind, setKind] = useState<RuleKind>(() => defaultRuleKind("MetricThreshold"));
  return (
    <RuleKindFields
      kind={kind}
      errors={NO_ERRORS}
      onChange={(next) => {
        onCommit(next);
        setKind(next);
      }}
    />
  );
}

function renderControlledMetricThresholdFields() {
  const onCommit = vi.fn();
  const utils = render(withQueryClient(<ControlledMetricThresholdFields onCommit={onCommit} />));
  return { ...utils, onCommit };
}

/** A real controlled parent for a given starting `RuleKindTag`, mirroring
 * `ControlledMetricThresholdFields` - needed wherever a combobox/select's own
 * committed value has to round-trip back into `kind` for a "not currently
 * present"/round-trip assertion to have something real to evaluate. */
function ControlledRuleKindFields({
  tag,
  onCommit,
}: {
  tag: "Reachability" | "NetworkActivity" | "InstallChange";
  onCommit: (kind: RuleKind) => void;
}) {
  const [kind, setKind] = useState<RuleKind>(() => defaultRuleKind(tag));
  return (
    <RuleKindFields
      kind={kind}
      errors={NO_ERRORS}
      onChange={(next) => {
        onCommit(next);
        setKind(next);
      }}
    />
  );
}

function renderControlledRuleKindFields(tag: "Reachability" | "NetworkActivity" | "InstallChange") {
  const onCommit = vi.fn();
  const utils = render(withQueryClient(<ControlledRuleKindFields tag={tag} onCommit={onCommit} />));
  return { ...utils, onCommit };
}

/** The currently-open `Combobox`'s own portal-rendered listbox - scoped
 * separately from any native `<select>`'s `<option>`s on the same screen,
 * which also carry the ARIA role "option". Only one `Combobox` is ever open
 * at a time in these tests. */
function openListbox() {
  return screen.getByRole("listbox");
}

afterEach(() => {
  clearMocks();
});

describe("RuleKindFields - metric series combobox", () => {
  it("offers series options sourced from the resources pillar's series list", async () => {
    mockResourcesSeries(KNOWN_SERIES);
    renderMetricThresholdFields();

    const input = screen.getByRole("combobox", { name: "Metric series" });
    fireEvent.keyDown(input, { key: "ArrowDown" });

    await waitFor(() => {
      expect(within(openListbox()).getByRole("option")).toHaveTextContent("CPU total");
    });
  });

  it("accepts a custom value with no match and warns, without blocking it", async () => {
    mockResourcesSeries(KNOWN_SERIES);
    const { onCommit } = renderControlledMetricThresholdFields();
    const input = screen.getByRole("combobox", { name: "Metric series" });

    // Wait for the series list to actually resolve before typing, so the
    // warning reflects a real "not found" verdict rather than "unknown yet".
    fireEvent.keyDown(input, { key: "ArrowDown" });
    await waitFor(() => expect(within(openListbox()).getByRole("option")).toBeInTheDocument());
    fireEvent.keyDown(input, { key: "Escape" });

    fireEvent.change(input, { target: { value: "resources.gpu.not_sampled_yet" } });
    fireEvent.blur(input);

    expect(onCommit).toHaveBeenCalledWith({
      MetricThreshold: expect.objectContaining({ series: "resources.gpu.not_sampled_yet" }),
    });
    expect(
      await screen.findByText(/resources\.gpu\.not_sampled_yet.*is not currently reporting/),
    ).toBeInTheDocument();
  });

  it("shows no warning once a listed option is actually selected", async () => {
    mockResourcesSeries(KNOWN_SERIES);
    const { onCommit } = renderControlledMetricThresholdFields();
    const input = screen.getByRole("combobox", { name: "Metric series" });

    fireEvent.keyDown(input, { key: "ArrowDown" });
    await waitFor(() => expect(within(openListbox()).getByRole("option")).toBeInTheDocument());
    fireEvent.click(within(openListbox()).getByRole("option"));

    expect(onCommit).toHaveBeenCalledWith({
      MetricThreshold: expect.objectContaining({ series: "resources.cpu.total_pct" }),
    });
    expect(screen.queryByText(/is not currently reporting/)).not.toBeInTheDocument();
  });

  it("fixes the misleading placeholder to a real pillar-prefixed series name", () => {
    mockResourcesSeries(KNOWN_SERIES);
    renderMetricThresholdFields();
    expect(screen.getByPlaceholderText("e.g. resources.cpu.total_pct")).toBeInTheDocument();
  });
});

describe("RuleKindFields - MetricThreshold field help", () => {
  it.each([["Metric series"], ["Comparison"], ["Threshold"], ["Hysteresis"], ["For (seconds)"]])(
    "exposes a help affordance for %s",
    (label) => {
      mockResourcesSeries(KNOWN_SERIES);
      renderMetricThresholdFields();
      expect(screen.getByRole("button", { name: `${label} help` })).toBeInTheDocument();
    },
  );
});

describe("RuleKindFields - Reachability target combobox (20-15)", () => {
  it("offers target options sourced from the reachability pillar's target list", async () => {
    mockReachabilityAndNetwork(KNOWN_TARGETS, []);
    render(
      withQueryClient(
        <RuleKindFields
          kind={defaultRuleKind("Reachability")}
          onChange={vi.fn()}
          errors={NO_ERRORS}
        />,
      ),
    );

    const input = screen.getByRole("combobox", { name: "Target" });
    fireEvent.keyDown(input, { key: "ArrowDown" });

    await waitFor(() => {
      expect(within(openListbox()).getByText("Primary DNS")).toBeInTheDocument();
    });
    expect(within(openListbox()).getByText("Any target")).toBeInTheDocument();
  });

  it("stores the selected target's id, not its display name", async () => {
    mockReachabilityAndNetwork(KNOWN_TARGETS, []);
    const { onCommit } = renderControlledRuleKindFields("Reachability");
    const input = screen.getByRole("combobox", { name: "Target" });

    fireEvent.keyDown(input, { key: "ArrowDown" });
    await waitFor(() => expect(within(openListbox()).getByText("Primary DNS")).toBeInTheDocument());
    fireEvent.click(within(openListbox()).getByText("Primary DNS"));

    expect(onCommit).toHaveBeenCalledWith({
      Reachability: expect.objectContaining({ target_id: "target-1" }),
    });
  });

  it("round-trips a stored target id no longer in the target list, with a hint", async () => {
    mockReachabilityAndNetwork(KNOWN_TARGETS, []);
    const kind: RuleKind = { Reachability: { target_id: "deleted-target", kinds: [] } };
    render(withQueryClient(<RuleKindFields kind={kind} onChange={vi.fn()} errors={NO_ERRORS} />));

    expect(screen.getByRole("combobox", { name: "Target" })).toHaveValue("deleted-target");
    expect(
      await screen.findByText(/deleted-target.*is not currently configured/),
    ).toBeInTheDocument();
  });
});

describe("RuleKindFields - NetworkActivity app combobox (20-15)", () => {
  it("offers app options sourced from the network pillar's live view", async () => {
    mockReachabilityAndNetwork([], KNOWN_APPS);
    render(
      withQueryClient(
        <RuleKindFields
          kind={defaultRuleKind("NetworkActivity")}
          onChange={vi.fn()}
          errors={NO_ERRORS}
        />,
      ),
    );

    const input = screen.getByRole("combobox", { name: "App" });
    fireEvent.keyDown(input, { key: "ArrowDown" });

    await waitFor(() => {
      expect(within(openListbox()).getByText("Firefox")).toBeInTheDocument();
    });
    expect(
      within(openListbox()).getByText("C:\\Program Files\\Firefox\\firefox.exe"),
    ).toBeInTheDocument();
    expect(within(openListbox()).getByText("Any app")).toBeInTheDocument();
  });

  it("stores the selected app's identity id, not its display name", async () => {
    mockReachabilityAndNetwork([], KNOWN_APPS);
    const { onCommit } = renderControlledRuleKindFields("NetworkActivity");
    const input = screen.getByRole("combobox", { name: "App" });

    fireEvent.keyDown(input, { key: "ArrowDown" });
    await waitFor(() => expect(within(openListbox()).getByText("Firefox")).toBeInTheDocument());
    fireEvent.click(within(openListbox()).getByText("Firefox"));

    expect(onCommit).toHaveBeenCalledWith({
      NetworkActivity: expect.objectContaining({ app_identity_id: "app-1" }),
    });
  });

  it("round-trips a stored app id no longer reporting, with a hint", async () => {
    mockReachabilityAndNetwork([], KNOWN_APPS);
    const kind: RuleKind = {
      NetworkActivity: { app_identity_id: "gone-app", kinds: [], exclude: [] },
    };
    render(withQueryClient(<RuleKindFields kind={kind} onChange={vi.fn()} errors={NO_ERRORS} />));

    expect(screen.getByRole("combobox", { name: "App" })).toHaveValue("gone-app");
    expect(await screen.findByText(/gone-app.*is not currently reporting/)).toBeInTheDocument();
  });
});

describe("RuleKindFields - InstallChange source select (20-15)", () => {
  it("offers 'Any source' plus every named PackageSourceKind", () => {
    mockReachabilityAndNetwork([], []);
    render(
      withQueryClient(
        <RuleKindFields
          kind={defaultRuleKind("InstallChange")}
          onChange={vi.fn()}
          errors={NO_ERRORS}
        />,
      ),
    );

    const select = screen.getByLabelText(/Source/) as HTMLSelectElement;
    const optionValues = Array.from(select.options).map((o) => o.value);
    expect(optionValues).toEqual(
      expect.arrayContaining(["", "Winget", "Dpkg", "Flatpak", "WindowsRegistry"]),
    );
  });

  it("stores the selected named source", () => {
    mockReachabilityAndNetwork([], []);
    const { onCommit } = renderControlledRuleKindFields("InstallChange");

    fireEvent.change(screen.getByLabelText(/Source/), { target: { value: "Winget" } });

    expect(onCommit).toHaveBeenCalledWith({
      InstallChange: expect.objectContaining({ source: "Winget" }),
    });
  });

  it("round-trips a stored Other-variant source that has no fixed option", () => {
    mockReachabilityAndNetwork([], []);
    const kind: RuleKind = {
      InstallChange: { kinds: [], source: { Other: "CustomStore" }, exclude: [] },
    };
    render(withQueryClient(<RuleKindFields kind={kind} onChange={vi.fn()} errors={NO_ERRORS} />));

    expect(screen.getByLabelText(/Source/)).toHaveValue("Other:CustomStore");
  });
});

describe("RuleKindFields - exclusions (20-16)", () => {
  it("offers Name/Path fields for a NetworkActivity rule", () => {
    mockReachabilityAndNetwork([], []);
    render(
      withQueryClient(
        <RuleKindFields
          kind={{
            NetworkActivity: {
              app_identity_id: null,
              kinds: [],
              exclude: [{ field: "Name", pattern: "" }],
            },
          }}
          onChange={vi.fn()}
          errors={NO_ERRORS}
        />,
      ),
    );

    const select = screen.getByLabelText("Exclusion field") as HTMLSelectElement;
    const optionValues = Array.from(select.options).map((o) => o.value);
    expect(optionValues).toEqual(["Name", "Path"]);
  });

  it("offers Name/Publisher fields for an InstallChange rule", () => {
    mockReachabilityAndNetwork([], []);
    render(
      withQueryClient(
        <RuleKindFields
          kind={{
            InstallChange: {
              kinds: [],
              source: null,
              exclude: [{ field: "Name", pattern: "" }],
            },
          }}
          onChange={vi.fn()}
          errors={NO_ERRORS}
        />,
      ),
    );

    const select = screen.getByLabelText("Exclusion field") as HTMLSelectElement;
    const optionValues = Array.from(select.options).map((o) => o.value);
    expect(optionValues).toEqual(["Name", "Publisher"]);
  });

  it("adds and removes exclusion rows", () => {
    mockReachabilityAndNetwork([], []);
    const { onCommit } = renderControlledRuleKindFields("NetworkActivity");

    fireEvent.click(screen.getByRole("button", { name: "Add exclusion" }));
    expect(onCommit).toHaveBeenLastCalledWith({
      NetworkActivity: expect.objectContaining({
        exclude: [{ field: "Name", pattern: "" }],
      }),
    });

    fireEvent.change(screen.getByLabelText("Exclusion pattern"), {
      target: { value: "chrome" },
    });
    expect(onCommit).toHaveBeenLastCalledWith({
      NetworkActivity: expect.objectContaining({
        exclude: [{ field: "Name", pattern: "chrome" }],
      }),
    });

    fireEvent.click(screen.getByRole("button", { name: "Remove" }));
    expect(onCommit).toHaveBeenLastCalledWith({
      NetworkActivity: expect.objectContaining({ exclude: [] }),
    });
  });

  it("shows an error for an invalid regular expression pattern, without blocking entry", () => {
    mockReachabilityAndNetwork([], []);
    const kind: RuleKind = {
      NetworkActivity: {
        app_identity_id: null,
        kinds: [],
        exclude: [{ field: "Name", pattern: "(unterminated" }],
      },
    };
    render(withQueryClient(<RuleKindFields kind={kind} onChange={vi.fn()} errors={NO_ERRORS} />));

    expect(
      screen.getByText(/"\(unterminated" is not a valid regular expression/),
    ).toBeInTheDocument();
  });
});
