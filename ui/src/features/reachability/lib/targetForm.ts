import type { generated } from "../../../app/ipc/pillars";
import {
  checkFormFromTarget,
  emptyCheckForm,
  toServiceCheck,
  validateCheckForm,
  type CheckFormValues,
} from "./checkForm";

type AddressFamily = generated.reachability.AddressFamily;
type ProbeModes = generated.reachability.ProbeModes;
type ProbeProtocol = generated.reachability.ProbeProtocol;
type Target = generated.reachability.Target;
type TraceStrategy = generated.reachability.TraceStrategy;

export type ProtocolKind = "Icmp" | "Tcp" | "Udp";

/**
 * Form-shaped mirror of `Target` (plan step 3): a flat, string-input-friendly
 * model the target manager's form binds to. `ipv4`/`ipv6` are two
 * independent toggles per the plan ("IPv4/IPv6 selection") even though the
 * wire `AddressFamily` is a single enum - `toTargetFamily`/`fromTargetFamily`
 * below do the (lossy, `Prefer*` collapses to both-selected) mapping.
 */
export interface TargetFormValues {
  id: string | null;
  name: string;
  host: string;
  protocol: ProtocolKind;
  port: string;
  ipv4: boolean;
  ipv6: boolean;
  strategy: TraceStrategy;
  pingIntervalSecs: string;
  traceIntervalSecs: string;
  pingCount: string;
  timeoutMs: string;
  maxHops: string;
  consecutiveFailures: string;
  latencyMs: string;
  lossPct: string;
  enabled: boolean;
  /** Item 5-2 service check; `kind: "None"` leaves the target probe-only. */
  check: CheckFormValues;
}

export function emptyTargetForm(): TargetFormValues {
  return {
    id: null,
    name: "",
    host: "",
    protocol: "Icmp",
    port: "",
    ipv4: true,
    ipv6: false,
    strategy: "Classic",
    pingIntervalSecs: "60",
    traceIntervalSecs: "300",
    pingCount: "10",
    timeoutMs: "1000",
    maxHops: "30",
    consecutiveFailures: "3",
    latencyMs: "",
    lossPct: "",
    enabled: true,
    check: emptyCheckForm(),
  };
}

export function targetFormFromTarget(target: Target): TargetFormValues {
  const family = fromTargetFamily(target.family);
  return {
    id: target.id,
    name: target.name,
    host: target.host,
    protocol: target.protocol === "Icmp" ? "Icmp" : "Tcp" in target.protocol ? "Tcp" : "Udp",
    port:
      target.protocol === "Icmp"
        ? ""
        : String("Tcp" in target.protocol ? target.protocol.Tcp.port : target.protocol.Udp.port),
    ipv4: family.ipv4,
    ipv6: family.ipv6,
    strategy: target.strategy,
    pingIntervalSecs: String(target.ping_interval_secs),
    traceIntervalSecs: String(target.trace_interval_secs),
    pingCount: String(target.ping_count),
    timeoutMs: String(target.timeout_ms),
    maxHops: String(target.max_hops),
    consecutiveFailures: String(target.thresholds.consecutive_failures),
    latencyMs: target.thresholds.latency_ms === null ? "" : String(target.thresholds.latency_ms),
    lossPct: target.thresholds.loss_pct === null ? "" : String(target.thresholds.loss_pct),
    enabled: target.enabled,
    check: checkFormFromTarget(target.check),
  };
}

/** Both selected -> `Any`; only one -> that family's `*Only`. Never selected is a validation error. */
export function toTargetFamily(ipv4: boolean, ipv6: boolean): AddressFamily {
  if (ipv4 && ipv6) return "Any";
  if (ipv6) return "V6Only";
  return "V4Only";
}

function fromTargetFamily(family: AddressFamily): { ipv4: boolean; ipv6: boolean } {
  switch (family) {
    case "V6Only":
      return { ipv4: false, ipv6: true };
    case "V4Only":
      return { ipv4: true, ipv6: false };
    case "PreferV6":
      return { ipv4: true, ipv6: true };
    case "PreferV4":
    case "Any":
    default:
      return { ipv4: true, ipv6: true };
  }
}

function toProbeProtocol(protocol: ProtocolKind, port: number): ProbeProtocol {
  if (protocol === "Icmp") return "Icmp";
  if (protocol === "Tcp") return { Tcp: { port } };
  return { Udp: { port } };
}

export type TargetFormErrors = Partial<Record<keyof TargetFormValues, string>>;

