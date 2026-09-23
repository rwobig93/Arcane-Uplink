# Backlog

Open, unscheduled items - not a sprint board. One line per item:

`- [ ] <title> - <why it matters> (area: <name>, priority: high|medium|low)`

Deferred-by-decision items live in `temp/deferred/` and are listed separately below, not as new work. See `temp/handoff.md` for in-flight and queued work, and `temp/finished/00-overview.md` for what is already done.

## Open items

- [ ] Measure widget performance budgets on the agent route and in `always-on-top`/`on-desktop` modes - the existing pass (item 8-3) only covered the in-process fallback feed in `window` mode (area: ui-widgets, priority: medium)
- [ ] Verify dual-GPU VRAM collection on real multi-adapter hardware - currently covered by unit tests only, since the development machine's second adapter is the software render driver (area: resources-windows, priority: medium)
- [ ] Several phase 9-12 plan files are permanently lost - `temp/finished/9-10-effects-layer-forced-reflow.md`, `temp/finished/9-11-gpu-vram-and-resets.md`, and the rest of phase 9's plan files were deleted from the gitignored `temp/` tree and could not be recovered from git history or any transcript during phase 13; the described work is still in the codebase (verified against source), but its original plan/completion record is gone for good - no note can be added to a file that no longer exists (area: docs, priority: low)
- [ ] Restructure resources sparkline history so a stat-tile ring re-renders only on its own value change - `useSparklineBuffer` needs every 1 Hz tick, so `ResourceRing`'s memoisation comparator (13-6) must include `ts` and therefore cannot skip a genuine tick's re-render, only renders that happen without a new tick (area: ui-resources, priority: low)
- [ ] Decide whether completed plan files should live somewhere tracked - `temp/` is gitignored, so a deleted `temp/finished/*.md` is unrecoverable (see the phase 9-12 item above, which already happened) (area: process, priority: medium)
- [ ] Prove the deb/rpm upgrade restart (13-3) against a real cross-version upgrade - scriptlet-level contract is proven by `packaging/linux/scriptlet-upgrade-test.sh` (builds throwaway v1/v2/v3 packages, runs real dpkg/rpm upgrades in privileged containers), but the real `packaging/linux/test-matrix.sh` still needs Linux-built deb/rpm bundles from `cargo xtask build` + `pnpm tauri build`, and the restart contract remains unproven against the real agent binary and `Type=notify` unit (area: packaging-linux, priority: medium)
- [ ] On both deb and rpm, `systemctl enable` runs on every upgrade, not just first install - an admin who deliberately ran `systemctl disable` gets the unit re-enabled by the next upgrade; pre-existing, symmetric, deliberately left alone by 13-3 as an unrequested behaviour change (area: packaging-linux, priority: low)

## Deferred by explicit user decision (see `temp/deferred/`)

- Windows installer/signing work - `temp/deferred/4-1-windows-packaging-signing.md`
- Per-app firewall - `temp/deferred/5-3-per-app-firewall.md`

## Needs the user

These cannot be automated and need a human:

- Tray left-click-shows / right-click-menu behaviour needs a human clicking the real tray icon
- Widget small-height layout was verified by rendering the CSS in a browser, not inside a real widget window
- The long-standing user-only validation list is recorded in `temp/finished/13-0-overview.md` under "Needs the user" - see that section for remaining items
