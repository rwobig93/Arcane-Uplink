import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { generated } from "../../app/ipc/pillars";
import { ThemeProvider } from "../../design";
import { LocalApiSection } from "./LocalApiSection";

type Command = generated.agent.Command;
type LocalApiView = generated.agent.LocalApiView;

const TOKEN = "a".repeat(64);

function ok<T>(data: T) {
  return { status: "ok", source: "agent", data };
}

function makeView(overrides: Partial<LocalApiView> = {}): LocalApiView {
  return {
    config: { enabled: false, port: 9713 },
    token_set: false,
    listening: false,
    problem: null,
    ...overrides,
  };
}

/**
 * Mocks the bridge's `pillar_request` against an in-memory view, mirroring
 * the agent's own contract: `Read LocalApi` **never** carries a token, and
 * `RotateLocalApiToken` is the only reply that ever does.
 */
function mockAgentBridge(
  view: LocalApiView,
  { denied = false }: { denied?: boolean } = {},
): { rotations: number; configs: generated.agent.LocalApiConfig[] } {
  const calls = { rotations: 0, configs: [] as generated.agent.LocalApiConfig[] };
  mockIPC((cmd, rawArgs) => {
    if (cmd !== "pillar_request") return undefined;
    const args = rawArgs as { pillar: string; command: Command };
    if (args.pillar !== "agent")
      return { status: "degraded", reason: "not requested in this test" };

    const command = args.command;
    if ("Read" in command && command.Read === "LocalApi") return ok({ LocalApi: view });

    if ("Configure" in command) {
      if (denied) {
        throw {
          kind: "rejected",
          code: "PermissionDenied",
          message:
            "this operation makes the agent send or probe on your behalf and requires an elevated administrator token",
        };
      }
      const cfg = command.Configure;
      if (cfg === "RotateLocalApiToken") {
        calls.rotations += 1;
        view.token_set = true;
        return ok({ LocalApiToken: TOKEN });
      }
      if (typeof cfg === "object" && "SetLocalApi" in cfg) {
        calls.configs.push(cfg.SetLocalApi);
        view.config = cfg.SetLocalApi;
        view.listening = cfg.SetLocalApi.enabled && view.token_set;
        return ok({ LocalApi: view });
      }
    }
    return ok("Ack");
  });
  return calls;
}

function renderSection() {
  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<LocalApiSection />, { wrapper: Wrapper });
}

afterEach(() => {
  clearMocks();
});

describe("LocalApiSection - write-only token", () => {
  it("shows a freshly generated token once, then never again", async () => {
    const view = makeView();
    mockAgentBridge(view);
    renderSection();

    expect(await screen.findByText("No token")).toBeInTheDocument();
    // Nothing resembling a token is on screen before one is generated.
    expect(screen.queryByDisplayValue(TOKEN)).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Generate token" }));

    // Shown exactly once, at generation.
    const field = (await screen.findByLabelText("New local API token")) as HTMLInputElement;
    expect(field.value).toBe(TOKEN);
    expect(screen.getByText(/shown once and cannot be retrieved again/)).toBeInTheDocument();

    // Dismissing drops it, and the reloaded view cannot bring it back: the
    // agent reports only `token_set`, so no token can reappear anywhere.
    fireEvent.click(screen.getByRole("button", { name: "Done" }));
    await waitFor(() => expect(screen.queryByLabelText("New local API token")).toBeNull());
    expect(await screen.findByText("Token set")).toBeInTheDocument();
    expect(screen.queryByDisplayValue(TOKEN)).not.toBeInTheDocument();
    expect(document.body.textContent).not.toContain(TOKEN);
    expect(
      screen.getByText(/It cannot be displayed again - generate a new one to replace it/),
    ).toBeInTheDocument();
  });

  it("never puts a token in the copyable example request", async () => {
    const view = makeView({ token_set: true, config: { enabled: true, port: 9999 } });
    mockAgentBridge(view);
    renderSection();

    // The example falls back to the default port until the agent's view
    // loads, so wait for the configured one before asserting.
    await waitFor(() =>
      expect(screen.getByText(/^curl -H/).textContent).toContain(
        "http://127.0.0.1:9999/v1/reachability",
      ),
    );
    const example = screen.getByText(/^curl -H/);
    expect(example.textContent).toContain("<your token>");
    expect(example.textContent).not.toContain(TOKEN);
  });

  it("copies the example request to the clipboard", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    const view = makeView({ token_set: true });
    mockAgentBridge(view);
    renderSection();

    fireEvent.click((await screen.findAllByRole("button", { name: "Copy" }))[0]);
    await waitFor(() =>
      expect(writeText).toHaveBeenCalledWith(expect.stringContaining("<your token>")),
    );
  });
});

describe("LocalApiSection - enabling", () => {
  it("sends the edited port and enabled flag", async () => {
    const view = makeView({ token_set: true });
    const calls = mockAgentBridge(view);
    renderSection();

    fireEvent.click(await screen.findByLabelText("Enable the local REST API"));
    fireEvent.change(screen.getByLabelText("Port"), { target: { value: "9800" } });
    fireEvent.click(screen.getByRole("button", { name: "Apply" }));

    await waitFor(() => expect(calls.configs).toEqual([{ enabled: true, port: 9800 }]));
  });

  it("refuses to submit a privileged port", async () => {
    const view = makeView({ token_set: true });
    const calls = mockAgentBridge(view);
    renderSection();

    fireEvent.change(await screen.findByLabelText("Port"), { target: { value: "80" } });

    expect(screen.getByText("Port must be between 1024 and 65535.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Apply" })).toBeDisabled();
    expect(calls.configs).toEqual([]);
  });

  /**
   * Enabling opens a listening socket in the privileged agent, so the agent's
   * consent gate refuses an unelevated Windows caller (review finding F4).
   * The UI must surface that as elevation guidance, not a silent failure.
   */
  it("surfaces the agent's consent refusal with elevation guidance", async () => {
    const view = makeView({ token_set: true });
    mockAgentBridge(view, { denied: true });
    renderSection();

    fireEvent.click(await screen.findByLabelText("Enable the local REST API"));
    fireEvent.click(screen.getByRole("button", { name: "Apply" }));

    expect(await screen.findByText(/requires an elevated administrator token/)).toBeInTheDocument();
    expect(screen.getByText("Failed")).toBeInTheDocument();
  });
});
