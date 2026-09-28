# Library gotchas

Hard-won facts about third-party libraries this repo uses, confirmed against the installed versions this session (not from memory). One or two lines each: the trap, then the correct usage.

## TanStack Table v9 (`@tanstack/react-table@9.2.4`)
- Column resizing lives in `columnResizingFeature`, SEPARATE from `columnSizingFeature`. Registering only the latter gives `getSize()` but `getResizeHandler`/`getCanResize`/`getIsResizing` do not exist.
- `columnResizeMode` defaults to `"onEnd"` in v9 (v8 defaulted to `"onChange"`); `getCanResize` defaults true for every column once the feature is registered.
- `columnHelper.accessor((row) => row, ...)` - returning the whole row object - silently breaks sorting. The `"auto"` sortFn sees a non-Date non-string, falls back to `sortFn_basic` (`a > b` on two objects, always false), so the sort is a silent no-op, not a visibly wrong order. Return the scalar to sort by and use `info.row.original` in the cell renderer. Pair an optional scalar with `sortUndefined: "last"` so unknown sorts last, never as 0 (`LiveAppTable.tsx`, 10-1).

## uPlot
- `redraw()` with no arguments calls `_setScale(x, scaleX.min, scaleX.max)`, re-applying whatever scale is currently set. If it runs before uPlot's microtask-deferred `_commit()` applies a pending scale, it writes `null..null`, and `setScales()`'s `if (psc.min != null)` guard then leaves the scale unranged permanently. Use `redraw(false)` for a pure repaint.
- A series that resolves to all zeros renders a 0-100 y axis (`if (minLim == maxLim && minLim == 0) maxLim = 100`). An empty-looking plot with a 0-100 axis means the series arrived zero - a data symptom, not a rendering bug.
- With no `scales.y.range`, y autoscales to the visible window's min/max, so a percentage series drifting e.g. 47.8-48.3 fills the whole chart height. Pin `range: [0, 100]` for percentage series.
- `axes: [{ show: true }]` with no `stroke` draws in uPlot's hardcoded `#000`. uPlot draws to canvas and never resolves CSS variables - pass resolved theme colours.
- The built-in legend is simultaneously the series toggles, hover time readout and per-series value readout - one element, not three - and renders in normal flow, so it will overflow a fixed-height host. `legend: { show: false }` disables it; `hooks.setLegend` still fires (gated on cursor index change, not per mousemove) so a custom readout can read `u.legend.idx`.
- Rebuilding a chart when a prop array's IDENTITY changes (not its contents) forces a full instance rebuild every render - an inline `series={[{label}]}` prop caused 300 rebuilds/minute. Key effects on a structural signature.

## MapLibre GL v6
- The worker moved to a separate ES module consumers must wire up themselves. Import `maplibre-gl/dist/maplibre-gl-worker.mjs?worker&url` (`?worker&url`, not `?url` - the worker imports a sibling shared module) and pass it to `setWorkerUrl()` before constructing any map. Vite also needs `worker: { format: "es" }` (MapLibre constructs with `{type: "module"}`).
- MapLibre only guards a synchronous throw, so a missing/broken worker fails silently - `map.on("error")` never fires, just a black canvas with no error. See `ui/src/features/network/components/mapSupport.ts`.

## Tauri 2 (`tauri` 2.11.5)
- `AppManager::get_asset` has a hard-coded fallback chain ending at `index.html`, so ANY missing asset is answered with the SPA HTML at HTTP 200, `content-type: text/html`. Not configurable, only logs at debug. Turns a missing file into a silent corrupt-script failure. Only interception points are a custom `register_uri_scheme_protocol` handler or a per-request web-resource hook. Build-time dist check is the chosen mitigation - see `BACKLOG.md`.
- `on_web_resource_request` runs AFTER asset resolution and gets the fallback response by `&mut` (`protocol/tauri.rs:188`), on WebView2 and WebKitGTK, but not under `tauri dev` (devUrl). It exists only on `WebviewBuilder`/`WebviewWindowBuilder`, never plugin/`Builder`-level, and config-declared windows are built before `setup` - the main window would need `"create": false` and a rebuild in `setup`. On Linux the first webview's `tauri` scheme handler serves every window, so the hook must go on all webviews.
- Registering a custom `"tauri"` scheme replaces the built-in one and drops the web-resource hook, configured headers and CSP; `asset_resolver()` has the same `index.html` fallback.
- `TrayIconEvent::Click { button, button_state, .. }` and `show_menu_on_left_click` are both documented "Linux: Unsupported" - never emitted there. Tray click behaviour is Windows/macOS only.
- `setPosition` only accepts a whole `Position`; there is no set-x-only command, so an x-only feature still needs the full position permission.

