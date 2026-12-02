# Backlog

Open, unscheduled items - not a sprint board. One line per item:

`- [ ] <title> - <why it matters> (area: <name>, priority: high|medium|low)`

Deferred-by-decision items are listed separately below, not as new work. In-flight and queued work lives in `temp/todo/`.

## Open items

- [ ] Measure widget performance budgets on the agent route and in `always-on-top`/`on-desktop` modes - the existing pass (item 8-3) only covered the in-process fallback feed in `window` mode (area: ui-widgets, priority: medium)
- [ ] Verify dual-GPU VRAM collection on real multi-adapter hardware - currently covered by unit tests only, since the development machine's second adapter is the software render driver (area: resources-windows, priority: medium)
- [ ] Prove the deb/rpm upgrade restart (13-3) against a real cross-version upgrade - scriptlet-level contract is proven by `packaging/linux/scriptlet-upgrade-test.sh` (builds throwaway v1/v2/v3 packages, runs real dpkg/rpm upgrades in privileged containers), but the real `packaging/linux/test-matrix.sh` still needs Linux-built deb/rpm bundles from `cargo xtask build --release`, and the restart contract remains unproven against the real agent binary and `Type=notify` unit (area: packaging-linux, priority: medium)
- [ ] On both deb and rpm, `systemctl enable` runs on every upgrade, not just first install - an admin who deliberately ran `systemctl disable` gets the unit re-enabled by the next upgrade; pre-existing, symmetric, deliberately left alone by 13-3 as an unrequested behaviour change (area: packaging-linux, priority: low)
- [ ] Add unified full-verification entry point (xtask arm or `scripts/` script) for end-of-phase sweep - currently `cargo xtask lint`, `cargo xtask test` (including the Pester specs), `python scripts/ci/check-gitlab-ci.py`, Linux clippy and tests for the agent and `uplink-app` via `cargo xtask docker-cargo`/`docker-cargo-ui`, and `packaging/linux/verify-units.sh` must be run manually and retyped each phase; the slow and easy-to-forget steps (Linux clippy and packaging) are skipped most often; a single pass/fail summary would ensure consistent coverage and prevent skips (area: tooling, priority: medium)

- [ ] Validate `Rule::MetricThreshold.series` on the agent - `UpsertRule` (`crates/uplink-agent/src/alerts/service.rs`) merges and saves the series string with no format or allowlist check, unlike `UpsertChannel` which does check its destination; the engine matches with a case-sensitive `==` against the sampled series name, so a typo'd series silently never fires and nothing reports it anywhere - item 17-6 made the UI assist with a searchable list plus a "not currently reporting" warning, but deliberately does not block an arbitrary string because a legitimate series may not have sampled yet; a real fix changes agent behaviour and needs its own item (area: alerts, priority: medium)

- [ ] Give `uplink-agent.exe` a version resource and an Authenticode signature, so the item 19-8 consent dialog stops reading "this app from an unknown publisher" with the program shown as a bare file name. Today a user cannot tell a genuine in-the-moment elevation prompt from an impostor raising the same one, which is the weakest part of that flow (`docs/security/privilege-boundary-review.md`, "In-the-moment elevation consent"). Needs a `FileDescription` (e.g. "Arcane Uplink elevated consent helper") via a build script, plus a code-signing certificate wired into the release pipeline - `scripts/ci/release-publish.sh` currently states outright that artifacts are not Authenticode-signed (area: security, priority: high)

- [ ] Two residuals from the item 19-8 security review (2026-09-26) are open by conscious choice. The elevated-consent audit row is logfmt with quoted fields, so it is unambiguous to a quote-aware parser but a naive regex taking the first `outcome=` still reads the wrong value out of a hostile `detail="target=x outcome=performed"`; only percent-escaping closes that, at the cost of an unreadable operator-facing log. Separately, `ConsentGate`'s reach is now correctly bounded but the audit line silently drops when `%ProgramData%\ArcaneUplink\logs` is absent or untrusted, so a console/dev-mode machine can perform approved elevated actions with no audit trail and nothing surfaces that to the user (area: security, priority: medium)

- [ ] Add a program-scoped inbound ICMP (echo-reply, time-exceeded) Windows Firewall rule for `uplink-agent.exe` in the Windows install scripts (`packaging/windows/scripts/postinstall.ps1`) so trippy TCP/UDP traces see transit hops and UDP destinations - ICMP ping/trace moved to `IcmpSendEcho2` in 20-9 and no longer need it (area: packaging-windows, priority: medium)

