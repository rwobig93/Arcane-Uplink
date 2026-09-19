import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { formatSize, formatSizeWithApproximation, isApproximateSize } from "./formatSize";

type PackageRecord = generated.installs.PackageRecord;

function record(overrides: Partial<PackageRecord> = {}): PackageRecord {
  return {
    key: "pkg",
    name: "Test package",
    version: "1.0.0",
    publisher: "Acme",
    source: "Dpkg",
    attributions: [],
    scope: "System",
    install_location: null,
    installed_at_unix_ms: null,
    managed: true,
    hidden: false,
    app_identity_id: null,
    extra: {},
    size_bytes: null,
    last_updated_unix_ms: null,
    ...overrides,
  };
}

describe("formatSize", () => {
  it("renders unknown for a null size, never 0", () => {
    expect(formatSize(null)).toBe("unknown");
  });

  it("formats bytes under 1024 as B", () => {
    expect(formatSize(512)).toBe("512 B");
  });

  it("formats larger sizes with a scaled unit", () => {
    expect(formatSize(2 * 1024 * 1024)).toBe("2.0 MB");
  });
});

describe("isApproximateSize", () => {
  it("is true when the primary source is Flatpak", () => {
    expect(isApproximateSize(record({ source: "Flatpak" }))).toBe(true);
  });

  it("is true when Flatpak is only an attribution", () => {
    expect(isApproximateSize(record({ source: "Dpkg", attributions: ["Flatpak"] }))).toBe(true);
  });

  it("is false for non-Flatpak sources", () => {
    expect(isApproximateSize(record({ source: "Winget" }))).toBe(false);
  });
});

describe("formatSizeWithApproximation", () => {
  it("renders unknown for a null size regardless of source", () => {
    expect(formatSizeWithApproximation(record({ source: "Flatpak", size_bytes: null }))).toBe(
      "unknown",
    );
  });

  it("prefixes ~ for an approximate (Flatpak) size", () => {
    expect(formatSizeWithApproximation(record({ source: "Flatpak", size_bytes: 1024 }))).toBe(
      "~1.0 KB",
    );
  });

  it("does not prefix ~ for a precise size", () => {
    expect(formatSizeWithApproximation(record({ source: "Dpkg", size_bytes: 1024 }))).toBe(
      "1.0 KB",
    );
  });
});
