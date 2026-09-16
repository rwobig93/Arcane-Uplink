import { useEffect, useRef } from "react";
import { measurement } from "../lib/measurement";

const ROW_COUNT = 400;

// A tall virtualised-looking list (rendered in full, not windowed - the
// spike only needs scroll-induced compositing/paint load, not a real
// virtualization implementation). Auto-scrolls continuously for the
// "scroll" phase (10s) while every other panel/chart/layer keeps
// animating, per spike step 10.
export default function ScrollPanel() {
  const listRef = useRef<HTMLDivElement | null>(null);
  const directionRef = useRef(1);

  useEffect(() => {
    let raf = 0;
    const tick = () => {
      const el = listRef.current;
      const phase = measurement.getPhase();
      if (el && phase === "scroll") {
        const max = el.scrollHeight - el.clientHeight;
        el.scrollTop += 6 * directionRef.current;
        if (el.scrollTop >= max) directionRef.current = -1;
        if (el.scrollTop <= 0) directionRef.current = 1;
      }
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, []);

  return (
    <div className="scroll-wrap">
      <div className="scroll-list" ref={listRef}>
        {Array.from({ length: ROW_COUNT }, (_, i) => (
          <div key={i}>
            [{String(i).padStart(3, "0")}] telemetry row - flux {(Math.sin(i / 5) * 50 + 50).toFixed(2)}
          </div>
        ))}
      </div>
    </div>
  );
}
