import type { generated } from "../../../app/ipc/pillars";

type CheckKind = generated.reachability.CheckKind;
type DnsRecordType = generated.reachability.DnsRecordType;
type HttpMethod = generated.reachability.HttpMethod;
type ServiceCheck = generated.reachability.ServiceCheck;

/** `"None"` keeps the target on item 2-6's ICMP/TCP/UDP probing. */
export type CheckKindId = "None" | "Http" | "Tls" | "Dns" | "TcpPort";

/**
 * Form-shaped mirror of `ServiceCheck` (item 5-2): the Gatus-style service
 * check attached to a reachability target.
 *
 * Validation here is deliberately shallow - enough to catch obvious mistakes
 * before a round trip, never a second implementation of the condition DSL.
 * The agent parses every condition with a real parser and is the authority;
 * it rejects a bad check with `BadRequest` rather than clamping it.
 */
export interface CheckFormValues {
  kind: CheckKindId;
  url: string;
  method: HttpMethod;
  port: string;
  record: DnsRecordType;
  /** One condition per line. */
  conditions: string;
  allowPrivateNetworks: boolean;
  allowPlaintextHttp: boolean;
}

/** Mirrors `uplink_core::checks::guard::MAX_CONDITIONS`. */
export const MAX_CONDITIONS = 16;

export const CHECK_KIND_LABELS: Record<CheckKindId, string> = {
  None: "None (ICMP/TCP/UDP probe)",
  Http: "HTTP(S) status/body",
  Tls: "TLS certificate expiry",
  Dns: "DNS resolution",
  TcpPort: "TCP port open",
};

export const DNS_RECORD_TYPES: DnsRecordType[] = ["A", "Aaaa", "Cname", "Mx", "Ns", "Txt"];

/** Placeholders each check kind can populate, shown as input hints. */
export const CHECK_PLACEHOLDERS: Record<Exclude<CheckKindId, "None">, string[]> = {
  Http: ["[STATUS]", "[RESPONSE_TIME]", "[BODY]", "[IP]"],
  Tls: ["[CERTIFICATE_EXPIRATION]", "[CONNECTED]", "[RESPONSE_TIME]"],
  Dns: ["[DNS_RCODE]", "[BODY]", "[IP]", "[RESPONSE_TIME]"],
  TcpPort: ["[CONNECTED]", "[RESPONSE_TIME]", "[IP]"],
};

const DEFAULT_CONDITIONS: Record<Exclude<CheckKindId, "None">, string> = {
  Http: "[STATUS] == 200",
  Tls: "[CERTIFICATE_EXPIRATION] > 168h",
  Dns: "[DNS_RCODE] == NOERROR",
  TcpPort: "[CONNECTED] == true",
};

export function emptyCheckForm(): CheckFormValues {
  return {
    kind: "None",
    url: "",
    method: "Get",
    port: "",
    record: "A",
    conditions: "",
    allowPrivateNetworks: false,
    allowPlaintextHttp: false,
  };
}

/** The suggested starting condition when a kind is first selected. */
export function defaultConditionsFor(kind: CheckKindId): string {
  return kind === "None" ? "" : DEFAULT_CONDITIONS[kind];
}

export function checkFormFromTarget(check: ServiceCheck | null): CheckFormValues {
  if (check === null) return emptyCheckForm();
  const base: CheckFormValues = {
    ...emptyCheckForm(),
    conditions: check.conditions.join("\n"),
    allowPrivateNetworks: check.allow_private_networks,
    allowPlaintextHttp: check.allow_plaintext_http,
  };
  if ("Http" in check.kind) {
    return { ...base, kind: "Http", url: check.kind.Http.url, method: check.kind.Http.method };
  }
  if ("Tls" in check.kind) {
    return { ...base, kind: "Tls", port: String(check.kind.Tls.port) };
  }
  if ("Dns" in check.kind) {
    return { ...base, kind: "Dns", record: check.kind.Dns.record };
  }
  return { ...base, kind: "TcpPort", port: String(check.kind.TcpPort.port) };
}

/** Non-empty, trimmed conditions, one per line. */
export function parseConditions(text: string): string[] {
  return text
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
}

function toCheckKind(values: CheckFormValues): CheckKind | null {
  const port = Number(values.port);
  switch (values.kind) {
    case "Http":
      return { Http: { url: values.url.trim(), method: values.method } };
    case "Tls":
      return { Tls: { port } };
    case "Dns":
      return { Dns: { record: values.record } };
    case "TcpPort":
      return { TcpPort: { port } };
    default:
      return null;
  }
}

/** `null` when the target has no service check. */
export function toServiceCheck(values: CheckFormValues): ServiceCheck | null {
  const kind = toCheckKind(values);
  if (kind === null) return null;
  return {
    kind,
    conditions: parseConditions(values.conditions),
    allow_private_networks: values.allowPrivateNetworks,
    allow_plaintext_http: values.allowPlaintextHttp,
  };
}

export type CheckFormErrors = Partial<Record<keyof CheckFormValues, string>>;

function isPort(value: string): boolean {
  return /^\d+$/.test(value) && Number(value) >= 1 && Number(value) <= 65535;
}

/**
 * Shallow client-side checks: a condition must at least name a placeholder
 * and a comparator. Everything subtler (operands, `pat()`/`any()`/`len()`,
 * durations, JSON paths) is left to the agent's parser, which reports the
 * offending token.
 */
export function validateCheckForm(values: CheckFormValues): CheckFormErrors {
  const errors: CheckFormErrors = {};
  if (values.kind === "None") return errors;

  const conditions = parseConditions(values.conditions);
  if (conditions.length === 0) {
    errors.conditions = "Add at least one condition";
  } else if (conditions.length > MAX_CONDITIONS) {
    errors.conditions = `At most ${MAX_CONDITIONS} conditions`;
  } else {
    const malformed = conditions.find(
      (condition) => !condition.includes("[") || !/[=!<>]=|[<>]/.test(condition),
    );
    if (malformed !== undefined) {
      errors.conditions = `Not a condition: ${malformed}`;
    }
  }

  if (values.kind === "Http") {
    const url = values.url.trim();
    if (url.length === 0) {
      errors.url = "URL is required";
    } else if (!/^https?:\/\//i.test(url)) {
      errors.url = "URL must start with https:// (or http:// with the opt-in below)";
    } else if (/^http:\/\//i.test(url) && !values.allowPlaintextHttp) {
      errors.url = "Plaintext http:// needs the opt-in below";
    } else if (/^[^/]*\/\/[^/@]*@/.test(url)) {
      errors.url = "Remove credentials from the URL";
    }
  }

  if ((values.kind === "Tls" || values.kind === "TcpPort") && !isPort(values.port)) {
    errors.port = "Port must be between 1 and 65535";
  }

  return errors;
}
