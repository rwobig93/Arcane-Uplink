import { Badge, Panel, StatusGlyph, type StatusGlyphTone } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";

type TargetStatus = generated.reachability.TargetStatus;
type TargetState = generated.reachability.TargetState;
type ProbeModes = generated.reachability.ProbeModes;

export interface StatusBoardProps {
  targets: TargetStatus[];
  probeModesAvailable: ProbeModes | null;
  onSelect?: (targetId: string) => void;
  selectedTargetId?: string | null;
}

const STATE_TONE: Record<TargetState, StatusGlyphTone> = {
  Up: "success",
  Degraded: "warning",
  Down: "danger",
  Unknown: "neutral",
};

function protocolLabel(protocol: generated.reachability.ProbeProtocol): string {
  if (protocol === "Icmp") return "ICMP";
  if ("Tcp" in protocol) return `TCP:${protocol.Tcp.port}`;
  return `UDP:${protocol.Udp.port}`;
}

function isTargetIcmpOnly(
  target: TargetStatus["target"],
  probeModesAvailable: ProbeModes | null,
): boolean {
  if (!probeModesAvailable) return false;
  if (target.protocol === "Icmp") return false;
  const needsTcp = "Tcp" in target.protocol;
  return needsTcp ? !probeModesAvailable.tcp : !probeModesAvailable.udp;
}

/**
 * One `StatusGlyph`-driven row per target (plan step 4) reflecting current
 * up/down/degraded state. Rows for a target whose configured protocol isn't
 * available in the active probe mode (degraded ICMP-only agent) are flagged
 * distinctly rather than silently showing stale/misleading state.
 */
export function StatusBoard({
  targets,
  probeModesAvailable,
  onSelect,
  selectedTargetId,
}: StatusBoardProps) {
  return (
    <Panel title="Targets">
      <ul className="au-reachability__status-board" role="list">
        {targets.map(
          ({ target, state, consecutive_failures: consecutiveFailures, last_run: lastRun }) => {
            const icmpOnlyMismatch = isTargetIcmpOnly(target, probeModesAvailable);
            return (
              <li key={target.id}>
                <button
                  type="button"
                  className={`au-reachability__status-row ${
                    selectedTargetId === target.id ? "au-reachability__status-row--active" : ""
                  }`}
                  onClick={() => onSelect?.(target.id)}
                  aria-pressed={selectedTargetId === target.id}
                >
                  <StatusGlyph tone={STATE_TONE[state]} label={state} pulse={state === "Down"} />
                  <span className="au-reachability__status-name">{target.name}</span>
                  <span className="au-reachability__status-host">{target.host}</span>
                  <Badge tone="neutral">{protocolLabel(target.protocol)}</Badge>
                  {icmpOnlyMismatch && <Badge tone="warning">ICMP only</Badge>}
                  {consecutiveFailures > 0 && (
                    <Badge tone="danger">{consecutiveFailures} consecutive failures</Badge>
                  )}
                  {lastRun === null ? (
                    <span className="au-reachability__status-loss">no runs yet</span>
                  ) : (
                    <span className="au-reachability__status-loss">
                      loss {lastRun.ping.loss_pct.toFixed(0)}%
                    </span>
                  )}
                </button>
              </li>
            );
          },
        )}
        {targets.length === 0 && (
          <li className="au-reachability__status-empty">No targets configured</li>
        )}
      </ul>
    </Panel>
  );
}
