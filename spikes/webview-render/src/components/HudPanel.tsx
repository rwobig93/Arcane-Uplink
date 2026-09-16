import "augmented-ui/augmented-ui.min.css";
import { useEffect, useRef, type ReactNode } from "react";

interface HudPanelProps {
  title: string;
  value: string;
  children?: ReactNode;
}

// One HUD panel: augmented-ui CSS clip-path chrome (rune-style corner/edge
// framing) plus a small continuously-animated progress bar. Bar animation
// drives `transform: scaleX()` via rAF (not layout-triggering `width`), per
// the spike's animation-technique constraint.
export default function HudPanel({ title, value, children }: HudPanelProps) {
  const barRef = useRef<HTMLDivElement | null>(null);
  const phaseRef = useRef(Math.random() * Math.PI * 2);

  useEffect(() => {
    let raf = 0;
    const tick = (t: number) => {
      const s = 0.5 + 0.5 * Math.sin(t / 900 + phaseRef.current);
      if (barRef.current) {
        barRef.current.style.transform = `scaleX(${0.15 + 0.85 * s})`;
      }
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, []);

  return (
    <div
      className="hud-panel"
      data-augmented-ui="tl-clip tr-clip br-clip bl-clip border"
    >
      <h3>{title}</h3>
      <div className="readout">{value}</div>
      <div className="hud-bar-track">
        <div className="hud-bar-fill" ref={barRef} />
      </div>
      {children}
    </div>
  );
}
