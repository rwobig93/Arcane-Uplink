# Windows packaging (item 4-1)

Produces an unsigned NSIS installer for Arcane Uplink: the Tauri UI plus the
`uplink-agent` Windows Service, with correct install/upgrade/uninstall
lifecycle, ProgramData ACLs and ICMP firewall rules. See
`temp/finished/4-1-windows-packaging-signing.md` (or `temp/todo/` if still
in progress) for the full plan this implements.

## WiX vs NSIS

**Decision: NSIS.** Tauri's bundler supports both WiX (MSI) and NSIS; this
project uses NSIS because:

- Tauri's NSIS support exposes `installerHooks` - a single `.nsh` file of
  NSIS macros (`NSIS_HOOK_{PRE,POST}{INSTALL,UNINSTALL}`) spliced into the
  bundler's generated installer script. This is enough to drive service
  registration, ACLs and firewall rules from plain PowerShell without
  hand-authoring a full custom `.wxs`/WiX-extension installer definition.
- The service/ACL/firewall logic itself lives in PowerShell
  (`scripts/*.ps1`), not NSIS or WiX XML, so the choice mostly comes down to
  "which orchestrator", and NSIS's hook model is the lighter-weight one for
  that shape of work.

Do not mix WiX and NSIS. If a future need (e.g. enterprise MSI deployment
via GPO) requires WiX, that should replace this NSIS setup, not run
alongside it.

## How it fits together

```
ui/src-tauri/tauri.windows.conf.json   - bundle.windows.nsis config, points
                                          at hooks.nsh; bundle.resources
                                          stages scripts/*.ps1 into the
                                          installer; bundle.externalBin
                                          embeds the agent binary
packaging/windows/hooks.nsh            - NSIS_HOOK_* macros; orchestrates,
                                          owns the ProgramData-removal prompt
packaging/windows/scripts/common.ps1   - shared constants (service name,
                                          agent exe name, firewall rule
                                          definitions, secure-directory SDDL)
packaging/windows/scripts/
  preinstall-stop-service.ps1          - PREINSTALL: stop existing service
  postinstall.ps1                      - POSTINSTALL: ProgramData ACLs,
                                          register/reconfigure service
                                          (delayed-auto-start, failure
                                          recovery), firewall rules
  preuninstall.ps1                     - PREUNINSTALL: stop/remove service,
                                          remove firewall rules
packaging/windows/dev-keys/            - throwaway local minisign keypair
                                          for updater testing (gitignored)
```

