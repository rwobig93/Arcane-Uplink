import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import type { ConfigureCommandState } from "../../../app/ipc/useConfigureCommand";
import { ChannelForm } from "./ChannelForm";

const IDLE: ConfigureCommandState = { status: "idle" };

function noop() {}

describe("ChannelForm - secret write-only handling", () => {
  it("never pre-fills the secret input, even when secret_set is true", () => {
    render(
      <ChannelForm
        initialChannel={{
          config: { id: "c1", name: "My webhook", enabled: true, kind: "Webhook" },
          secret_set: true,
        }}
        saveState={IDLE}
        secretState={IDLE}
        testState={IDLE}
        onSave={noop}
        onSetSecret={noop}
        onTest={noop}
        onCancel={noop}
      />,
    );

    expect(screen.getByText("Secret: set")).toBeInTheDocument();
    expect(screen.queryByPlaceholderText("Webhook URL")).not.toBeInTheDocument();
    // No input anywhere in the document holds a value resembling a secret -
    // the masked state never round-trips into any editable field.
    for (const input of document.querySelectorAll("input")) {
      expect((input as HTMLInputElement).value).not.toMatch(/^https?:\/\//);
    }
  });

  it("clears the secret input immediately after a successful save", async () => {
    const onSetSecret = vi.fn().mockResolvedValue(undefined);
    render(
      <ChannelForm
        initialChannel={{
          config: { id: "c1", name: "My webhook", enabled: true, kind: "Webhook" },
          secret_set: false,
        }}
        saveState={IDLE}
        secretState={IDLE}
        testState={IDLE}
        onSave={noop}
        onSetSecret={onSetSecret}
        onTest={noop}
        onCancel={noop}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Replace" }));
    const input = screen.getByPlaceholderText("Webhook URL") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "https://example.com/hook?token=secret" } });
    expect(input.value).toBe("https://example.com/hook?token=secret");

    fireEvent.click(screen.getByRole("button", { name: "Save secret" }));
    await waitFor(() =>
      expect(onSetSecret).toHaveBeenCalledWith("c1", "https://example.com/hook?token=secret"),
    );
    await waitFor(() => expect(input.value).toBe(""));
  });
});

describe("ChannelForm - per-ChannelKind fields", () => {
  it("shows server URL and topic fields for Ntfy, and no secret prompt fields until Replace is clicked", () => {
    render(
      <ChannelForm
        initialChannel={{
          config: {
            id: "c2",
            name: "ntfy",
            enabled: true,
            kind: { Ntfy: { server_url: "https://ntfy.sh", topic: "alerts" } },
          },
          secret_set: false,
        }}
        saveState={IDLE}
        secretState={IDLE}
        testState={IDLE}
        onSave={noop}
        onSetSecret={noop}
        onTest={noop}
        onCancel={noop}
      />,
    );

    expect(screen.getByLabelText("Server URL")).toHaveValue("https://ntfy.sh");
    expect(screen.getByLabelText("Topic")).toHaveValue("alerts");
    expect(screen.getByText("Secret: not set")).toBeInTheDocument();
  });

  it("shows host/port/tls/from/to fields for Smtp", () => {
    render(
      <ChannelForm
        initialChannel={{
          config: {
            id: "c3",
            name: "mail",
            enabled: true,
            kind: {
              Smtp: {
                host: "smtp.example.com",
                port: 587,
                tls: "StartTls",
                username: null,
                from: "a@example.com",
                to: ["b@example.com"],
              },
            },
          },
          secret_set: true,
        }}
        saveState={IDLE}
        secretState={IDLE}
        testState={IDLE}
        onSave={noop}
        onSetSecret={noop}
        onTest={noop}
        onCancel={noop}
      />,
    );

    expect(screen.getByLabelText("Host")).toHaveValue("smtp.example.com");
    expect(screen.getByLabelText("Port")).toHaveValue(587);
    expect(screen.getByLabelText("From address")).toHaveValue("a@example.com");
    expect(screen.getByLabelText("To addresses (comma-separated)")).toHaveValue("b@example.com");
  });

  it("shows no kind-specific config fields for Webhook/Discord/Slack (the URL is the secret)", () => {
    render(
      <ChannelForm
        initialChannel={{
          config: { id: "c4", name: "discord", enabled: true, kind: "Discord" },
          secret_set: false,
        }}
        saveState={IDLE}
        secretState={IDLE}
        testState={IDLE}
        onSave={noop}
        onSetSecret={noop}
        onTest={noop}
        onCancel={noop}
      />,
    );

    expect(screen.queryByLabelText("Server URL")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("Host")).not.toBeInTheDocument();
    expect(screen.getByText("Discord webhook URL")).toBeInTheDocument();
  });

  it("shows no secret prompt for DesktopToast", () => {
    render(
      <ChannelForm
        initialChannel={{
          config: { id: "c5", name: "toast", enabled: true, kind: "DesktopToast" },
          secret_set: false,
        }}
        saveState={IDLE}
        secretState={IDLE}
        testState={IDLE}
        onSave={noop}
        onSetSecret={noop}
        onTest={noop}
        onCancel={noop}
      />,
    );

    expect(screen.queryByText("Secret: not set")).not.toBeInTheDocument();
    expect(screen.queryByText("Secret: set")).not.toBeInTheDocument();
  });
});
