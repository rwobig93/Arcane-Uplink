import { Badge, EmptyState, Panel } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { WIDGET_MODE_LABELS, type ModeInfo, type WidgetMode, type WidgetView } from "../lib/types";
import type { WidgetTypeRegistry } from "../registry";
import { ModeSelect } from "./ModeSelect";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

export interface WidgetListSectionProps {
  widgets: WidgetView[];
  modes: ModeInfo[];
  registry: WidgetTypeRegistry;
  busy: boolean;
  /** The page's single live feed snapshot, forwarded to every settings editor as
   * `driveSnapshot` (17-8) - see `WidgetSettingsEditorProps`'s doc. */
  driveSnapshot: ResourceSnapshot | null;
  onSetOpen: (id: string, open: boolean) => void;
  onSetMode: (id: string, mode: WidgetMode) => void;
  onSetSettings: (id: string, settings: unknown) => void;
  onRemove: (id: string) => void;
}

export function WidgetListSection({
  widgets,
  modes,
  registry,
  busy,
  driveSnapshot,
  onSetOpen,
  onSetMode,
  onSetSettings,
  onRemove,
}: WidgetListSectionProps) {
  if (widgets.length === 0) {
    return (
      <Panel title="Your widgets">
        <EmptyState
          title="No widgets yet"
          description="Add one above to place it on your desktop"
        />
      </Panel>
    );
  }

  return (
    <Panel title="Your widgets">
      <ul className="au-widgets__list">
        {widgets.map((widget, index) => {
          const type = registry.get(widget.kind);
          const Editor = type?.SettingsEditor;
          const label = type ? `${type.label} ${index + 1}` : `Unknown type "${widget.kind}"`;
          return (
            <li key={widget.id} className="au-widgets__item" aria-label={label}>
              <div className="au-widgets__row">
                <span className="au-widgets__item-title">{label}</span>
                <Badge tone={widget.open ? "success" : "neutral"}>
                  {widget.open ? "Open" : "Closed"}
                </Badge>
                {widget.effectiveMode && widget.effectiveMode !== widget.mode && (
                  <Badge tone="warning">
                    Running as {WIDGET_MODE_LABELS[widget.effectiveMode]}
                  </Badge>
                )}
              </div>
              {widget.modeNote && <p className="au-widgets__hint">{widget.modeNote}</p>}
              <div className="au-widgets__row">
                <label htmlFor={`widget-mode-${widget.id}`}>Mode</label>
                <ModeSelect
                  id={`widget-mode-${widget.id}`}
                  value={widget.mode}
                  modes={modes}
                  disabled={busy}
                  onChange={(mode) => onSetMode(widget.id, mode)}
                />
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => onSetOpen(widget.id, !widget.open)}
                >
                  {widget.open ? "Close" : "Open"}
                </button>
                <button type="button" disabled={busy} onClick={() => onRemove(widget.id)}>
                  Remove
                </button>
              </div>
              {Editor && (
                <Editor
                  widget={widget}
                  onChange={(settings) => onSetSettings(widget.id, settings)}
                  driveSnapshot={driveSnapshot}
                />
              )}
            </li>
          );
        })}
      </ul>
    </Panel>
  );
}
