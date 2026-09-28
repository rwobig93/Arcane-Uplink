import type { generated } from "../../../app/ipc/pillars";

export type RuleKind = generated.alerts.RuleKind;
export type Comparison = generated.alerts.Comparison;
export type ReachabilityEventKind = generated.reachability.ReachabilityEventKind;
export type ActivityKind = generated.network.ActivityKind;
export type InstallChangeKind = generated.installs.InstallChangeKind;
export type PackageSourceKind = generated.installs.PackageSourceKind;
export type ExclusionField = generated.alerts.ExclusionField;
export type ExclusionPattern = generated.alerts.ExclusionPattern;
/** Every `PackageSourceKind` variant with a fixed string tag - excludes the
 * open-ended `{ Other: string }` variant, which has no fixed `<option>` value. */
export type NamedPackageSourceKind = Exclude<PackageSourceKind, { Other: string }>;

export type RuleKindTag = "MetricThreshold" | "Reachability" | "NetworkActivity" | "InstallChange";

export const RULE_KIND_TAGS: RuleKindTag[] = [
  "MetricThreshold",
  "Reachability",
  "NetworkActivity",
  "InstallChange",
];

export const RULE_KIND_LABELS: Record<RuleKindTag, string> = {
  MetricThreshold: "Metric threshold",
  Reachability: "Reachability event",
  NetworkActivity: "Network activity",
  InstallChange: "Install event",
};

export const COMPARISONS: Comparison[] = ["Above", "Below"];

export const REACHABILITY_EVENT_KINDS: ReachabilityEventKind[] = [
  "EndpointDown",
  "EndpointRecovered",
  "HighLatency",
  "PacketLoss",
  "PathChanged",
  "HopFailure",
  "HopsSilentDestinationReachable",
];

export const ACTIVITY_KINDS: ActivityKind[] = ["NewAppConnection", "BandwidthThresholdCrossed"];

export const INSTALL_CHANGE_KINDS: InstallChangeKind[] = [
  "Installed",
  "Updated",
  "Uninstalled",
  "Failed",
];

/** Every named `PackageSourceKind` variant, for the rule editor's source
 * `<select>` (20-15). `NamedPackageSourceKind[]` makes this list exhaustive
 * at compile time: adding a generated variant without listing it here is a
 * type error. */
export const PACKAGE_SOURCE_KINDS: NamedPackageSourceKind[] = [
  "WindowsRegistry",
  "Msi",
  "Msix",
  "Winget",
  "Chocolatey",
  "Scoop",
  "Dpkg",
  "Dnf",
  "Pacman",
  "Zypper",
  "Snap",
  "Flatpak",
  "PackageKit",
  "AppImage",
  "RpmOstree",
];

/** Per rule kind, the `ExclusionField` values the agent's `UpsertRule`
 * validation accepts (decision 2026-09-28) - each paired with the field
 * select's own label, since the same `Name` tag means "app name" for a
 * `NetworkActivity` exclusion and "package name" for an `InstallChange` one. */
export interface ExclusionFieldOption {
  value: ExclusionField;
  label: string;
}

export const NETWORK_EXCLUSION_FIELDS: ExclusionFieldOption[] = [
  { value: "Name", label: "App name" },
  { value: "Path", label: "Exe path" },
];

export const INSTALL_EXCLUSION_FIELDS: ExclusionFieldOption[] = [
  { value: "Name", label: "Package name" },
  { value: "Publisher", label: "Publisher" },
];

/** A fresh exclusion row for the rule editor's repeatable "Exclusions" list -
 * defaults to the field select's first (and so always valid) option. */
export function defaultExclusionPattern(fields: ExclusionFieldOption[]): ExclusionPattern {
  return { field: fields[0].value, pattern: "" };
}

const PACKAGE_SOURCE_OTHER_PREFIX = "Other:";

/**
 * `PackageSourceKind | null` -> a plain string `<option value>` for the
 * source `<select>`: `""` for "Any source" (`null`), the bare tag for a
 * named variant, `Other:<value>` for the open-ended `{ Other: string }`
 * variant so it still round-trips through a native `<select>`, which can
 * only carry string values.
 */
export function packageSourceKindToOptionValue(source: PackageSourceKind | null): string {
  if (source === null) return "";
  if (typeof source === "object") return `${PACKAGE_SOURCE_OTHER_PREFIX}${source.Other}`;
  return source;
}

/** Inverse of `packageSourceKindToOptionValue`. */
export function optionValueToPackageSourceKind(optionValue: string): PackageSourceKind | null {
  if (!optionValue) return null;
  if (optionValue.startsWith(PACKAGE_SOURCE_OTHER_PREFIX)) {
    return { Other: optionValue.slice(PACKAGE_SOURCE_OTHER_PREFIX.length) };
  }
  return optionValue as NamedPackageSourceKind;
}

export function ruleKindTag(kind: RuleKind): RuleKindTag {
  return Object.keys(kind)[0] as RuleKindTag;
}

/** A fresh default payload for a `RuleKind` tag - used when the rule editor's
 * kind selector switches variants. */
export function defaultRuleKind(tag: RuleKindTag): RuleKind {
  switch (tag) {
    case "MetricThreshold":
      return {
        MetricThreshold: {
          series: "",
          comparison: "Above",
          threshold: 0,
          hysteresis: 0,
          for_ms: 0,
        },
      };
    case "Reachability":
      return { Reachability: { target_id: null, kinds: [] } };
    case "NetworkActivity":
      return { NetworkActivity: { app_identity_id: null, kinds: [], exclude: [] } };
    case "InstallChange":
      return { InstallChange: { kinds: [], source: null, exclude: [] } };
  }
}

export function msFromSeconds(seconds: number): number {
  return Math.max(0, Math.round(seconds)) * 1000;
}

export function secondsFromMs(ms: number): number {
  return Math.round(ms / 1000);
}
