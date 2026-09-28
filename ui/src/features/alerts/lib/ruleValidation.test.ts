import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { defaultRuleKind } from "./ruleKinds";
import { isRuleValid, validateRule } from "./ruleValidation";

type Rule = generated.alerts.Rule;

function baseRule(overrides: Partial<Rule> = {}): Rule {
  return {
    id: "rule-1",
    name: "Test rule",
    enabled: true,
    severity: "Warning",
    kind: defaultRuleKind("MetricThreshold"),
    channels: ["channel-1"],
    cooldown_secs: 60,
    ...overrides,
  };
}

describe("validateRule - common fields", () => {
  it("requires a name", () => {
    const errors = validateRule(baseRule({ name: "  " }));
    expect(errors.name).toBeDefined();
  });

  it("requires at least one notification channel", () => {
    const errors = validateRule(baseRule({ channels: [] }));
    expect(errors.channels).toBeDefined();
  });

  it("rejects a negative cooldown", () => {
    const errors = validateRule(baseRule({ cooldown_secs: -1 }));
    expect(errors.cooldown_secs).toBeDefined();
  });

  it("is valid when every required field is present", () => {
    expect(
      isRuleValid(
        baseRule({
          kind: {
            MetricThreshold: {
              series: "cpu.percent",
              comparison: "Above",
              threshold: 90,
              hysteresis: 5,
              for_ms: 60000,
            },
          },
        }),
      ),
    ).toBe(true);
  });
});

describe("validateRule - MetricThreshold", () => {
  it("requires a non-empty series", () => {
    const rule = baseRule({
      kind: {
        MetricThreshold: {
          series: "",
          comparison: "Above",
          threshold: 1,
          hysteresis: 0,
          for_ms: 0,
        },
      },
    });
    expect(validateRule(rule).series).toBeDefined();
  });

  it("requires a finite threshold", () => {
    const rule = baseRule({
      kind: {
        MetricThreshold: {
          series: "x",
          comparison: "Above",
          threshold: Number.NaN,
          hysteresis: 0,
          for_ms: 0,
        },
      },
    });
    expect(validateRule(rule).threshold).toBeDefined();
  });

  it("rejects negative hysteresis and negative duration", () => {
    const rule = baseRule({
      kind: {
        MetricThreshold: {
          series: "x",
          comparison: "Above",
          threshold: 1,
          hysteresis: -1,
          for_ms: -1,
        },
      },
    });
    const errors = validateRule(rule);
    expect(errors.hysteresis).toBeDefined();
    expect(errors.for_ms).toBeDefined();
  });
});

describe("validateRule - Reachability", () => {
  it("requires at least one reachability event kind", () => {
    const rule = baseRule({ kind: { Reachability: { target_id: null, kinds: [] } } });
    expect(validateRule(rule).kinds).toBeDefined();
  });

  it("is valid once a kind is selected", () => {
    const rule = baseRule({ kind: { Reachability: { target_id: null, kinds: ["EndpointDown"] } } });
    expect(isRuleValid(rule)).toBe(true);
  });
});

describe("validateRule - NetworkActivity", () => {
  it("requires at least one activity kind", () => {
    const rule = baseRule({
      kind: { NetworkActivity: { app_identity_id: null, kinds: [], exclude: [] } },
    });
    expect(validateRule(rule).kinds).toBeDefined();
  });

  it("is valid once a kind is selected", () => {
    const rule = baseRule({
      kind: {
        NetworkActivity: { app_identity_id: null, kinds: ["NewAppConnection"], exclude: [] },
      },
    });
    expect(isRuleValid(rule)).toBe(true);
  });
});

describe("validateRule - InstallChange", () => {
  it("requires at least one install-change kind", () => {
    const rule = baseRule({ kind: { InstallChange: { kinds: [], source: null, exclude: [] } } });
    expect(validateRule(rule).kinds).toBeDefined();
  });

  it("is valid once a kind is selected", () => {
    const rule = baseRule({
      kind: { InstallChange: { kinds: ["Installed"], source: null, exclude: [] } },
    });
    expect(isRuleValid(rule)).toBe(true);
  });
});
