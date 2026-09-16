import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import {
  emptyTargetForm,
  targetFormFromTarget,
  targetFormToTarget,
  toTargetFamily,
  validateTargetForm,
  type TargetFormValues,
} from "./targetForm";

type ProbeModes = generated.reachability.ProbeModes;

function probeModes(overrides: Partial<ProbeModes> = {}): ProbeModes {
  return { icmp: true, tcp: true, udp: true, trace: true, ecmp_strategies: true, ...overrides };
}

function validForm(overrides: Partial<TargetFormValues> = {}): TargetFormValues {
  return { ...emptyTargetForm(), name: "Example", host: "example.com", ...overrides };
}

describe("validateTargetForm", () => {
  it("accepts a fully valid ICMP target", () => {
    expect(validateTargetForm(validForm(), probeModes())).toEqual({});
  });

  it("requires a host", () => {
    const errors = validateTargetForm(validForm({ host: "" }), probeModes());
    expect(errors.host).toBeDefined();
  });

  it("rejects an invalid host syntax", () => {
    const errors = validateTargetForm(validForm({ host: "not a host!!" }), probeModes());
    expect(errors.host).toBeDefined();
  });

  it("accepts a valid IPv4 literal as host", () => {
    expect(
      validateTargetForm(validForm({ host: "192.168.1.1" }), probeModes()).host,
    ).toBeUndefined();
  });

  it("requires a port in range for TCP", () => {
    const tooHigh = validateTargetForm(validForm({ protocol: "Tcp", port: "70000" }), probeModes());
    expect(tooHigh.port).toBeDefined();

    const valid = validateTargetForm(validForm({ protocol: "Tcp", port: "443" }), probeModes());
    expect(valid.port).toBeUndefined();
  });

  it("does not require a port for ICMP", () => {
    const errors = validateTargetForm(validForm({ protocol: "Icmp", port: "" }), probeModes());
    expect(errors.port).toBeUndefined();
  });

  it("rejects TCP when the active capabilities can't probe it (degraded ICMP-only mode)", () => {
    const errors = validateTargetForm(
      validForm({ protocol: "Tcp", port: "443" }),
      probeModes({ tcp: false }),
    );
    expect(errors.protocol).toBeDefined();
  });

  it("rejects UDP when the active capabilities can't probe it", () => {
    const errors = validateTargetForm(
      validForm({ protocol: "Udp", port: "53" }),
      probeModes({ udp: false }),
    );
    expect(errors.protocol).toBeDefined();
  });

  it("allows TCP/UDP when capabilities are unknown (not yet loaded)", () => {
    const errors = validateTargetForm(validForm({ protocol: "Tcp", port: "443" }), null);
    expect(errors.protocol).toBeUndefined();
  });

  it("requires at least one of IPv4/IPv6 selected", () => {
    const errors = validateTargetForm(validForm({ ipv4: false, ipv6: false }), probeModes());
    expect(errors.ipv4).toBeDefined();
  });

  it("accepts IPv6-only", () => {
    const errors = validateTargetForm(validForm({ ipv4: false, ipv6: true }), probeModes());
    expect(errors.ipv4).toBeUndefined();
  });

  it("enforces a minimum ping interval", () => {
    const errors = validateTargetForm(validForm({ pingIntervalSecs: "1" }), probeModes());
    expect(errors.pingIntervalSecs).toBeDefined();
  });

  it("enforces a minimum trace interval", () => {
    const errors = validateTargetForm(validForm({ traceIntervalSecs: "1" }), probeModes());
    expect(errors.traceIntervalSecs).toBeDefined();
  });

  it("rejects a non-numeric interval", () => {
    const errors = validateTargetForm(validForm({ pingIntervalSecs: "abc" }), probeModes());
    expect(errors.pingIntervalSecs).toBeDefined();
  });

  it("requires a name", () => {
    const errors = validateTargetForm(validForm({ name: "" }), probeModes());
    expect(errors.name).toBeDefined();
  });

  it("allows empty optional latency/loss thresholds", () => {
    const errors = validateTargetForm(validForm({ latencyMs: "", lossPct: "" }), probeModes());
    expect(errors.latencyMs).toBeUndefined();
    expect(errors.lossPct).toBeUndefined();
  });

  it("rejects an out-of-range loss threshold", () => {
    const errors = validateTargetForm(validForm({ lossPct: "150" }), probeModes());
    expect(errors.lossPct).toBeDefined();
  });
});

describe("toTargetFamily", () => {
  it("maps both selected to Any", () => {
    expect(toTargetFamily(true, true)).toBe("Any");
  });
  it("maps IPv6-only to V6Only", () => {
    expect(toTargetFamily(false, true)).toBe("V6Only");
  });
  it("maps IPv4-only (or neither) to V4Only", () => {
    expect(toTargetFamily(true, false)).toBe("V4Only");
  });
});

describe("targetFormToTarget / targetFormFromTarget round-trip", () => {
  it("round-trips a TCP target", () => {
    const values = validForm({ protocol: "Tcp", port: "8080", id: "target-1" });
    const target = targetFormToTarget(values);
    expect(target.protocol).toEqual({ Tcp: { port: 8080 } });
    expect(targetFormFromTarget(target).port).toBe("8080");
    expect(targetFormFromTarget(target).protocol).toBe("Tcp");
  });

  it("round-trips null thresholds as empty strings", () => {
    const target = targetFormToTarget(validForm({ latencyMs: "", lossPct: "" }));
    expect(target.thresholds.latency_ms).toBeNull();
    expect(target.thresholds.loss_pct).toBeNull();
    expect(targetFormFromTarget(target).latencyMs).toBe("");
  });
});
