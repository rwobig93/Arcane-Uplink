import { useEffect, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";

import "./titlebar.css";

const appWindow = getCurrentWindow();

/**
 * Custom titlebar for the frameless window (`decorations: false` in
 * `tauri.conf.json`) - drag region plus minimize/maximize/close controls,
 * since the OS no longer draws them. Every button is a real Tauri window
 * command (needs the `core:window:allow-*` capability grants added in
 * `ui/src-tauri/capabilities/default.json`).
 */
export function Titlebar() {
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    appWindow
      .isMaximized()
      .then(setMaximized)
      .catch(() => {});
    appWindow
      .onResized(() => {
        appWindow
          .isMaximized()
          .then(setMaximized)
          .catch(() => {});
      })
      .then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  return (
    <header className="au-titlebar" data-tauri-drag-region>
      <div className="au-titlebar__brand" data-tauri-drag-region>
        <span className="au-titlebar__glyph" aria-hidden="true">
          ◈
        </span>
        <span className="au-titlebar__title">Arcane Uplink</span>
      </div>
      <div className="au-titlebar__controls">
        <button
          type="button"
          className="au-titlebar__button"
          aria-label="Minimize"
          onClick={() => void appWindow.minimize()}
        >
          &#x2013;
        </button>
        <button
          type="button"
          className="au-titlebar__button"
          aria-label={maximized ? "Restore" : "Maximize"}
          onClick={() => void appWindow.toggleMaximize()}
        >
          {maximized ? "▢" : "□"}
        </button>
        <button
          type="button"
          className="au-titlebar__button au-titlebar__button--close"
          aria-label="Close"
          onClick={() => void appWindow.close()}
        >
          &#x2715;
        </button>
      </div>
    </header>
  );
}
