import EffectsLayer from "./components/EffectsLayer";
import PanelGrid from "./components/PanelGrid";
import ChartsGrid from "./components/ChartsGrid";
import FlowGraph from "./components/FlowGraph";
import MapPanel from "./components/MapPanel";
import ScrollPanel from "./components/ScrollPanel";
import FpsOverlay from "./components/FpsOverlay";

// Everything renders simultaneously and keeps animating, per spike step 8:
// 12 HUD panels + 8 uPlot charts + 1 full-window WebGL bloom/sigil/particle
// layer + an xyflow graph (30 nodes) + a MapLibre/deck.gl map, plus a
// scroll-test panel and the FPS/phase overlay driving the measurement run.
export default function App() {
  return (
    <div className="app-root">
      <EffectsLayer />
      <FpsOverlay />
      <PanelGrid />
      <ChartsGrid />
      <div className="bottom-row">
        <FlowGraph />
        <MapPanel />
        <ScrollPanel />
      </div>
    </div>
  );
}
