# Driving the running app

How to observe the running UI/agent. Ordered by what to do first; took three attempts to get right this session.

1. Launch with `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=<port>` and drive over the WebView2 CDP endpoint; `Runtime.evaluate` runs JS in the page. `scripts/perf/Measure-WidgetPerf.ps1` has the reference implementation (its `WebViewDevTools` / `FindMainWindowWebSocketUrl` helpers).
2. **Run the launcher shell NON-elevated.** WebView2 (Runtime 150+) deliberately ignores that environment variable for an elevated host process as a hardening measure - an elevated run never opens the port, no matter how long you wait.
3. A bare `cargo build -p uplink-ui` loads `http://localhost:1420` and renders an error page (no dev server running). Use `cargo build -p uplink-ui --features tauri/custom-protocol` for a debug Rust build with the production UI bundle, or `pnpm --dir ui tauri build --no-bundle` for a full release build.
4. A RELEASE build refuses a console-mode agent as untrusted - `ui/src-tauri/src/ipc/mod.rs` only allows `PrivilegedOrCurrentUser` under `debug_assertions`. For live agent data, use the debug UI build plus `target/release/uplink-agent.exe console`.
5. Check `%LOCALAPPDATA%\ArcaneUplink\logs\uplink-ui.log` first when the app behaves unexpectedly. It records startup, window create/close/destroy, close-to-tray decisions and every exit path - before this existed, "did it exit, and why" was unanswerable.
6. Real user config lives at `%APPDATA%\dev.arcaneuplink.app\widgets.json` and `tray.json`. Back them up and restore byte-identically, including on failure.
7. Use `scripts/perf/CdpDriver.psm1` (`[WebViewDevTools]::EvaluateOnMainWindow($port, $expr, $timeout)`, `LaunchWithCdp`) rather than re-deriving a driver; it refuses an elevated host and throws on a JS exception. Usage in `scripts/perf/README.md`.
