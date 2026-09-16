import { Badge, Panel } from "../../design";
import { useSyncCloseToTray } from "../../app/shell/useSyncCloseToTray";
import { useUiStore } from "../../app/store/uiStore";

/**
 * Close-to-tray preference, gated on tray availability per plan step 7:
 * never enabled while no tray was created, and only takes effect after the
 * user explicitly confirms they can actually see the icon (tray creation
 * succeeding is not the same as the icon being visible - see
 * `ui/src-tauri/src/tray.rs`'s module doc, especially the GNOME/AppIndicator
 * caveat).
 */
export function CloseToTraySection() {
  const { trayCreated } = useSyncCloseToTray();
  const closeToTrayEnabled = useUiStore((s) => s.closeToTrayEnabled);
  const setCloseToTrayEnabled = useUiStore((s) => s.setCloseToTrayEnabled);
  const trayVisibleConfirmed = useUiStore((s) => s.trayVisibleConfirmed);
  const setTrayVisibleConfirmed = useUiStore((s) => s.setTrayVisibleConfirmed);

  if (trayCreated === false) {
    return (
      <Panel title="System tray">
        <Badge tone="warning">No tray icon available</Badge>
        <p className="au-settings-hint">
          A tray icon could not be created on this system. Closing the window will quit the app; it
          will never be minimised to an inaccessible tray.
        </p>
      </Panel>
    );
  }

  return (
    <Panel title="System tray">
      <div className="au-settings-field--row">
        <label htmlFor="tray-visible-confirm">I can see the Arcane Uplink tray icon</label>
        <input
          id="tray-visible-confirm"
          type="checkbox"
          checked={trayVisibleConfirmed}
          disabled={trayCreated === null}
          onChange={(e) => setTrayVisibleConfirmed(e.target.checked)}
        />
      </div>
      <p className="au-settings-hint">
        On GNOME Wayland, the tray icon only appears with the "AppIndicator and KStatusNotifierItem
        Support" GNOME Shell extension installed - this is a desktop environment limitation, not
        something this app can fix. Confirm visibility before enabling close-to-tray below, or you
        may be unable to reopen the window.
      </p>
      <div className="au-settings-field--row">
        <label htmlFor="close-to-tray-toggle">
          Close button minimises to tray instead of quitting
        </label>
        <input
          id="close-to-tray-toggle"
          type="checkbox"
          checked={closeToTrayEnabled}
          disabled={!trayVisibleConfirmed}
          onChange={(e) => setCloseToTrayEnabled(e.target.checked)}
        />
      </div>
    </Panel>
  );
}
