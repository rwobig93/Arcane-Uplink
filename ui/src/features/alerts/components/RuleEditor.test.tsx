import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it } from "vitest";

import type { ConfigureCommandState } from "../../../app/ipc/useConfigureCommand";
import { ThemeProvider } from "../../../design";
import { RuleEditor } from "./RuleEditor";

const IDLE: ConfigureCommandState = { status: "idle" };

function noop() {}

afterEach(() => {
  clearMocks();
});

function renderEditor() {
  // `RuleKindFields`' metric series combobox calls the `resources` pillar's
  // `ListSeries` - degrade it rather than leave it unmocked, matching
  // `RuleKindFields.test.tsx`'s convention.
  mockIPC((cmd) => {
    if (cmd !== "pillar_request") return undefined;
    return { status: "degraded", reason: "not mocked" };
  });
  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<RuleEditor channels={[]} saveState={IDLE} onSave={noop} onCancel={noop} />, {
    wrapper: Wrapper,
  });
}

describe("RuleEditor - field help", () => {
  it.each(["Name", "Enabled", "Severity", "Cooldown (seconds)", "Rule kind", "Actions"])(
    "exposes a help affordance for %s",
    (label) => {
      renderEditor();
      expect(screen.getByRole("button", { name: `${label} help` })).toBeInTheDocument();
    },
  );
});
