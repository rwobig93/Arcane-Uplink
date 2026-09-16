import { describe, expect, it } from "vitest";

import {
  checkFormFromTarget,
  defaultConditionsFor,
  emptyCheckForm,
  MAX_CONDITIONS,
  parseConditions,
  toServiceCheck,
  validateCheckForm,
  type CheckFormValues,
} from "./checkForm";

function form(overrides: Partial<CheckFormValues> = {}): CheckFormValues {
  return { ...emptyCheckForm(), ...overrides };
}

describe("checkForm", () => {
  it("leaves a target probe-only when no check kind is selected", () => {
    const values = emptyCheckForm();
    expect(values.kind).toBe("None");
    expect(toServiceCheck(values)).toBeNull();
    expect(validateCheckForm(values)).toEqual({});
    expect(defaultConditionsFor("None")).toBe("");
  });

  it("round-trips every check kind through the wire shape", () => {
    const cases: CheckFormValues[] = [
      form({ kind: "Http", url: "https://example.com/health", conditions: "[STATUS] == 200" }),
      form({ kind: "Tls", port: "443", conditions: "[CERTIFICATE_EXPIRATION] > 168h" }),
      form({ kind: "Dns", record: "Mx", conditions: "[DNS_RCODE] == NOERROR" }),
      form({ kind: "TcpPort", port: "5432", conditions: "[CONNECTED] == true" }),
    ];
    for (const values of cases) {
      const check = toServiceCheck(values);
      expect(check).not.toBeNull();
      const restored = checkFormFromTarget(check);
      expect(restored.kind).toBe(values.kind);
      expect(restored.conditions).toBe(values.conditions);
      if (values.kind === "Http") expect(restored.url).toBe(values.url);
      if (values.kind === "Dns") expect(restored.record).toBe(values.record);
      if (values.kind === "Tls" || values.kind === "TcpPort") {
        expect(restored.port).toBe(values.port);
      }
    }
    expect(checkFormFromTarget(null)).toEqual(emptyCheckForm());
  });

  it("splits conditions per line, dropping blanks and whitespace", () => {
    expect(parseConditions("  [STATUS] == 200 \n\n [BODY].ok == true  \n")).toEqual([
      "[STATUS] == 200",
      "[BODY].ok == true",
    ]);
    expect(parseConditions("   ")).toEqual([]);
  });

  it("requires at least one condition and caps the count like the agent", () => {
    expect(validateCheckForm(form({ kind: "TcpPort", port: "22" })).conditions).toBe(
      "Add at least one condition",
    );
    const tooMany = Array.from(
      { length: MAX_CONDITIONS + 1 },
      (_, index) => `[STATUS] == ${index}`,
    ).join("\n");
    expect(
      validateCheckForm(form({ kind: "TcpPort", port: "22", conditions: tooMany })).conditions,
    ).toBe(`At most ${MAX_CONDITIONS} conditions`);
  });

  it("rejects text that is obviously not a condition", () => {
    const errors = validateCheckForm(
      form({ kind: "TcpPort", port: "22", conditions: "totally not a condition" }),
    );
    expect(errors.conditions).toContain("Not a condition");
    // Anything with a placeholder and a comparator passes to the agent.
    expect(
      validateCheckForm(form({ kind: "TcpPort", port: "22", conditions: "[CONNECTED] == true" }))
        .conditions,
    ).toBeUndefined();
  });

  it("enforces the HTTP scheme allow-list and refuses embedded credentials", () => {
    const http = (url: string, overrides: Partial<CheckFormValues> = {}) =>
      validateCheckForm(form({ kind: "Http", url, conditions: "[STATUS] == 200", ...overrides }));

    expect(http("https://example.com").url).toBeUndefined();
    expect(http("").url).toBe("URL is required");
    expect(http("ftp://example.com").url).toContain("https://");
    expect(http("http://example.com").url).toContain("opt-in");
    expect(http("http://example.com", { allowPlaintextHttp: true }).url).toBeUndefined();
    expect(http("https://user:pw@example.com").url).toBe("Remove credentials from the URL");
  });

  it("validates ports for the kinds that need one", () => {
    for (const kind of ["Tls", "TcpPort"] as const) {
      const base = { kind, conditions: "[CONNECTED] == true" };
      expect(validateCheckForm(form({ ...base, port: "443" })).port).toBeUndefined();
      for (const port of ["", "0", "65536", "http"]) {
        expect(validateCheckForm(form({ ...base, port })).port).toBe(
          "Port must be between 1 and 65535",
        );
      }
    }
    // DNS and HTTP take no port field.
    expect(
      validateCheckForm(form({ kind: "Dns", conditions: "[DNS_RCODE] == NOERROR" })).port,
    ).toBeUndefined();
  });

  it("suggests a starting condition for each kind", () => {
    expect(defaultConditionsFor("Http")).toBe("[STATUS] == 200");
    expect(defaultConditionsFor("Tls")).toContain("[CERTIFICATE_EXPIRATION]");
    expect(defaultConditionsFor("Dns")).toContain("[DNS_RCODE]");
    expect(defaultConditionsFor("TcpPort")).toContain("[CONNECTED]");
  });

  it("carries the network opt-ins onto the wire, defaulting to off", () => {
    const off = toServiceCheck(
      form({ kind: "TcpPort", port: "22", conditions: "[CONNECTED] == true" }),
    );
    expect(off?.allow_private_networks).toBe(false);
    expect(off?.allow_plaintext_http).toBe(false);

    const on = toServiceCheck(
      form({
        kind: "TcpPort",
        port: "22",
        conditions: "[CONNECTED] == true",
        allowPrivateNetworks: true,
      }),
    );
    expect(on?.allow_private_networks).toBe(true);
  });
});
