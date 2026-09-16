import { useEffect, useRef } from "react";

import { Panel, useTheme } from "../../../design";
import { heatmapColor } from "../lib/heatmapColor";

export interface CpuHeatmapProps {
  /** `null` while the live snapshot hasn't reported per-core data yet. */
  perCorePct: number[] | null;
}

const CELL_GAP = 2;
const MIN_CELL_SIZE = 24;

/**
 * Per-core CPU heatmap (plan step 6): a plain 2D `<canvas>` grid, not a
 * second WebGL context - the shared `EffectsLayer` is the only WebGL
 * context this app creates (plan Corrections: "do not add a second WebGL
 * context"). Redraws only when `perCorePct` or the container size changes
 * (no continuous animation loop), so it sits outside the effects-tier frame
 * budget entirely.
 */
export function CpuHeatmap({ perCorePct }: CpuHeatmapProps) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const { theme } = useTheme();
  const stops = {
    success: theme.colors.status.success,
    warning: theme.colors.status.warning,
    danger: theme.colors.status.danger,
  };

  useEffect(() => {
    const canvas = canvasRef.current;
    const container = containerRef.current;
    if (!canvas || !container) return;

    const draw = () => {
      const cores = perCorePct ?? [];
      const width = container.clientWidth || 1;
      const columns = Math.max(1, Math.min(cores.length, Math.floor(width / MIN_CELL_SIZE)) || 1);
      const rows = Math.max(1, Math.ceil(cores.length / columns));
      const cellWidth = (width - CELL_GAP * (columns - 1)) / columns;
      const cellHeight = Math.max(MIN_CELL_SIZE, cellWidth);
      const height = rows * cellHeight + CELL_GAP * (rows - 1);

      const dpr = window.devicePixelRatio || 1;
      canvas.width = Math.max(1, Math.round(width * dpr));
      canvas.height = Math.max(1, Math.round(height * dpr));
      canvas.style.width = `${width}px`;
      canvas.style.height = `${height}px`;

      const ctx = canvas.getContext("2d");
      if (!ctx) return;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, width, height);

      cores.forEach((pct, i) => {
        const col = i % columns;
        const row = Math.floor(i / columns);
        const x = col * (cellWidth + CELL_GAP);
        const y = row * (cellHeight + CELL_GAP);
        ctx.fillStyle = heatmapColor(pct, stops);
        ctx.fillRect(x, y, cellWidth, cellHeight);
      });
    };

    draw();
    const ro = new ResizeObserver(draw);
    ro.observe(container);
    return () => ro.disconnect();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [perCorePct, stops.success, stops.warning, stops.danger]);

  return (
    <Panel title="Per-core load">
      <div className="au-resources__heatmap" ref={containerRef}>
        {perCorePct === null ? (
          <p className="au-resources__heatmap-empty">Loading per-core data...</p>
        ) : (
          <>
            <canvas ref={canvasRef} role="img" aria-label={`${perCorePct.length} CPU cores`} />
            {/* Visually-hidden per-core text alternative - the canvas grid has
             * no accessible per-cell semantics on its own. */}
            <ul className="au-visually-hidden">
              {perCorePct.map((pct, i) => (
                <li key={i}>
                  Core {i}: {Math.round(pct)}%
                </li>
              ))}
            </ul>
          </>
        )}
      </div>
    </Panel>
  );
}
