import HudPanel from "./HudPanel";

const LABELS = [
  "Mana Flux",
  "Sigil Charge",
  "Grid Load",
  "Rune Temp",
  "Ward Integrity",
  "Aether Flow",
  "Core Freq",
  "Link Latency",
  "Sync Ratio",
  "Bloom Level",
  "Particle Ct",
  "Node Health",
];

// 12 HUD panels arranged in a 4x3 grid, per spike step 2.
export default function PanelGrid() {
  return (
    <div className="panel-grid">
      {LABELS.map((label, i) => (
        <HudPanel key={label} title={label} value={`${(97 - i * 3.1).toFixed(1)}%`} />
      ))}
    </div>
  );
}
