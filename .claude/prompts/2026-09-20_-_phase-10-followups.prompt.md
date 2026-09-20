Follow the delegation policy in CLAUDE.md and .claude/agents/orchestrator.md.

Agents must prove their work; data outranks the brief.
- Check agents' claims. Report only counts and ids you derived yourself.
- When a brief's specifics conflict with source data or the live API, the data wins: verify, act on that, report the discrepancy.
- Give parallel subagents non-overlapping files; if actions overlap a file, state the overlap and the context to look for.

**Phase:** 9 is closed (21 reported UI defects fixed, commit `a72dde0`). No phase is open - this session starts phase 10 from the backlog.
**Goal:** close the correctness and coverage gaps phase 9 exposed, before adding features.

**Read first:** `BACKLOG.md`, `.claude/memories/repo/library-gotchas.md`, `.claude/memories/repo/driving-the-app.md`, `temp/finished/9-0-overview.md` (phase 9 outcomes and carry-forward), `temp/handoff.md` (user-only validation list).

**Plan before implementing.** Write `temp/todo/10-*.md` items plus `00-overview.md` in the house format, then implement.

**Launch concurrently (non-overlapping files):**
1. `ui/src/features/network/components/LiveAppTable.tsx` - columns at lines 81, 89, 97 use the whole-row accessor anti-pattern that made the Installs size column a no-op sort (see 9-2's fix in `InventoryTable.tsx` for the shape). Verify the columns are actually unsortable before changing them, and add a test that fails against the current code.
2. `ui/src-tauri/` ACL coverage - `core:window` plugin permissions in `capabilities/widgets.json` are covered only by `widgets::scope::tests::widget_capability_is_least_privilege`. `tests/command_acl.rs` and `scripts/Test-UiCommandAcl.ps1` both ignore them. Decide whether that single point of coverage is sufficient and close the gap or document why not.
3. Missing-asset visibility - Tauri answers any missing asset with `index.html` at HTTP 200, which hid the MapLibre worker failure indefinitely. Evaluate a `register_uri_scheme_protocol` or web-resource hook that fails loudly for a missing `/assets/*`. This is a design call: report the trade-off rather than forcing a fix.
4. `scripts/perf/` - promote the session's scratch CDP driver into a committed helper alongside `Measure-WidgetPerf.ps1`'s `WebViewDevTools`, so driving the app under CDP is not rebuilt each time. Follow the existing Pester conventions; `cargo xtask test` already runs that suite.

**Deferred, do not start:** `temp/deferred/` (Windows installer/signing, per-app firewall) - both by explicit user decision.

**Needs the user, not an agent:** tray left-click-shows / right-click-menu on a real tray icon; the widget small-height layout inside an actual widget window; widget budgets on the agent route (agent installed as a service, harness run non-elevated) and in `always-on-top` / `on-desktop` modes; dual-GPU VRAM on real dual-GPU hardware.

**Key context:** `cargo xtask lint` and `cargo xtask test` both exit 0 at `a72dde0` - keep them there. Tests must be revert-checked. Unknown is `None`/"-", never 0 and never a pass. Nothing has been pushed.
