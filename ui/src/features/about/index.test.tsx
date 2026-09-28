import { render, screen, waitFor } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../design";
import { DBIP_ATTRIBUTION_TEXT, DBIP_ATTRIBUTION_URL } from "./attribution";
import AboutPage from "./index";
import {
  DOCUMENTATION_URL,
  LICENSE_URL,
  SOURCE_CODE_URL,
  THIRD_PARTY_NOTICES_URL,
} from "./links";

/**
 * Mocks the `plugin:app` commands `useAppInfo` calls
 * (`@tauri-apps/api/app`'s `getName`/`getVersion`), overriding the global
 * default handler from `ui/src/test/setup.ts` (which doesn't know about
 * them) for just this file - same approach as
 * `ui/src/features/reachability/index.test.tsx`'s pillar bridge mock.
 */
function mockAppInfoBridge(overrides: { name?: string; version?: string } = {}) {
  mockIPC((cmd) => {
    if (cmd === "plugin:app|name") return overrides.name ?? "Arcane Uplink";
    if (cmd === "plugin:app|version") return overrides.version ?? "0.1.0";
    return undefined;
  });
}

describe("AboutPage", () => {
  it("renders the app name and version once the Tauri app bridge resolves", async () => {
    mockAppInfoBridge({ name: "Arcane Uplink", version: "1.2.3" });
    render(
      <ThemeProvider>
        <AboutPage />
      </ThemeProvider>,
    );

    expect(screen.getByRole("heading", { name: "About" })).toBeInTheDocument();
    await waitFor(() => expect(screen.getByText("Arcane Uplink")).toBeInTheDocument());
    expect(screen.getByText("1.2.3")).toBeInTheDocument();
  });

  it("shows a loading state instead of a fabricated value before the app bridge resolves", () => {
    mockAppInfoBridge();
    render(
      <ThemeProvider>
        <AboutPage />
      </ThemeProvider>,
    );

    expect(screen.getAllByText("Loading...").length).toBeGreaterThan(0);
    expect(screen.queryByText("0")).not.toBeInTheDocument();
  });

  it("links the MIT licence to the repository's LICENSE file", async () => {
    mockAppInfoBridge();
    render(
      <ThemeProvider>
        <AboutPage />
      </ThemeProvider>,
    );

    const link = screen.getByRole("link", { name: "MIT" });
    expect(link).toHaveAttribute("href", LICENSE_URL);
  });

  it("links to the repository's source code, documentation and third-party notices", async () => {
    mockAppInfoBridge();
    render(
      <ThemeProvider>
        <AboutPage />
      </ThemeProvider>,
    );

    expect(screen.getByRole("link", { name: "Source code" })).toHaveAttribute(
      "href",
      SOURCE_CODE_URL,
    );
    expect(screen.getByRole("link", { name: "Documentation" })).toHaveAttribute(
      "href",
      DOCUMENTATION_URL,
    );
    expect(screen.getByRole("link", { name: "Third-party notices" })).toHaveAttribute(
      "href",
      THIRD_PARTY_NOTICES_URL,
    );
  });

  it("never renders developer-facing file paths or commands", async () => {
    mockAppInfoBridge();
    render(
      <ThemeProvider>
        <AboutPage />
      </ThemeProvider>,
    );

    const text = document.body.textContent ?? "";
    expect(text).not.toMatch(/\bpnpm\b/);
    expect(text).not.toMatch(/\bcargo\b/);
    expect(text).not.toMatch(/\bui\//);
  });

  it("renders the DB-IP Lite attribution verbatim as a link to db-ip.com", async () => {
    mockAppInfoBridge();
    render(
      <ThemeProvider>
        <AboutPage />
      </ThemeProvider>,
    );

    const link = screen.getByRole("link", { name: DBIP_ATTRIBUTION_TEXT });
    expect(link).toHaveAttribute("href", DBIP_ATTRIBUTION_URL);
  });
});