- [ ] GPU sampler lists "Microsoft Basic Render Driver" adapters on a host with no real GPU exposed - the software-adapter filter in `crates/uplink-collectors/src/resources/windows/gpu.rs` appears not to catch them; verify on this machine and filter them out of GPU tiles and the `gpu.util_pct` aggregate (area: resources-windows, priority: medium)

- [ ] `resources/service.rs` never caches the latest snapshot unless a subscriber exists, so every `Read Snapshot` samples on demand - cache the last sampled snapshot regardless of subscribers (area: resources, priority: low)

- [ ] Windows per-disk series are keyed by volume label (`DiskStats.name`), which can be empty or duplicated; the overview disk ring (20-2) falls back to live-only for such disks - key disk series by mount point instead (area: resources-windows, priority: low)

- [ ] Remove the now-unused in-the-moment elevation machinery - since item 20-13 the `uplink-agent elevated-consent` helper (`crates/uplink-agent/src/consent/`, its CLI subcommand and audit log) has an empty allow-list and performs nothing. The app side was deleted with the Tauri host, so nothing launches the helper any more; deleting the agent half removes the last elevated code path nothing uses (area: security, priority: medium)

- [ ] Live-verify phase 20 in the running app: 1.1.1.1 ICMP target and Incidents under `cargo xtask agent --privileged` and the installed service, no elevation prompt for targets/channels, widget double-click full width in always-on-top, home location surviving restart, 10 minutes of GPU VRAM/temp tiles without gaps, overview rings seeded on load (area: verification, priority: high)

- [ ] iced-native frame pacing measurement: the removed Measure-EffectsFramePacing (CDP) has no replacement. Add a frame-interval/vsync-cadence probe for the iced effects scene (e.g. an `UPLINK_EFFECTS_SCENE` diagnostic that logs frame intervals, or example-based capture via `chart_gallery -- --paused/--reduced`) to check the 1 s pillar commit does not disturb pacing. UI visible/hidden CPU and RSS budgets (old Measure-UiPerf rows in `docs/performance/budget-verification.md`) also lack a harness; Measure-WidgetPerf's N=0 baseline is the hidden-tray figure (area: perf, priority: medium)
- [ ] iced 0.14 buttons are not Tab-focusable - keyboard focus only reaches text inputs and the combobox, so button-only screens depend on owner-wired shortcuts; build a custom focusable button widget with a visible focus ring (area: ui-kit, priority: medium)
- [ ] Accessibility gap, accepted: iced 0.14 has no screen reader support or UI automation tree, so assistive technology sees an unlabelled surface. Mitigation is keyboard navigation and focus rings; revisit when iced ships accessibility support (area: ui, priority: low)
- [ ] Sign rpm packages with a GPG key - Fedora 45 enforces rpm signatures on `dnf install ./file.rpm`, so the unsigned rpm needs `--nogpgcheck` today (release notes carry that guidance). Provision an rpm GPG key for the `release-signing` environment and sign in `release:sign`; the updater's detached minisign `.sig` is unaffected, and its `rpm -U` fallback when dnf is absent skips the same check (area: packaging-linux, priority: medium)
- [ ] The agent exits when no CA store is present (Linux minimal images) - degrade the updater (and other TLS clients) instead of refusing to start (area: agent, priority: medium)
- [ ] Re-evaluate the `deny.toml` advisory ignores when iced 0.15 lands - the rustybuzz and ttf-parser notices come from iced 0.14's text and svg stack and may disappear with the upgrade (the zbus 5 ones also depend on `tray-icon` and `keyring`) (area: tooling, priority: low)
- [ ] Linux runtime checks that no Windows-hosted run can cover: tray via StatusNotifierItem (`ksni`) under KDE and GNOME, desktop notifications and click-through, device add/remove uevents feeding the Events page, and local UTC offset for chart time axes (labels are UTC until a local offset source exists) (area: verification, priority: medium)

## Deferred by explicit user decision

- item 4-1: Windows installer/signing work - detailed plan file was purged; the decision stands
- item 5-3: Per-app firewall - detailed plan file was purged; the decision stands

## Needs the user

These cannot be automated and need a human:

- Tray left-click-shows / right-click-menu behaviour needs a human clicking the real tray icon
- Widget window drag, resize and small-height layouts are checked in screenshots only, not by interacting with real widget windows
- The full user-only validation list is no longer recorded anywhere (it lived in a deleted plan file); the remaining known items recoverable from context are: widget performance budgets on the agent route and in `always-on-top`/`on-desktop` modes, dual-GPU VRAM collection on real multi-adapter hardware, and item 12-8's end-to-end update validation on a VM
