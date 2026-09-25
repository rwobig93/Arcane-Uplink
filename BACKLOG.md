# Backlog

Open, unscheduled items - not a sprint board. One line per item:

`- [ ] <title> - <why it matters> (area: <name>, priority: high|medium|low)`

Deferred-by-decision items are listed separately below, not as new work. In-flight and queued work lives in `temp/todo/`.

## Open items

- [ ] Measure widget performance budgets on the agent route and in `always-on-top`/`on-desktop` modes - the existing pass (item 8-3) only covered the in-process fallback feed in `window` mode (area: ui-widgets, priority: medium)
- [ ] Verify dual-GPU VRAM collection on real multi-adapter hardware - currently covered by unit tests only, since the development machine's second adapter is the software render driver (area: resources-windows, priority: medium)
- [ ] Restructure resources sparkline history so a stat-tile ring re-renders only on its own value change - `useSparklineBuffer` needs every 1 Hz tick, so `ResourceRing`'s memoisation comparator (13-6) must include `ts` and therefore cannot skip a genuine tick's re-render, only renders that happen without a new tick (area: ui-resources, priority: low)
- [ ] Prove the deb/rpm upgrade restart (13-3) against a real cross-version upgrade - scriptlet-level contract is proven by `packaging/linux/scriptlet-upgrade-test.sh` (builds throwaway v1/v2/v3 packages, runs real dpkg/rpm upgrades in privileged containers), but the real `packaging/linux/test-matrix.sh` still needs Linux-built deb/rpm bundles from `cargo xtask build` + `pnpm tauri build`, and the restart contract remains unproven against the real agent binary and `Type=notify` unit (area: packaging-linux, priority: medium)
- [ ] On both deb and rpm, `systemctl enable` runs on every upgrade, not just first install - an admin who deliberately ran `systemctl disable` gets the unit re-enabled by the next upgrade; pre-existing, symmetric, deliberately left alone by 13-3 as an unrequested behaviour change (area: packaging-linux, priority: low)
- [ ] Document agent coupling and fallback behavior in README and CONTRIBUTING - UI silently falls back when no agent is reachable; RELEASE builds require SYSTEM/Administrators agent; manual testing against console-mode agent requires DEBUG build - these couplings must be documented to avoid broken testing (area: docs, priority: medium)
- [ ] Add unified full-verification entry point (xtask arm or `scripts/` script) for end-of-phase sweep - currently `cargo xtask lint`, `cargo xtask typecheck`, `cargo xtask gen-ts --check`, `cargo test --workspace`, `pnpm --dir=ui vitest run`, `scripts/perf/tests/Run-PesterTests.ps1`, `python scripts/ci/check-gitlab-ci.py`, Linux clippy for BOTH `uplink-agent` and `uplink-ui` via `cargo xtask docker-cargo`/`docker-cargo-ui`, and `packaging/linux/verify-units.sh` must be run manually and retyped each phase; the slow and easy-to-forget steps (Linux clippy and packaging) are skipped most often; a single pass/fail summary would ensure consistent coverage and prevent skips (area: tooling, priority: medium)
- [ ] Detect a non-durable `localStorage` on Linux/WebKitGTK - item 14-19's detector reads LevelDB's own `Corruption:` line out of the WebView2 profile, which does not exist under WebKitGTK, so a Linux profile always reports `unknown` and the user is never told; the engine-agnostic fallback is the launch-id sentinel probe rejected in 14-19 Decision 5 (costs a launch cycle to notice and adds a `localStorage` writer, so it is only worth building once an equivalent Linux failure is actually observed) (area: ui-shell, priority: low)

- [ ] Clamp widget-side `setMinSize` values host-side - item 14-18's `core:window:allow-set-min-size` grant lets a widget window call `getCurrentWindow().setMinSize(...)` directly through Tauri's core window plugin, which bypasses the `WidgetGeometry::clamped` validation in `ui/src-tauri/src/widgets/config.rs` (that only runs on the `require_main`-gated `widgets_set_settings` path); the grant itself is sound and least-privilege - scoped to `windows: ["widget-*"]`, never granted to `main`, and a window plugin command can only target the invoking webview, so the blast radius is a widget imposing an absurd floor on its own window - reviewed and kept by explicit user decision 2026-09-24 (area: ui-widgets, priority: low)

- [ ] Byte-unit labels are inconsistent across the UI: `installs/lib/formatSize.ts`, `network/components/EndpointsTable.tsx`, `network/components/LiveAppTable.tsx`, `network/components/HostAggregateView.tsx` and `resources/components/ProcessTable.tsx` all divide by 1024 but label the result KB/MB/GB, while `widgets/lib/tiles.ts` correctly says GiB and `overview/lib/tiles.ts` has a `formatGiB` that emits the string "GB" despite its own name - item 17-4 introduced correct MiB labels for the resources history charts only; rename the rest to binary names in one focused pass (area: ui, priority: low)
- [ ] Native file drop is unavailable in the `main` window: item 17-5 set `dragDropEnabled: false` so HTML5 drag-and-drop reaches the webview for tile reordering, and the two are mutually exclusive per Tauri window - if native file drop is ever wanted, that key must come back out and `TileSettingsEditor` reordering must be rewritten on pointer events first (see `ui/README.md` "Configuration notes") (area: ui-widgets, priority: low)

- [ ] Validate `Rule::MetricThreshold.series` on the agent - `UpsertRule` (`crates/uplink-agent/src/alerts/service.rs`) merges and saves the series string with no format or allowlist check, unlike `UpsertChannel` which does check its destination; the engine matches with a case-sensitive `==` against the sampled series name, so a typo'd series silently never fires and nothing reports it anywhere - item 17-6 made the UI assist with a searchable list plus a "not currently reporting" warning, but deliberately does not block an arbitrary string because a legitimate series may not have sampled yet; a real fix changes agent behaviour and needs its own item (area: alerts, priority: medium)

## Deferred by explicit user decision

- item 4-1: Windows installer/signing work - detailed plan file was purged; the decision stands
- item 5-3: Per-app firewall - detailed plan file was purged; the decision stands

## Needs the user

These cannot be automated and need a human:

- Tray left-click-shows / right-click-menu behaviour needs a human clicking the real tray icon
- Widget small-height layout was verified by rendering the CSS in a browser, not inside a real widget window
- The full user-only validation list is no longer recorded anywhere (it lived in a deleted plan file); the remaining known items recoverable from context are: widget performance budgets on the agent route and in `always-on-top`/`on-desktop` modes, dual-GPU VRAM collection on real multi-adapter hardware, and item 12-8's end-to-end update validation on a VM
