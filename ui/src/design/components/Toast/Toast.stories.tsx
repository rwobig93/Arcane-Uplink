import { withTheme } from "../../../../.ladle/decorators";
import { Toast } from "./Toast";
import { ToastProvider, useToast } from "./ToastProvider";

export default { title: "Toast" };

function DemoTrigger() {
  const { show } = useToast();
  return (
    <button
      type="button"
      onClick={() => show({ tone: "info", title: "Sync complete", message: "3 hosts updated." })}
    >
      Show toast
    </button>
  );
}

export const Arcane = () => (
  <ToastProvider>
    <DemoTrigger />
  </ToastProvider>
);
Arcane.decorators = [withTheme("arcane")];

export const StaticExamples = () => (
  <div style={{ display: "flex", flexDirection: "column", gap: "0.5rem", maxWidth: 320 }}>
    <Toast tone="success" title="Saved" message="Settings updated." />
    <Toast tone="danger" title="Connection lost" message="Retrying in 5s." />
  </div>
);
StaticExamples.decorators = [withTheme("hologram")];

export const HighContrast = () => (
  <div style={{ display: "flex", flexDirection: "column", gap: "0.5rem", maxWidth: 320 }}>
    <Toast tone="warning" title="Degraded" message="One collector offline." />
  </div>
);
HighContrast.decorators = [withTheme("high-contrast")];
