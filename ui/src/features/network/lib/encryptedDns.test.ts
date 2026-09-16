import { describe, expect, it } from "vitest";

import { ENCRYPTED_DNS_LABEL, hostLabel } from "./encryptedDns";

describe("hostLabel", () => {
  it("returns the observed DNS host as-is", () => {
    expect(hostLabel({ host: "example.com", host_source: "DnsObserved" })).toEqual({
      text: "example.com",
      encrypted: false,
    });
  });

  it("returns the reverse-DNS host as-is", () => {
    expect(hostLabel({ host: "host.example.net", host_source: "ReverseDns" })).toEqual({
      text: "host.example.net",
      encrypted: false,
    });
  });

  it("badges as encrypted DNS when host_source is None", () => {
    expect(hostLabel({ host: null, host_source: "None" })).toEqual({
      text: ENCRYPTED_DNS_LABEL,
      encrypted: true,
    });
  });

  it("badges as encrypted DNS rather than a blank cell even if host is unexpectedly present with source None", () => {
    expect(hostLabel({ host: "should-not-render", host_source: "None" }).encrypted).toBe(true);
  });
});
