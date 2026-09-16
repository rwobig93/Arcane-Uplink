import type { generated } from "../../../app/ipc/pillars";

export type RuleKind = generated.alerts.RuleKind;
export type Comparison = generated.alerts.Comparison;
export type ReachabilityEventKind = generated.reachability.ReachabilityEventKind;
export type ActivityKind = generated.network.ActivityKind;
export type InstallChangeKind = generated.installs.InstallChangeKind;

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
      return { NetworkActivity: { app_identity_id: null, kinds: [] } };
    case "InstallChange":
      return { InstallChange: { kinds: [], source: null } };
  }
}

export function msFromSeconds(seconds: number): number {
  return Math.max(0, Math.round(seconds)) * 1000;
}

export function secondsFromMs(ms: number): number {
  return Math.round(ms / 1000);
}
