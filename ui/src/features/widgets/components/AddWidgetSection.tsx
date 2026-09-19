import { useState } from "react";

import { Panel } from "../../../design";
import type { ModeInfo, WidgetMode } from "../lib/types";
import type { AddWidgetRequest } from "../lib/widgetsClient";
import type { WidgetTypeDefinition } from "../registry";
import { ModeSelect } from "./ModeSelect";

export interface AddWidgetSectionProps {
  types: WidgetTypeDefinition[];
  modes: ModeInfo[];
  busy: boolean;
  onAdd: (request: AddWidgetRequest) => void;
}

export function AddWidgetSection({ types, modes, busy, onAdd }: AddWidgetSectionProps) {
  const [kind, setKind] = useState(types[0]?.kind ?? "");
  const [mode, setMode] = useState<WidgetMode>("alwaysOnTop");
  const type = types.find((t) => t.kind === kind);

  const add = () => {
    if (!type) return;
    onAdd({
      kind: type.kind,
      mode,
      width: type.defaultSize.width,
      height: type.defaultSize.height,
      settings: type.defaultSettings,
    });
  };

  return (
    <Panel title="Add widget">
      <div className="au-widgets__row">
        <label htmlFor="widgets-add-type">Type</label>
        <select id="widgets-add-type" value={kind} onChange={(e) => setKind(e.target.value)}>
          {types.map((t) => (
            <option key={t.kind} value={t.kind}>
              {t.label}
            </option>
          ))}
        </select>
        <label htmlFor="widgets-add-mode">Mode</label>
        <ModeSelect id="widgets-add-mode" value={mode} modes={modes} onChange={setMode} />
        <button type="button" disabled={busy || !type} onClick={add}>
          Add widget
        </button>
      </div>
      {type && <p className="au-widgets__hint">{type.description}</p>}
    </Panel>
  );
}
