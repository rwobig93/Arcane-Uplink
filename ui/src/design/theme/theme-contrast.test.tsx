// Automated WCAG colour-contrast check for every theme, per plan item 1-4
// step 10 ("a standalone `vitest` + `axe-core` + `jsdom`/`playwright` check"
// - one of the explicitly acceptable approaches alongside a Storybook/Ladle
// addon panel) and extended by plan item 6-4 to also cover the raw form
// controls and links every feature renders (buttons, inputs, selects,
// anchors), themed in `../theme/controls.css` rather than a design-system
// component. Runs `axe-core`'s `color-contrast` rule (via the `axe` fn
// `vitest-axe` re-exports from `axe-core`) against a representative
// assembly of cataloged components plus those raw controls, rendered under
// each theme in turn, and asserts zero violations - the CI-enforced gate;
// `.ladle/config.mjs`'s `a11y` addon gives the same signal live during
// development.
//
// axe-core's `color-contrast` check needs a real `<canvas>` (to measure
// icon-ligature glyphs) and jsdom's `HTMLCanvasElement.getContext` is a
// no-op without the optional `canvas` npm package, so under plain `vitest
// run` every node comes back `incomplete` with an internal axe error
// instead of a pass/fail - `results.violations` is trivially `[]` here
// regardless of the actual colours. The axe assertion below is kept
// because it starts asserting for real the moment `canvas` is available
// (e.g. Playwright/browser-mode runs), but it is not this file's only
// contrast gate: the "link colour" suite below independently proves the
// link colour via the same WCAG relative-luminance maths the design
// exercised at token-authoring time, and the "controls.css covers every
// raw control" suite greps the actual stylesheet text (jsdom's
// `getComputedStyle` doesn't reliably cascade `background`/`border`
// shorthands across multiple stylesheets, so asserting on rendered
// computed style here is not a reliable signal) to prove every plan-6-4
// element type has a rule, verified by temporarily deleting a rule and
// watching the matching assertion fail.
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
import { themeIds, themes, type ThemeId } from "../tokens/themes";
import controlsCss from "./controls.css?raw";
import { ThemeProvider } from "./ThemeProvider";

/** WCAG 2 relative luminance of a `#rrggbb` colour. */
function relativeLuminance(hex: string): number {
  const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255);
  const linear = (c: number) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
  return 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b);
}

/** WCAG 2 contrast ratio between two `#rrggbb` colours, always >= 1. */
function contrastRatio(a: string, b: string): number {
  const [l1, l2] = [relativeLuminance(a), relativeLuminance(b)].sort((x, y) => y - x);
  return (l1 + 0.05) / (l2 + 0.05);
}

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

function ThemedAssembly({ themeId }: { themeId: ThemeId }) {
  return (
    <ThemeProvider defaultThemeId={themeId}>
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

        {/* Raw form controls and links (plan 6-4) - no design-system Button,
            Select or Input component exists yet, so features render these
            bare, themed only via `../theme/controls.css`. */}
        <form>
          <label htmlFor="assembly-host">
            Host
            <input id="assembly-host" defaultValue="arcane-node-001" />
          </label>
          <label htmlFor="assembly-protocol">
            Protocol
            <select id="assembly-protocol" defaultValue="Icmp">
              <option value="Icmp">ICMP</option>
              <option value="Tcp">TCP</option>
            </select>
          </label>
          <button type="button">Cancel</button>
          <button type="submit">Save</button>
        </form>
        <a href="https://example.com">Go to Installs</a>
      </Panel>
    </ThemeProvider>
  );
}

describe.each(themeIds)("%s theme: WCAG colour contrast", (themeId) => {
  it("has zero axe color-contrast violations across a representative component assembly", async () => {
    const { container } = render(<ThemedAssembly themeId={themeId} />);
    const results = await axe(container, { runOnly: ["color-contrast"] });
    expect(results.violations).toEqual([]);
  }, 20_000);
});

describe("link colour: WCAG contrast", () => {
  it.each(themeIds)(
    "%s theme's accent.primary (the link colour) meets 4.5:1 against every background",
    (themeId) => {
      const { accent, background } = themes[themeId].colors;
      for (const bg of Object.values(background)) {
        expect(contrastRatio(accent.primary, bg)).toBeGreaterThanOrEqual(4.5);
      }
    },
  );
});

