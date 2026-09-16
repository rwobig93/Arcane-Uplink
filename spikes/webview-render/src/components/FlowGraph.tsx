import "@xyflow/react/dist/style.css";
import { ReactFlow, Background, type Node, type Edge } from "@xyflow/react";
import { useMemo } from "react";

const NODE_COUNT = 30;

function buildGraph(): { nodes: Node[]; edges: Edge[] } {
  const cols = 6;
  const nodes: Node[] = Array.from({ length: NODE_COUNT }, (_, i) => ({
    id: `n${i}`,
    position: { x: (i % cols) * 140, y: Math.floor(i / cols) * 110 },
    data: { label: `Node ${i}` },
    style: {
      background: "rgba(10,20,35,0.85)",
      color: "#bfe9ff",
      border: "1px solid #3fd0ff",
      borderRadius: 6,
      fontSize: 11,
    },
  }));

  const edges: Edge[] = [];
  for (let i = 1; i < NODE_COUNT; i++) {
    edges.push({ id: `e-chain-${i}`, source: `n${i - 1}`, target: `n${i}`, animated: true });
  }
  // A handful of cross-links so it isn't just a straight chain.
  for (let i = 0; i < NODE_COUNT; i += 5) {
    const target = (i + 13) % NODE_COUNT;
    edges.push({ id: `e-cross-${i}`, source: `n${i}`, target: `n${target}`, animated: true });
  }
  return { nodes, edges };
}

// xyflow graph view with 30 animated-edge nodes, per spike step 5.
export default function FlowGraph() {
  const { nodes, edges } = useMemo(buildGraph, []);
  return (
    <div className="flow-wrap">
      <ReactFlow nodes={nodes} edges={edges} fitView proOptions={{ hideAttribution: true }}>
        <Background />
      </ReactFlow>
    </div>
  );
}
