import { useMemo } from "react";
import { Background, ReactFlow, type Edge } from "@xyflow/react";
import "@xyflow/react/dist/style.css";

import { useTheme } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { computePathLayout, type PathLayoutNodeData } from "../lib/pathLayout";
import { RuneHopNode, type RuneHopNodeType } from "./RuneHopNode";
import "./pathGraph.css";

type HopStat = generated.reachability.HopStat;
type HopRef = generated.reachability.HopRef;
type PathChanged = Extract<
  generated.reachability.ReachabilityEvent,
  { PathChanged: unknown }
>["PathChanged"];

export interface PathGraphProps {
  hops: HopStat[];
  blamedHop?: HopRef | null;
  pathChange?: PathChanged | null;
  height?: number;
}

const nodeTypes = { hop: RuneHopNode };

/**
 * Interactive path graph (plan step 6/7/8): renders `lib/pathLayout.ts`'s
 * pure, unit-tested layout with `@xyflow/react` - ECMP branches render as
 * parallel "rune node" columns rather than a forced single chain, edges are
 * coloured by severity, the currently failing hop is explicitly
 * highlighted, and added/removed/changed hops from the engine's
 * `PathChanged` event are marked directly (no client-computed baseline).
 * Code-split at the call site (like `NetworkMap`) since xyflow is this
 * feature's only added dependency; not exercised by jsdom unit tests (no
 * `ResizeObserver` there) - `lib/pathLayout.test.ts` covers the ECMP/diff/
 * blame logic this component only renders.
 */
export function PathGraph({
  hops,
  blamedHop = null,
  pathChange = null,
  height = 420,
}: PathGraphProps) {
  const { theme } = useTheme();
  const layout = useMemo(
    () => computePathLayout(hops, { blamedHop, pathChange }),
    [hops, blamedHop, pathChange],
  );

  const severityColor: Record<PathLayoutNodeData["severity"], string> = {
    ok: theme.colors.status.success,
    warning: theme.colors.status.warning,
    danger: theme.colors.status.danger,
    unknown: theme.colors.border.default,
  };

  const nodes: RuneHopNodeType[] = layout.nodes.map((n) => ({
    id: n.id,
    type: "hop",
    position: { x: n.x, y: n.y },
    data: { layout: n },
    draggable: false,
  }));

  const edges: Edge[] = layout.edges.map((e) => ({
    id: e.id,
    source: e.source,
    target: e.target,
    style: { stroke: severityColor[e.severity] },
    animated: e.severity === "danger",
  }));

  return (
    <div className="au-reachability__path-graph" style={{ height }}>
      <ReactFlow nodes={nodes} edges={edges} nodeTypes={nodeTypes} fitView>
        <Background />
      </ReactFlow>
    </div>
  );
}
