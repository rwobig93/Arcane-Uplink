import { useEffect, useState } from "react";
import { measurement, type Phase } from "../lib/measurement";

export default function FpsOverlay() {
  const [state, setState] = useState({ phase: "warmup" as Phase, elapsedSec: 0, fpsAvg1s: 0 });

  useEffect(() => {
    measurement.start();
    return measurement.subscribe((s) => setState(s));
  }, []);

  return (
    <div className="fps-overlay">
      <div>phase: {state.phase}</div>
      <div>t: {state.elapsedSec.toFixed(1)}s</div>
      <div>fps: {state.fpsAvg1s.toFixed(0)}</div>
    </div>
  );
}
