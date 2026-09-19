import { Panel } from "../../../design";

export interface KeepOpenSectionProps {
  /** `null` while the config is loading. */
  enabled: boolean | null;
  hidden: boolean;
  onChange: (enabled: boolean) => void;
}

/** "Keep widgets open when the main window is closed" (default on), stored in the widget config file. */
export function KeepOpenSection({ enabled, hidden, onChange }: KeepOpenSectionProps) {
  return (
    <Panel title="Behaviour">
      <div className="au-widgets__row">
        <input
          id="widgets-keep-open"
          type="checkbox"
          checked={enabled ?? true}
          disabled={enabled === null}
          onChange={(event) => onChange(event.target.checked)}
        />
        <label htmlFor="widgets-keep-open">Keep widgets open when the main window is closed</label>
      </div>
      <p className="au-widgets__hint">
        Applies when the main window is closed to the tray. When off, widgets hide with it and come
        back when it is shown. Quitting the app always closes widgets
      </p>
      {hidden && (
        <p className="au-widgets__hint">Widgets are hidden from the tray menu (Show widgets)</p>
      )}
    </Panel>
  );
}