## Windows GPU/perf counters
- `\GPU Process Memory(*)\Dedicated Usage` is per-process; summing across processes over-reports (Microsoft docs it inflating and never correcting after a process frees GPU resources, KB4490156). Use `\GPU Adapter Memory(*)\Dedicated Usage` for an adapter-wide figure - matches Task Manager.
- DXGI `QueryVideoMemoryInfo` reports the CALLING PROCESS's video memory usage, not the adapter's total - wrong API for "how much VRAM is in use system-wide". Use only for adapter identity/capacity.
- Every adapter's PDH instance reports as `phys_0`, so keying adapters on that index merges distinct GPUs (a discrete card and the Microsoft Basic Render Driver were being summed). Key on the DXGI LUID and drop `DXGI_ADAPTER_FLAG_SOFTWARE` adapters.
- `PDH_INVALID_DATA` on a counter with no data yet is routine on the first tick and whenever an instance appears mid-window. Treating any non-success status as a hard error fails the whole tick.

## trippy-core (Windows)
- On Windows, trippy-core receives replies on a raw ICMP socket, which Windows Defender Firewall silently drops unless an inbound ICMP (echo-reply, time-exceeded) allow rule exists - every probe reads as 100% loss while `ping.exe` works. ICMP ping/trace use `IcmpSendEcho2` instead (`reachability/windows/privileged.rs`); TCP/UDP traces through trippy still need the firewall rule (20-9, https://trippy.rs/guides/windows_firewall/).

## systemd / dpkg / rpm packaging
- `systemctl try-restart` is documented as a no-op on an INACTIVE unit, so it cannot resurrect a service something already stopped. deb order on upgrade is old `prerm` -> unpack -> new `postinst configure`, so a `try-restart` in `postinst` only works if `prerm` stops the unit ONLY on `remove` (that is what `dh_installsystemd` generates at compat 10+; dpkg replaces files by `rename(2)`, so a running process safely keeps its old inode). rpm order on upgrade, verified with `rpm -Uvv` on a real 1.0.0 -> 2.0.0 upgrade, is new `%post` -> old `%preun` -> old `%postun`, so a restart in `%post` gets undone by the old `%preun`; the restart belongs in `%postun` behind `[ "$1" -ge 1 ]` (`%systemd_postun_with_restart`'s slot) and `%preun` should stop only when `$1 = 0`.

## Docker systemd test containers
- `debian:*` and `ubuntu:*` images ship NO `/sbin/init` (verified: `docker run --rm debian:13 ls /sbin/init` -> No such file), so a harness that exec's it as PID 1 can never boot. Also, `set -o pipefail` combined with `docker exec ... | grep -q` kills `docker exec` with SIGPIPE (exit 141), so readiness probes silently never succeed. On Git Bash, `MSYS_NO_PATHCONV` must be exported at FILE scope - setting it inside a function invoked via `$(...)` does not prevent docker path rewriting.

## React 19 / testing
- `React.Profiler`'s `onRender` fires for every commit that reaches its position in the tree EVEN WHEN a `React.memo` descendant bails out, so it is not a valid "did this child re-render" signal in a `rerender()` test. Use a spy on a hook the child itself calls (this repo spies on `useTheme` via its source module `design/theme/ThemeContext`, not the `design` barrel, because `Gauge`/`Panel` import it directly).

## React memoisation with IPC snapshots
- Snapshots arrive over Tauri `Channel`/`invoke` as a fresh JS object graph every tick, so EVERY nested array/object is a new reference each tick and a plain `React.memo(Component)` is a guaranteed no-op - it needs a custom value-comparing comparator or primitive props.

## pnpm 10 on this Windows host
- `pnpm --dir ui <cmd>` (space form) fails with `ERR_PNPM_RECURSIVE_EXEC_FIRST_FAIL Command "ui" not found`; the equals form `pnpm --dir=ui <cmd>` works. Run it from the repo root - `cd ui` plus `--dir=ui` resolves to `ui/ui` and errors ENOENT.

## git line endings
- With `core.autocrlf=true` and index blobs already LF, `git status` can report ~1000 entries that are STAT-dirty only, not content changes - `git diff --name-only` (content-level) is the real number, and `git update-index --refresh` clears the noise non-destructively. Vite/Rollup content hashes can contain `-` (real example in this repo: `connectionStatus-C2R2G-kW.js`), so any regex parsing a chunk base name must allow it.

## Tauri window visibility
- Starting the main window `visible: false` in `tauri.conf.json` and revealing it explicitly in setup is the only flash-free way to support a start-hidden mode, but nothing ties the config to the reveal call - delete the call and the app is permanently invisible while every test still passes, so the pairing needs its own test.

## Misc
- rAF frame gating: comparing `now - last >= 1000 / maxFps` is a knife edge - at 240 Hz four vsyncs is bit-for-bit `1000/60`, and on a 60 Hz panel timestamps can land a hundredth of a millisecond under budget, halving the loop to 30 fps. Allow a small tolerance (this repo uses 1 ms, well under a quarter vsync at 240 Hz).
- `eslint-plugin-react-hooks@7`'s `react-hooks/refs` and `react-hooks/immutability` rules reject passing a ref through `cloneElement` or a render prop. A component needing a measured trigger must own the element it puts `ref` on (why `Tooltip` wraps its child in its own span).
