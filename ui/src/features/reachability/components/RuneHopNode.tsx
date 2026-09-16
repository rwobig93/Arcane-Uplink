import { Handle, Position, type Node, type NodeProps } from "@xyflow/react";

import { Badge, StatusGlyph, type StatusGlyphTone } from "../../../design";
import type { PathLayoutNodeData } from "../lib/pathLayout";

export type RuneHopNodeType = Node<{ layout: PathLayoutNodeData }, "hop">;

const SEVERITY_TONE: Record<PathLayoutNodeData["severity"], StatusGlyphTone> = {
  ok: "success",
  warning: "warning",
  danger: "danger",
  unknown: "neutral",
};

/**
 * Custom "rune node" hop node (plan step 6) matching the arcane/sci-fi HUD
 * theme via the design system's `augmented-ui` chrome - shows the hop's
 * address (never a fabricated value when unknown), severity glyph, and
 * blamed/diff badges.
 */
export function RuneHopNode({ data }: NodeProps<RuneHopNodeType>) {
  const { layout } = data;
  const classNames = [
    "au-reachability__rune-node",
    `au-reachability__rune-node--${layout.severity}`,
    layout.blamed ? "au-reachability__rune-node--blamed" : "",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <div className={classNames} data-augmented-ui="tl-clip tr-clip br-clip bl-clip border">
      <Handle type="target" position={Position.Left} />
      <div className="au-reachability__rune-node-header">
        <StatusGlyph tone={SEVERITY_TONE[layout.severity]} />
        <span>{layout.ttl === 0 ? "you" : `Hop ${layout.ttl}`}</span>
      </div>
      <div className="au-reachability__rune-node-address">{layout.address ?? "unknown"}</div>
      {layout.hop?.enrichment?.as_name && (
        <div className="au-reachability__rune-node-asn">{layout.hop.enrichment.as_name}</div>
      )}
      <div className="au-reachability__rune-node-badges">
        {layout.diff && layout.diff !== "unchanged" && <Badge tone="info">{layout.diff}</Badge>}
        {layout.blamed && <Badge tone="danger">blamed</Badge>}
      </div>
      <Handle type="source" position={Position.Right} />
    </div>
  );
}
