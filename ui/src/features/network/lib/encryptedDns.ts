import type { generated } from "../../../app/ipc/pillars";

type RemoteEndpoint = generated.network.RemoteEndpoint;

export const ENCRYPTED_DNS_LABEL = "encrypted DNS";

export interface HostLabel {
  /** Text to render in the domain/host cell. */
  text: string;
  /** `true` when this endpoint's destination has no DNS record - the caller
   * should render `text` as a badge, not a blank/empty cell. */
  encrypted: boolean;
}

/**
 * Domain/host cell label for a `RemoteEndpoint`, per the plan's Corrections
 * (2026-09-15): "Encrypted-DNS badge uses `RemoteEndpoint.host_source`
 * (`DnsObserved | ReverseDns | None`)". `None` means no DNS record was
 * observed (e.g. DoH/DoT bypassing visibility) - render an explicit badge
 * rather than a blank cell.
 */
export function hostLabel(endpoint: Pick<RemoteEndpoint, "host" | "host_source">): HostLabel {
  if (endpoint.host_source === "None" || !endpoint.host) {
    return { text: ENCRYPTED_DNS_LABEL, encrypted: true };
  }
  return { text: endpoint.host, encrypted: false };
}
