import { describe, expect, it } from "vitest";

import { agentInstallGuidance, deriveDegradedMode } from "./degradedMode";
import type { ConnectionStatus } from "./ipc/types";

describe("deriveDegradedMode", () => {
  it("is not degraded once connected", () => {
    const status: ConnectionStatus = {
      state: "connected",
      protocolVersion: 1,
      agentVersion: "0.1.0",
    };
    expect(deriveDegradedMode(status)).toEqual({ degraded: false, reason: null, lastError: null });
  });

  it("is degraded while connecting, with no error to show yet", () => {
    const status: ConnectionStatus = { state: "connecting", attempt: 1 };
    expect(deriveDegradedMode(status)).toEqual({
      degraded: true,
      reason: "connecting",
      lastError: null,
    });
  });

  it("is degraded when disconnected and surfaces the last error", () => {
    const status: ConnectionStatus = {
      state: "disconnected",
      lastError: "connection closed",
      retryInMs: 1000,
    };
    expect(deriveDegradedMode(status)).toEqual({
      degraded: true,
      reason: "disconnected",
      lastError: "connection closed",
    });
  });

  it("is degraded when disconnected with no prior error (never connected yet)", () => {
    const status: ConnectionStatus = { state: "disconnected", lastError: null, retryInMs: 500 };
    expect(deriveDegradedMode(status)).toEqual({
      degraded: true,
      reason: "disconnected",
      lastError: null,
    });
  });
});

describe("agentInstallGuidance", () => {
  it("gives platform-specific guidance for windows and linux", () => {
    expect(agentInstallGuidance("windows")).toMatch(/service/i);
    expect(agentInstallGuidance("linux")).toMatch(/systemctl/i);
  });

  it("falls back to generic guidance for unknown platforms", () => {
    expect(agentInstallGuidance("unknown")).toMatch(/install/i);
  });
});
