import { describe, expect, it } from "vitest";

import {
  validateLocalApiPort,
  validateRetentionDays,
  validateSamplingIntervalMs,
} from "./validation";

describe("validateRetentionDays", () => {
  it("accepts values within range", () => {
    expect(validateRetentionDays(30)).toEqual({ valid: true });
    expect(validateRetentionDays(1)).toEqual({ valid: true });
    expect(validateRetentionDays(365)).toEqual({ valid: true });
  });

  it("rejects out-of-range values", () => {
    expect(validateRetentionDays(0).valid).toBe(false);
    expect(validateRetentionDays(366).valid).toBe(false);
    expect(validateRetentionDays(-5).valid).toBe(false);
  });

  it("rejects non-integers and non-finite values", () => {
    expect(validateRetentionDays(1.5).valid).toBe(false);
    expect(validateRetentionDays(NaN).valid).toBe(false);
    expect(validateRetentionDays(Infinity).valid).toBe(false);
  });
});

describe("validateLocalApiPort", () => {
  it("accepts unprivileged ports", () => {
    expect(validateLocalApiPort(9713)).toEqual({ valid: true });
    expect(validateLocalApiPort(1024)).toEqual({ valid: true });
    expect(validateLocalApiPort(65535)).toEqual({ valid: true });
  });

  it("rejects privileged ports, port 0 and out-of-range values", () => {
    // The agent runs privileged, so it really could bind these.
    expect(validateLocalApiPort(80).valid).toBe(false);
    expect(validateLocalApiPort(1023).valid).toBe(false);
    // 0 would make the OS choose, leaving no stable port to point a client at.
    expect(validateLocalApiPort(0).valid).toBe(false);
    expect(validateLocalApiPort(65536).valid).toBe(false);
    expect(validateLocalApiPort(-1).valid).toBe(false);
  });

  it("rejects non-integers and non-finite values", () => {
    expect(validateLocalApiPort(9713.5).valid).toBe(false);
    expect(validateLocalApiPort(NaN).valid).toBe(false);
    expect(validateLocalApiPort(Infinity).valid).toBe(false);
  });
});

describe("validateSamplingIntervalMs", () => {
  it("accepts values within range", () => {
    expect(validateSamplingIntervalMs(1000)).toEqual({ valid: true });
    expect(validateSamplingIntervalMs(250)).toEqual({ valid: true });
    expect(validateSamplingIntervalMs(60_000)).toEqual({ valid: true });
  });

  it("rejects out-of-range values", () => {
    expect(validateSamplingIntervalMs(100).valid).toBe(false);
    expect(validateSamplingIntervalMs(120_000).valid).toBe(false);
  });

  it("rejects non-integers", () => {
    expect(validateSamplingIntervalMs(500.5).valid).toBe(false);
  });
});
