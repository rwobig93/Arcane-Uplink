// Forwards console.error/warn and uncaught errors to the Rust host's
// `client_log` command so they land in results/client.log. The built app
// has no reliably-attached console/devtools when launched unattended for
// measurement, so this is the only way to see JS-side failures after the
// fact. No-ops outside Tauri (plain-browser dev mode).

async function send(level: string, message: string): Promise<void> {
  // Note: Tauri v2 only injects `window.__TAURI__` when `app.withGlobalTauri`
  // is set (it isn't here) - `@tauri-apps/api`'s `invoke` itself is the
  // reliable Tauri-context check; it rejects harmlessly in plain-browser
  // dev mode, which the catch below swallows.
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("client_log", { level, message });
  } catch {
    // Best-effort only - never throw from the logger itself.
  }
}

export function installClientLogForwarding(): void {
  const origError = console.error.bind(console);
  console.error = (...args: unknown[]) => {
    origError(...args);
    void send("error", args.map(String).join(" "));
  };

  window.addEventListener("error", (e) => {
    void send("error", `window.onerror: ${e.message} @ ${e.filename}:${e.lineno}:${e.colno}`);
  });
  window.addEventListener("unhandledrejection", (e) => {
    void send("error", `unhandledrejection: ${String(e.reason)}`);
  });

  void send("info", "client log forwarding installed");
}