const HOST_PATTERN = /^[a-zA-Z0-9]([a-zA-Z0-9-.:]*[a-zA-Z0-9])?$/;

function isPositiveInt(value: string): boolean {
  return /^\d+$/.test(value) && Number(value) > 0;
}

/**
 * Client-side validation (plan step 3): host/IP syntax, port range (TCP/UDP
 * only), interval bounds, at least one of IPv4/IPv6 selected, plus - per
 * plan step 11 - rejecting a protocol the active capabilities can't probe
 * (degraded mode is ICMP-only) rather than accepting a silently-failing
 * target.
 */
export function validateTargetForm(
  values: TargetFormValues,
  probeModesAvailable: ProbeModes | null,
): TargetFormErrors {
  const errors: TargetFormErrors = {};

  if (values.name.trim().length === 0) errors.name = "Name is required";

  if (values.host.trim().length === 0) errors.host = "Host is required";
  else if (!HOST_PATTERN.test(values.host.trim())) errors.host = "Enter a valid hostname or IP";

  if (values.protocol !== "Icmp") {
    const port = Number(values.port);
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      errors.port = "Port must be between 1 and 65535";
    }
  }
  if (probeModesAvailable) {
    if (values.protocol === "Tcp" && !probeModesAvailable.tcp) {
      errors.protocol = "TCP probing is unavailable - ICMP only in this mode";
    }
    if (values.protocol === "Udp" && !probeModesAvailable.udp) {
      errors.protocol = "UDP probing is unavailable - ICMP only in this mode";
    }
  }

  if (!values.ipv4 && !values.ipv6) errors.ipv4 = "Select at least one of IPv4/IPv6";

  if (!isPositiveInt(values.pingIntervalSecs) || Number(values.pingIntervalSecs) < 5) {
    errors.pingIntervalSecs = "Ping interval must be at least 5 seconds";
  }
  if (!isPositiveInt(values.traceIntervalSecs) || Number(values.traceIntervalSecs) < 30) {
    errors.traceIntervalSecs = "Trace interval must be at least 30 seconds";
  }
  if (!isPositiveInt(values.pingCount) || Number(values.pingCount) > 100) {
    errors.pingCount = "Ping count must be between 1 and 100";
  }
  if (!isPositiveInt(values.timeoutMs) || Number(values.timeoutMs) > 60_000) {
    errors.timeoutMs = "Timeout must be between 1 and 60000 ms";
  }
  if (!isPositiveInt(values.maxHops) || Number(values.maxHops) > 64) {
    errors.maxHops = "Max hops must be between 1 and 64";
  }
  if (!/^\d+$/.test(values.consecutiveFailures) || Number(values.consecutiveFailures) < 1) {
    errors.consecutiveFailures = "Must be at least 1";
  }
  if (values.latencyMs.trim() !== "" && !isPositiveInt(values.latencyMs)) {
    errors.latencyMs = "Must be a positive number of milliseconds";
  }
  if (values.lossPct.trim() !== "") {
    const loss = Number(values.lossPct);
    if (!Number.isFinite(loss) || loss <= 0 || loss > 100) {
      errors.lossPct = "Must be a percentage between 0 and 100";
    }
  }

  // Service-check problems surface on the same form. These are shallow
  // checks only - the agent parses every condition and is the authority.
  const checkErrors = validateCheckForm(values.check);
  const firstCheckError = Object.values(checkErrors)[0];
  if (firstCheckError !== undefined) {
    errors.check = firstCheckError;
  }

  return errors;
}

export function targetFormToTarget(values: TargetFormValues): Target {
  return {
    id: values.id ?? crypto.randomUUID(),
    name: values.name.trim(),
    host: values.host.trim(),
    protocol: toProbeProtocol(values.protocol, Number(values.port) || 0),
    family: toTargetFamily(values.ipv4, values.ipv6),
    strategy: values.strategy,
    ping_interval_secs: Number(values.pingIntervalSecs),
    trace_interval_secs: Number(values.traceIntervalSecs),
    ping_count: Number(values.pingCount),
    timeout_ms: Number(values.timeoutMs),
    max_hops: Number(values.maxHops),
    thresholds: {
      consecutive_failures: Number(values.consecutiveFailures),
      latency_ms: values.latencyMs.trim() === "" ? null : Number(values.latencyMs),
      loss_pct: values.lossPct.trim() === "" ? null : Number(values.lossPct),
    },
    enabled: values.enabled,
    check: toServiceCheck(values.check),
  };
}
