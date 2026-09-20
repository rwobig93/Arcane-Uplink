# Backlog

Open, unscheduled items - not a sprint board. One line per item:

`- [ ] <title> - <why it matters> (area: <name>, priority: high|medium|low)`

Deferred-by-decision items live in `temp/deferred/` and are listed separately below, not as new work. See `temp/handoff.md` for in-flight and queued work, and `temp/finished/00-overview.md` for what is already done.

## Open items

- [ ] Own or configure Tauri's asset-protocol `index.html` fallback - `AppManager::get_asset` answers any missing asset with the SPA HTML at HTTP 200, which silently masked the MapLibre worker for a long time (item 9-6) and will mask the next missing file the same way (area: ui-tauri, priority: high)
- [ ] Fix the whole-row accessor anti-pattern in `ui/src/features/network/components/LiveAppTable.tsx:81,89,97` - the same pattern made the Installs size column unsortable (fixed in 9-2); these Live columns are probably unsortable too and no user has reported it yet (area: ui-network, priority: medium)
- [ ] Add `core:window` plugin permission coverage to `ui/src-tauri/tests/command_acl.rs` or `scripts/Test-UiCommandAcl.ps1` - an accidental over-grant in `capabilities/widgets.json` is currently caught only by `widgets::scope::tests::widget_capability_is_least_privilege`, a single point of coverage (area: ui-tauri, priority: medium)
- [ ] Reduce the 1 Hz React snapshot commit cost (1.6-2.9 ms plus a MajorGC roughly every 10s) by memoising snapshot-derived props so the per-core heatmap and stat tiles only re-render on their own values - currently fits inside the frame budget with ~14ms spare, but could regress on a slower machine (area: ui-resources, priority: low)
- [ ] Measure widget performance budgets on the agent route and in `always-on-top`/`on-desktop` modes - the existing pass (item 8-3) only covered the in-process fallback feed in `window` mode (area: ui-widgets, priority: medium)
- [ ] Add a completion note to `temp/finished/9-10-effects-layer-forced-reflow.md` and `temp/finished/9-11-gpu-vram-and-resets.md` - both contain only their original plan text, unlike the other phase 9 items (area: docs, priority: low)
- [ ] Verify dual-GPU VRAM collection on real multi-adapter hardware - currently covered by unit tests only, since the development machine's second adapter is the software render driver (area: resources-windows, priority: medium)
- [ ] Promote a reusable CDP driver into scripts/perf - driving the running app under WebView2 CDP was rebuilt from scratch three times this session and the working version only ever lived in a scratchpad, so every runtime diagnosis pays that cost again (area: scripts/perf, priority: medium)

## Deferred by explicit user decision (see `temp/deferred/`)

- Windows installer/signing work - `temp/deferred/4-1-windows-packaging-signing.md`
- Per-app firewall - `temp/deferred/5-3-per-app-firewall.md`

## Needs the user

These cannot be automated and need a human:

- Tray left-click-shows / right-click-menu behaviour needs a human clicking the real tray icon
- Widget small-height layout was verified by rendering the CSS in a browser, not inside a real widget window
- The long-standing user-only validation list is already recorded in `temp/handoff.md` under "Needs the user" - see that file rather than duplicating it here
