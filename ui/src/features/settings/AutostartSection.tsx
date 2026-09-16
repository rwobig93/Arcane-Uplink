import { useEffect, useState } from "react";
import { disable, enable, isEnabled } from "@tauri-apps/plugin-autostart";

import { Badge, Panel } from "../../design";

/** Launch-at-login toggle backed by `tauri-plugin-autostart`. */
export function AutostartSection() {
  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    isEnabled()
      .then(setEnabled)
      .catch((err) => setError(String(err)));
  }, []);

  const toggle = async () => {
    setError(null);
    try {
      if (enabled) {
        await disable();
        setEnabled(false);
      } else {
        await enable();
        setEnabled(true);
      }
    } catch (err) {
      setError(String(err));
    }
  };

  return (
    <Panel title="Startup">
      <div className="au-settings-field--row">
        <label htmlFor="autostart-toggle">Launch Arcane Uplink at login</label>
        <input
          id="autostart-toggle"
          type="checkbox"
          checked={enabled ?? false}
          disabled={enabled === null}
          onChange={() => void toggle()}
        />
      </div>
      {error && <Badge tone="danger">{error}</Badge>}
    </Panel>
  );
}