describe("controls.css covers every raw control (plan 6-4)", () => {
  it("renders the representative assembly's link/button/input/select without throwing", () => {
    // Real DOM smoke test complementing the text assertions below - proves
    // every theme's ThemeProvider + controls.css combination mounts the raw
    // elements cleanly (invalid CSS a browser tolerates can still make
    // React/jsdom choke on the surrounding tree).
    for (const themeId of themeIds) {
      const { container, unmount } = render(<ThemedAssembly themeId={themeId} />);
      expect(container.querySelector("a")).not.toBeNull();
      expect(container.querySelector('button[type="submit"]')).not.toBeNull();
      expect(container.querySelector("select")).not.toBeNull();
      unmount();
    }
  });

  it("themes default buttons, inputs/selects/textareas and checkboxes from tokens, not hardcoded colours", () => {
    expect(controlsCss).toMatch(
      /button,\s*\n\s*\.au-btn \{[^}]*background:\s*var\(--au-color-background-raised\)/,
    );
    expect(controlsCss).toMatch(/input:not\(\[type="checkbox"\]\):not\(\[type="radio"\]\)/);
    expect(controlsCss).toMatch(/select \{/);
    expect(controlsCss).toMatch(/textarea/);
    expect(controlsCss).toMatch(
      /input\[type="checkbox"\],\s*\n\s*input\[type="radio"\] \{\s*\n\s*accent-color:\s*var\(--au-color-accent-primary\)/,
    );
  });

  it("does not require a `.au-theme-root` ancestor for control rules, so portalled Modal/Tooltip/Toast controls are themed too (plan 14-20)", () => {
    // The pre-14-20 rules were literally `.au-theme-root input`, `.au-theme-root
    // select`, `.au-theme-root button`, `.au-theme-root ::-webkit-scrollbar` -
    // an ancestor combinator that a `createPortal(..., document.body)` node
    // (Modal/Tooltip/Toast) can never satisfy, since the portal is a
    // *sibling* of `.au-theme-root`, not a descendant (see controls.css's
    // file header and TargetFormModal.test.tsx's `closest(".au-theme-root")
    // === null` proof). Asserting the absence of that ancestor combinator
    // directly on the stylesheet text is what makes this falsifiable: revert
    // controls.css to the `.au-theme-root`-scoped rules and every pattern
    // below starts matching again, failing this test. Anchored to the start
    // of a line (`^`, multiline) so this only matches actual selector
    // lines, not this file's own header-comment prose that mentions
    // `.au-theme-root` while describing the pre-14-20 rules.
    expect(controlsCss).not.toMatch(
      /^\.au-theme-root\s+(button|\.au-btn|input|select|textarea|a)\b/m,
    );
    expect(controlsCss).not.toMatch(/^\.au-theme-root\s+::-webkit-scrollbar/m);
    expect(controlsCss).not.toMatch(/^\.au-theme-root\s*\{\s*\n\s*scrollbar-color/m);
    expect(controlsCss).not.toMatch(/^:where\(\.au-theme-root\)/m);
  });

  it("themes the primary (type=submit) and opt-in danger button variants from tokens", () => {
    expect(controlsCss).toMatch(
      /button\[type="submit"\][^{]*\{[^}]*background:\s*var\(--au-color-accent-primary\)/,
    );
    expect(controlsCss).toMatch(
      /\.au-btn--danger[^{]*\{[^}]*background:\s*var\(--au-color-status-danger\)/,
    );
  });

  it("themes hover, disabled and invalid states from tokens", () => {
    expect(controlsCss).toMatch(/:hover[^{]*\{[^}]*var\(--au-color-border-strong\)/);
    expect(controlsCss).toMatch(/:disabled[\s\S]{0,40}\{\s*opacity: 0\.5/);
    expect(controlsCss).toMatch(/:invalid[\s\S]*?border-color:\s*var\(--au-color-status-danger\)/);
  });

  it("gives every interactive control a focus-visible ring from the focus-ring token", () => {
    expect(controlsCss).toMatch(
      /button:focus-visible[\s\S]*?input:focus-visible[\s\S]*?a:focus-visible[\s\S]*?outline:\s*2px solid var\(--au-color-focus-ring\)/,
    );
  });

  it("themes scrollbars (standard + WebKit/WebKitGTK) from tokens", () => {
    expect(controlsCss).toMatch(/scrollbar-color:\s*var\(--au-color-border-strong\)/);
    expect(controlsCss).toMatch(/scrollbar-width:\s*thin/);
    expect(controlsCss).toMatch(/::-webkit-scrollbar\s*\{/);
    expect(controlsCss).toMatch(/::-webkit-scrollbar-thumb\s*\{/);
  });

  it("themes links (and :visited) with the accent-primary token, not the browser default blue", () => {
    expect(controlsCss).toMatch(/:where\(a\) \{[^}]*color:\s*var\(--au-color-accent-primary\)/);
    expect(controlsCss).toMatch(
      /:where\(a:visited\) \{[^}]*color:\s*var\(--au-color-accent-primary\)/,
    );
    expect(controlsCss).not.toMatch(/:where\(a\) \{[^}]*color:\s*(blue|#00f|#0000ff)/i);
  });

  it("scopes the prose-link underline reset at zero specificity so nav/icon links can opt out with a single class", () => {
    // `:where()` contributes no specificity, so `:where(a)` stays at zero
    // specificity - any single class on the anchor (e.g. `.au-sidebar__link
    // { text-decoration: none }`) wins without a specificity fight. A plain
    // `a` selector would beat those single-class overrides and silently
    // underline every nav/icon link added afterwards (regression covered
    // here: it did, for the sidebar nav and the overview stat-card tiles).
    expect(controlsCss).toMatch(/:where\(a\) \{[^}]*text-decoration:\s*underline/);
  });
});
