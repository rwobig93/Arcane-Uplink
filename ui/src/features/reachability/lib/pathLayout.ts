import type { generated } from "../../../app/ipc/pillars";

type HopRef = generated.reachability.HopRef;
type HopStat = generated.reachability.HopStat;
type PathChanged = Extract<
  generated.reachability.ReachabilityEvent,
  { PathChanged: unknown }
>["PathChanged"];

export type HopSeverity = "unknown" | "ok" | "warning" | "danger";
export type HopDiff = "added" | "removed" | "changed" | "unchanged" | null;

export interface PathLayoutNodeData {
  id: string;
  ttl: number;
  address: string | null;
  hop: HopStat | null;
  severity: HopSeverity;
  blamed: boolean;
  diff: HopDiff;
  x: number;
  y: number;
}

export interface PathLayoutEdge {
  id: string;
  source: string;
  target: string;
  severity: HopSeverity;
}

export interface PathLayoutResult {
  nodes: PathLayoutNodeData[];
  edges: PathLayoutEdge[];
}

const X_SPACING = 220;
const Y_SPACING = 110;
export const ORIGIN_NODE_ID = "origin";

/** Loss/RTT-driven severity for one hop; `null` address (no reply) is `"unknown"`, never a fabricated ok/danger. */
export function hopSeverity(hop: HopStat): HopSeverity {
  if (hop.address === null) return "unknown";
  if (hop.loss_pct >= 50) return "danger";
  if (hop.loss_pct > 0) return "warning";
  return "ok";
}

function diffFor(ttl: number, address: string | null, pathChange: PathChanged | null): HopDiff {
  if (!pathChange) return null;
  const index = ttl - 1;
  const baseline = pathChange.baseline[index] ?? null;
  const observed = pathChange.observed[index] ?? null;
  if (observed !== address) return null; // this node isn't part of the diffed observed path at this ttl
  if (baseline === null && observed !== null) return "added";
  if (baseline !== null && observed === null) return "removed";
  if (baseline !== observed) return "changed";
  return "unchanged";
}

/**
 * Lays out one `ProbeRun`'s hops (plan step 6/7): groups hops by `ttl` so
 * equal-cost multi-path branches (more than one `HopStat` sharing a `ttl`)
 * render as parallel nodes at the same distance rather than forcing a
 * single linear chain, centres each ttl group vertically so branch counts
 * never overlap, and fully connects every node to every node in the
 * adjacent ttl group (including a synthetic `origin` node feeding ttl 1) so
 * every edge has a defined source/target even across ECMP fan-out/fan-in.
 */
export function computePathLayout(
  hops: HopStat[],
  options: { blamedHop?: HopRef | null; pathChange?: PathChanged | null } = {},
): PathLayoutResult {
  const blamedHop = options.blamedHop ?? null;
  const pathChange = options.pathChange ?? null;

  const groups = new Map<number, HopStat[]>();
  for (const hop of hops) {
    const list = groups.get(hop.ttl);
    if (list) list.push(hop);
    else groups.set(hop.ttl, [hop]);
  }
  const ttls = [...groups.keys()].sort((a, b) => a - b);

  const nodes: PathLayoutNodeData[] = [
    {
      id: ORIGIN_NODE_ID,
      ttl: 0,
      address: null,
      hop: null,
      severity: "ok",
      blamed: false,
      diff: null,
      x: 0,
      y: 0,
    },
  ];
  const edges: PathLayoutEdge[] = [];
  let previousGroupIds = [ORIGIN_NODE_ID];

  ttls.forEach((ttl, groupIndex) => {
    const group = groups.get(ttl)!;
    const groupIds: string[] = [];
    group.forEach((hop, hopIndex) => {
      const id = `${ttl}:${hopIndex}`;
      const blamed =
        blamedHop !== null &&
        blamedHop.ttl === ttl &&
        (blamedHop.address === null || blamedHop.address === hop.address);
      const node: PathLayoutNodeData = {
        id,
        ttl,
        address: hop.address,
        hop,
        severity: hopSeverity(hop),
        blamed,
        diff: diffFor(ttl, hop.address, pathChange),
        x: (groupIndex + 1) * X_SPACING,
        y: (hopIndex - (group.length - 1) / 2) * Y_SPACING,
      };
      nodes.push(node);
      groupIds.push(id);
    });

    for (const sourceId of previousGroupIds) {
      for (const targetId of groupIds) {
        const targetNode = nodes.find((n) => n.id === targetId)!;
        edges.push({
          id: `${sourceId}->${targetId}`,
          source: sourceId,
          target: targetId,
          severity: targetNode.severity,
        });
      }
    }
    previousGroupIds = groupIds;
  });

  return { nodes, edges };
}
