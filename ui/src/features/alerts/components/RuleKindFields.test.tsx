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

const KNOWN_SERIES: SeriesDescriptor[] = [
  { key: { metric: "CpuTotalPct", instance: null }, unit: "percent" },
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

/** The series `Combobox`'s own listbox - scoped separately from the
 * Comparison `<select>`'s native `<option>`s, which also carry the ARIA
 * role "option" and would otherwise make `getByRole("option")` ambiguous. */
function seriesListbox() {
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
      expect(within(seriesListbox()).getByRole("option")).toHaveTextContent("CPU total");
    });
  });

  it("accepts a custom value with no match and warns, without blocking it", async () => {
    mockResourcesSeries(KNOWN_SERIES);
    const { onCommit } = renderControlledMetricThresholdFields();
    const input = screen.getByRole("combobox", { name: "Metric series" });

    // Wait for the series list to actually resolve before typing, so the
    // warning reflects a real "not found" verdict rather than "unknown yet".
    fireEvent.keyDown(input, { key: "ArrowDown" });
    await waitFor(() => expect(within(seriesListbox()).getByRole("option")).toBeInTheDocument());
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
    await waitFor(() => expect(within(seriesListbox()).getByRole("option")).toBeInTheDocument());
    fireEvent.click(within(seriesListbox()).getByRole("option"));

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