At build time, Tauri's NSIS bundler places `bundle.resources` under
`$INSTDIR\resources\...` and `bundle.externalBin` sidecars directly under
`$INSTDIR\` (with a `-<target-triple>` suffix Tauri requires) - the two
therefore end up in different subtrees of the install directory. Every
script/hook path in this directory already accounts for that; keep it that
way if either configuration changes.

## Service registration

The agent binary already knows how to install/uninstall itself as a
LocalSystem service (`uplink-agent.exe install [--start]` /
`uplink-agent.exe uninstall`, in
`crates/uplink-agent/src/service_windows.rs`, also used by
`cargo xtask agent-install`/`agent-uninstall` for local dev). `postinstall.ps1`
calls `install` for a fresh install (skipped on upgrade, since the service
already exists) and then layers on two things the `windows-service` 0.8
crate does not expose:

- **Delayed auto-start**: `sc.exe config <name> start= delayed-auto`.
- **Failure recovery**: `sc.exe failure <name> reset= 86400 actions=
  restart/60000/restart/60000/restart/60000` - restart on crash, up to 3
  times per day, with a 60s delay.

`preuninstall.ps1` calls `uninstall`, which stops (polling for
`SERVICE_STOPPED`) and deletes the service.

## ProgramData ACLs

`postinstall.ps1` creates `%ProgramData%\ArcaneUplink` (if missing) with an
explicit, protected DACL owned by `BUILTIN\Administrators`: SYSTEM and
Administrators get full control only, no other principal, all inherited by
children (review finding M1/F5 - a prior Built-in Users read+execute ACE let
any local user read the monitoring database and logs straight off disk,
bypassing the IPC tier check). This is deliberately identical to the DACL the agent
enforces on its own subdirectories at runtime
(`crates/uplink-agent/src/secure_dir.rs` `SECURE_DIRECTORY_SDDL`) - the agent
quarantines (renames aside) any directory it doesn't trust the owner of, so
the installer must produce a directory owned by SYSTEM or Administrators, not
whichever user account happened to run the (elevated) installer. The two
SDDL strings (`packaging/windows/scripts/common.ps1` `$SecureDirectorySddl`
and the Rust constant) must be kept in sync if either changes.

The installer only creates the top-level directory; the agent itself creates
and secures its own subdirectories (e.g. `logs`) on first start.

## Firewall rules

Four inbound rules, one per ICMP type/version (`common.ps1` `$FirewallRules`),
scoped to the agent executable via `program=`:

| Rule | Protocol |
|---|---|
| ICMPv4 Time Exceeded | `icmpv4:11,any` |
| ICMPv4 Destination Unreachable | `icmpv4:3,any` |
| ICMPv6 Time Exceeded | `icmpv6:3,any` |
| ICMPv6 Destination Unreachable | `icmpv6:1,any` |

These permit the replies traceroute/reachability probing (item 2-6) depends
on. `postinstall.ps1` adds them (delete-then-add, so re-running on upgrade
never duplicates); `preuninstall.ps1` removes them. LocalSystem already has
the privileges needed for the underlying raw ICMP operations, so no
"Performance Log Users" group membership is needed.

## Unsigned builds

**Decision (2026-09-13): builds are unsigned.** No code-signing budget
exists yet. Consequences and mitigations, all shipped by this item or its CI
workflow:

- Users see SmartScreen's "Windows protected your PC / unknown publisher"
  warning on first run of a freshly downloaded build. This is not a bug to
  fix here - only to document and mitigate. Tell users, in the project's
  install guidance, to use "More info -> Run anyway" and to verify the
  checksum/attestation first if they want assurance beyond SmartScreen.
- SHA-256 checksums are published alongside every release artifact
  (`cargo xtask checksums`, `.gitlab/ci/release-pipeline.yml`).
- GitLab SLSA artifact metadata is generated for every artifact
  (`RUNNER_GENERATE_ARTIFACTS_METADATA`); verify through the GitLab UI or API.
- Unsigned executables with ETW/raw-network behavior carry a higher Defender
  false-positive risk. If Defender flags a release, submit it via the
  [Microsoft Defender Security Intelligence (WDSI) file-submission
  portal](https://www.microsoft.com/en-us/wdsi/filesubmission) - this is a
  manual, per-release step to run alongside publishing, not automated in CI.
- Avoid packers/obfuscation (increases heuristic false-positive risk) and
  keep the product name/publisher metadata stable across releases (Tauri's
  `publisher` bundle config defaults to the second segment of the app
  `identifier`, `dev.arcaneuplink.app` -> `arcaneuplink`; do not change the
  identifier casually) so reputation, once it starts accruing, isn't reset.
- Code signing remains deferred - no signing job exists yet in the GitLab CI
  pipeline. Do not wire real credentials until a signing option below is
  actually adopted.

### Future signing options (revisit post-release)

- **SignPath Foundation** free OV code signing for OSI-licensed OSS
  projects. Preconditions: OSI-approved licence with no commercial
  dual-licensing, no proprietary components, actively maintained, already
  publicly released, documented functionality on the download page. Apply
  after the first public release, not before.
- **Microsoft Artifact Signing** (Basic tier, $9.99/mo) once budget exists.

### Winget (optional follow-up)

Unsigned installers are accepted by `winget`, but submissions go through
community validation and Defender scanning. Treat a winget manifest as a
nice-to-have, not a blocker.

## Updater signing (minisign)

Independent of code signing: Tauri's updater signs its own update manifest
with a free minisign keypair, unrelated to Authenticode. The GitLab CI release
pipeline passes `TAURI_SIGNING_PRIVATE_KEY` / `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`
(from repo secrets) to `pnpm tauri build`. `packaging/windows/dev-keys/` holds
a throwaway keypair for local updater testing only - CI never reads it and it
is never a real release key (see its `.gitignore` comment).

**Not yet functional** - flagged as a follow-up, not fixed by this item:
the `TAURI_SIGNING_PRIVATE_KEY*` secrets do not exist yet, and
`ui/src-tauri/tauri.conf.json` has no `plugins.updater` configuration or
`tauri-plugin-updater` dependency at all, so there is currently no public key
for the CLI to sign against. Wiring the updater plugin itself belongs to
whichever item owns the app shell (`ui/src-tauri` per
`docs/architecture/contracts.md` - item 1-5); once it exists, generate the
real keypair (`pnpm tauri signer generate`), store the private key/password
as the two secrets above, and put the printed public key in
`plugins.updater.pubkey`.

## In-app update (item 12-3)

The agent service installs verified updates itself
(`crates/uplink-agent/src/updates/install_windows.rs`):

- Packages are staged in `%ProgramData%\ArcaneUplink\updates\` (SYSTEM +
  Administrators only), re-hashed through a deny-write handle and launched
  while that handle is held, as `<setup>.exe /S /UPDATE`, detached from the
  service (`DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP |
  CREATE_BREAKAWAY_FROM_JOB`)
- `/S` skips every page, so the old uninstaller never runs and files are
  overwritten in place; `/UPDATE` skips the WebView2 bootstrapper and the
  desktop/start-menu shortcut re-creation. `/R` is not used - the agent
  relaunches the UI into the right user sessions itself
- PREINSTALL stops the service (this ends the old agent), the template then
  kills any `uplink-ui.exe` still running (the UI normally exits on its own
  when the agent announces `Installing`), POSTINSTALL restarts the service
- Every hook `MessageBox` carries `/SD`: without it NSIS shows the dialog
  even in a silent run, which as SYSTEM in session 0 blocks the installer
  forever
- A detached PowerShell watchdog waits for the installer and starts the
  service again if the installer ended with it stopped (aborted after
  PREINSTALL)
- Before announcing `Installing` the agent writes `relaunch.json` (session
  ids + user SIDs, never a path) to the staging directory; the new agent
  relaunches the installed `uplink-ui.exe` into those sessions for the same
  user and deletes the marker. Markers older than 1 hour are ignored

## Local development

Because `tauri.windows.conf.json` declares
`bundle.externalBin: ["binaries/uplink-agent"]`, the Tauri CLI expects
`ui/src-tauri/binaries/uplink-agent-x86_64-pc-windows-msvc.exe` to exist
before it will run `tauri dev` or `tauri build` on Windows.
`cargo xtask stage-sidecar` builds `uplink-agent` and copies it to that
expected name (host triple by default; `--release`/`--target <triple>` for a
release build or a different triple); `cargo xtask lint`/`test`/`dev`/`build`
already call it first, so this only needs running by hand before a plain
`pnpm tauri dev`/`pnpm tauri build` invoked directly from `ui/`.

## Known follow-ups

- The Tauri updater plugin/config is not wired up yet (see "Updater signing"
  above) - the CI signing step is a no-op until it is.
- The scripted clean-VM install/upgrade/uninstall test and the Defender
  clean-scan check (plan success criteria) require an actual Windows VM/
  elevated service install and have not been run in this session - see the
  completion report.
