// Automated WCAG colour-contrast check for the high-contrast theme, per
// plan item 1-4 step 10 ("a standalone `vitest` + `axe-core` +
// `jsdom`/`playwright` check" - one of the explicitly acceptable
// approaches alongside a Storybook/Ladle addon panel). Runs `axe-core`'s
// `color-contrast` rule (via the `axe` fn `vitest-axe` re-exports from
// `axe-core`) against a representative assembly of cataloged components,
// all rendered under the `high-contrast` theme, and asserts zero
// violations - the CI-enforced gate; `.ladle/config.mjs`'s `a11y` addon
// gives the same signal live during development.
import { render } from "@testing-library/react";
import { axe } from "vitest-axe";
import { describe, expect, it } from "vitest";

import { Badge } from "../components/Badge/Badge";
import { DataTable, createDataTableColumnHelper } from "../components/DataTable/DataTable";
import { EmptyState } from "../components/EmptyState/EmptyState";
import { Gauge } from "../components/Gauge/Gauge";
import { Panel } from "../components/Panel/Panel";
import { StatCard } from "../components/StatCard/StatCard";
import { StatusGlyph } from "../components/StatusGlyph/StatusGlyph";
import { Tabs } from "../components/Tabs/Tabs";
import { Toast } from "../components/Toast/Toast";
import { ThemeProvider } from "./ThemeProvider";

interface Row {
  id: string;
  host: string;
  status: string;
}
const columnHelper = createDataTableColumnHelper<Row>();
const columns = [
  columnHelper.accessor("host", { header: "Host" }),
  columnHelper.accessor("status", { header: "Status" }),
];
const rows: Row[] = [
  { id: "1", host: "arcane-node-001", status: "online" },
  { id: "2", host: "arcane-node-002", status: "offline" },
];

function HighContrastAssembly() {
  return (
    <ThemeProvider defaultThemeId="high-contrast">
      <Panel title="Reactor Status">
        <StatCard
          label="CPU Load"
          value="42"
          unit="%"
          status="info"
          trend={{ direction: "up", label: "rising" }}
        />
        <StatCard label="Errors" value="3" status="danger" />
        <Gauge value={72} label="MEM" status="warning" />
        <Badge tone="success">Online</Badge>
        <Badge tone="warning">Degraded</Badge>
        <Badge tone="danger">Offline</Badge>
        <StatusGlyph tone="success" label="Collector active" />
        <Tabs items={[{ id: "a", label: "Overview", content: <p>Detail text.</p> }]} />
        <Toast tone="info" title="Sync complete" message="3 hosts updated." />
        <EmptyState title="No Alerts" description="Everything is quiet." />
        <DataTable data={rows} columns={columns} getRowId={(r) => r.id} height={160} />
      </Panel>
    </ThemeProvider>
  );
}

describe("high-contrast theme: WCAG colour contrast", () => {
  it("has zero axe color-contrast violations across a representative component assembly", async () => {
    const { container } = render(<HighContrastAssembly />);
    const results = await axe(container, { runOnly: ["color-contrast"] });
    expect(results.violations).toEqual([]);
  }, 20_000);
});
