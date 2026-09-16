import { Badge } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { hostLabel } from "../lib/encryptedDns";

type RemoteEndpoint = generated.network.RemoteEndpoint;

export interface HostCellProps {
  remote: Pick<RemoteEndpoint, "host" | "host_source">;
}

/**
 * Domain/host cell: an "encrypted DNS" badge (plan step 10) when the
 * destination has no DNS record, otherwise the resolved host/domain text
 * plus a small qualifier for whether it came from an observed DNS query or
 * a reverse-DNS lookup (the network pillar's `RemoteEndpoint` carries a
 * single `host` field for both - see this item's Outcome notes).
 */
export function HostCell({ remote }: HostCellProps) {
  const label = hostLabel(remote);
  if (label.encrypted) {
    return (
      <span data-testid="encrypted-dns-badge">
        <Badge tone="info">{label.text}</Badge>
      </span>
    );
  }
  return (
    <span>
      {label.text}{" "}
      <span className="au-network__host-source">
        ({remote.host_source === "ReverseDns" ? "rDNS" : "DNS"})
      </span>
    </span>
  );
}
