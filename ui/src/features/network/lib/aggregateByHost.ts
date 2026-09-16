import type { generated } from "../../../app/ipc/pillars";
import { hostLabel } from "./encryptedDns";

type FlowStat = generated.network.FlowStat;
type RemoteEndpoint = generated.network.RemoteEndpoint;

export interface HostAggregate {
  /** Grouping key: `ip` (one row per distinct remote host, regardless of port/app). */
  key: string;
  remote: RemoteEndpoint;
  /** Display label - resolved host/domain, or the encrypted-DNS badge text. */
  hostLabel: string;
  encryptedDns: boolean;
  /** `null` once any contributing flow has an unknown byte count - never
   * partially summed against an unknown value (would silently understate). */
  bytesSent: number | null;
  bytesRecv: number | null;
  connectionCount: number;
  appIdentityIds: string[];
}

/**
 * Per-host aggregate view (plan step 4): "group/aggregate the same data by
 * remote host instead of by app". Grouped by remote IP (not IP+port), since
 * a host can be reached over multiple ports/connections and the view is
 * host-centric.
 */
export function aggregateFlowsByHost(flows: FlowStat[]): HostAggregate[] {
  const byHost = new Map<string, HostAggregate>();

  for (const flow of flows) {
    const key = flow.remote.ip;
    const existing = byHost.get(key);
    const label = hostLabel(flow.remote);

    if (!existing) {
      byHost.set(key, {
        key,
        remote: flow.remote,
        hostLabel: label.text,
        encryptedDns: label.encrypted,
        bytesSent: flow.bytes_sent,
        bytesRecv: flow.bytes_recv,
        connectionCount: flow.connection_count,
        appIdentityIds: [flow.app.app_identity_id],
      });
      continue;
    }

    existing.bytesSent =
      existing.bytesSent === null || flow.bytes_sent === null
        ? null
        : existing.bytesSent + flow.bytes_sent;
    existing.bytesRecv =
      existing.bytesRecv === null || flow.bytes_recv === null
        ? null
        : existing.bytesRecv + flow.bytes_recv;
    existing.connectionCount += flow.connection_count;
    if (!existing.appIdentityIds.includes(flow.app.app_identity_id)) {
      existing.appIdentityIds.push(flow.app.app_identity_id);
    }
  }

  return Array.from(byHost.values());
}
