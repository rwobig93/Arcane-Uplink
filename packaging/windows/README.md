# Windows packaging

Developer reference for the unsigned NSIS installer of Arcane Uplink: the
iced UI (`uplink-ui.exe`) plus the `uplink-agent` Windows Service, with
install/upgrade/uninstall lifecycle, ProgramData ACLs, ICMP firewall rules and
the Start Menu shortcut that Windows toasts need.

## Build the installer

```powershell
.\scripts\ci\Build-Windows.ps1 -DistDir dist
```

The script builds `uplink-app` and `uplink-agent` in release mode, provisions
NSIS for cargo-packager, runs `cargo packager --formats nsis` and copies the
result to `dist\arcane-uplink_<version>_windows_x86_64-setup.exe` with a
`.sha256` next to it. It needs `cargo-packager` 0.11.8 on `PATH`:

```powershell
cargo install cargo-packager --version 0.11.8 --locked
```

The raw cargo-packager output lands in `target\release\packager\`
(`uplink-ui_<version>_x64-setup.exe`).

## How it fits together

| Path | Role |
|---|---|
| `crates/uplink-app/Cargo.toml` `[package.metadata.packager]` | Product name, identifier, binaries (`uplink-ui` main, `uplink-agent`), resources (`scripts/` -> `resources\scripts`, `LICENSE`), NSIS options (`perMachine`, icon, template) |
| `packaging/windows/installer.nsi` | cargo-packager 0.11.8 default template plus the blocks marked `Arcane Uplink:` (service hooks, `/UPDATE`, `resources` cleanup) |
| `packaging/windows/scripts/common.ps1` | Shared constants: service name, agent exe name, firewall rules, secure-directory SDDL, sign-in task folder; `Remove-UplinkSignInTask` |
| `packaging/windows/scripts/preinstall-stop-service.ps1` | Stops an existing service before files are replaced |
| `packaging/windows/scripts/postinstall.ps1` | ProgramData ACLs, registers or reconfigures the service (delayed auto-start, failure recovery), firewall rules |
| `packaging/windows/scripts/preuninstall.ps1` | Stops and removes the service, removes the firewall rules and every user's sign-in task (Task Scheduler folder `\Arcane Uplink`, created by the app's "Always run as administrator") |
| `packaging/windows/tests/` | Pester specs for the scripts; kept out of `scripts/` so they are not installed |
| `packaging/windows/dev-keys/` | Throwaway local minisign keypair for updater testing (gitignored) |
| `scripts/ci/Build-Windows.ps1` | Build, NSIS provisioning, packaging, asset naming, checksum |

Installed layout (`C:\Program Files\Arcane Uplink` by default):

```text
uplink-ui.exe
uplink-agent.exe
LICENSE
THIRD_PARTY_NOTICES
uninstall.exe
resources\scripts\*.ps1
```

The agent relaunches the UI from its own directory after an in-app update
(`crates/uplink-agent/src/updates/relaunch_windows.rs`), so both exes must stay
side by side and the UI must keep the name `uplink-ui.exe`.

### Why a custom template

cargo-packager's NSIS config has no hook points apart from a section that runs
before the install section, so the default template is copied and extended.
The hook macros live inside the template because cargo-packager renders it
with handlebars into an intermediates directory before compiling, which leaves
no stable path for an `!include`. When bumping cargo-packager, diff its
`src/package/nsis/installer.nsi` against this file and re-apply the
`Arcane Uplink:` blocks.

| Hook | Runs | Does |
|---|---|---|
| `UPLINK_HOOK_PREINSTALL` | Start of the install section, before the running UI is killed and files are copied | `preinstall-stop-service.ps1` |
| `UPLINK_HOOK_POSTINSTALL` | End of the install section, after files, registry keys and shortcuts | `postinstall.ps1`; on error a `MessageBox` with `/SD IDOK` |
| `UPLINK_HOOK_PREUNINSTALL` | Uninstall, after the running UI is killed and before any file is removed | `preuninstall.ps1`, then the ProgramData prompt (default No, `/SD IDNO`) |

PowerShell is called as `$SYSDIR\WindowsPowerShell\v1.0\powershell.exe` so a
`powershell.exe` planted next to the installer or in the working directory is
never run elevated.

### Start Menu shortcut and toasts

The template creates `$SMPROGRAMS\Arcane Uplink\Arcane Uplink.lnk` (all users,
`%ProgramData%\Microsoft\Windows\Start Menu\Programs`) and stamps it with the
AppUserModelID `dev.arcaneuplink.app` through the NSIS ApplicationID plugin.
Windows drops toasts for an id without such a shortcut; the UI looks for an
`Arcane Uplink*.lnk` there before using the id
(`crates/uplink-app/src/platform/notifications/windows.rs`). The shortcut is
rewritten on every install, including silent updates.

### NSIS toolchain

cargo-packager 0.11.8 runs `%LOCALAPPDATA%\.cargo-packager\NSIS\makensis.exe`
and, if that directory is missing or incomplete, downloads NSIS 3.09. NSIS
before 3.11 is open to CVE-2025-43715 (local privilege escalation while an
installer runs as SYSTEM, which the in-app updater does).
`Build-Windows.ps1` therefore provisions that directory itself before
packaging: NSIS 3.13 from tauri-apps/binary-releases plus the ApplicationID
and nsis_tauri_utils 0.2.1 plugins cargo-packager expects, each pinned by
SHA-256. After packaging it fails the build if makensis is older than 3.11
(for example because cargo-packager replaced the directory).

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
  restart/5000/restart/60000/restart/60000` plus `sc.exe failureflag <name> 1` -
  restart after a crash or a non-zero exit. The Nth failure uses the Nth action and
  the last action repeats, so the first failure within 24 h waits 5 s and the
  second and later ones wait 60 s; the count resets after 24 h without a failure.
- **Requested restarts**: the agent does not rely on recovery for these. On a
  restart request it starts a detached PowerShell helper (`restart-helper.log` in
  the service log directory) and stops with a clean exit, so the SCM counts no
  failure; the helper waits up to 60 s for `SERVICE_STOPPED` and starts the
  service. Dev installs restart the same way. If the helper cannot start, the
  agent exits 75 and the recovery actions above apply.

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

Two inbound allow rules in the firewall group `Arcane Uplink`, scoped to the
installed agent executable on all profiles (`common.ps1`
`Set-UplinkTraceFirewallRule`):

| Rule | ICMP types |
|---|---|
| Arcane Uplink - route trace replies (ICMPv4) | 0 echo reply, 3 destination unreachable, 11 time exceeded |
| Arcane Uplink - route trace replies (ICMPv6) | 129 echo reply, 1 destination unreachable, 3 time exceeded |

TCP and UDP route traces need these replies to show transit hops and UDP
destinations. ICMP ping and ICMP traces use `IcmpSendEcho2` and do not.
`postinstall.ps1` removes the group's rules (and the names used by earlier
installers) before adding them, so upgrades never duplicate; a failure only
warns. `preuninstall.ps1` removes them.

To remove them manually, from an elevated PowerShell:

```powershell
Get-NetFirewallRule -Group 'Arcane Uplink' | Remove-NetFirewallRule
```

## In-app update

The agent service installs verified updates itself
(`crates/uplink-agent/src/updates/install_windows.rs`):

- Packages are staged in `%ProgramData%\ArcaneUplink\updates\` (SYSTEM +
  Administrators only), re-hashed through a deny-write handle and launched
  while that handle is held, as `<setup>.exe /S /UPDATE`, detached from the
  service (`DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP |
  CREATE_BREAKAWAY_FROM_JOB`)
- `/S` skips every page, so the old uninstaller never runs and files are
  overwritten in place; `/UPDATE` stops a silent run from re-creating the
  desktop shortcut. `/R` is not used - the agent relaunches the UI into the
  right user sessions itself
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

## Unsigned builds

**Decision (2026-09-13): builds are unsigned. Re-affirmed 2026-12-13 for 1.0:
no Authenticode signing, no signing job, no pipeline change.** No code-signing
budget exists. Consequences and mitigations:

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
  keep the product name/publisher metadata stable across releases
  (cargo-packager's publisher defaults to the second segment of the
  identifier, `dev.arcaneuplink.app` -> `arcaneuplink`; do not change the
  identifier casually) so reputation, once it starts accruing, isn't reset.
- Code signing is deferred past 1.0 - no signing job exists in the GitLab CI
  pipeline. Do not wire real credentials until a signing option below is
  actually adopted.

### SmartScreen guidance for users

The user-facing wording lives in `docs/user/install-windows.md` and
`docs/user/faq.md` and must stay consistent with this section:

- On "Windows protected your PC" select **More info**, then **Run anyway**;
  this only skips the reputation check.
- The integrity check is the published SHA-256 file and the minisign `.sig`
  (`packaging/updater/updater.pub`), not SmartScreen.
- The in-app updater verifies sha256 and minisign before launching the
  installer, so an unsigned installer is acceptable there by design.

### Defender submission per release

For every release, submit the setup installer to the WDSI portal above
(software developer, "not malware" analysis) and record the outcome in the
table under Known follow-ups. This is a manual step after publishing.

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

Independent of code signing: release installers are signed with a minisign
keypair for the in-app updater by `cargo xtask sign-artifacts <dir>`
(`scripts/ci/release-sign.sh`); `cargo xtask verify-signature <file>` checks
a signature. `packaging/windows/dev-keys/` holds a throwaway keypair for local
updater testing only - CI never reads it and it is never a real release key
(see its `.gitignore` comment).

## Known follow-ups

- The clean-VM install/upgrade/uninstall test requires an actual Windows VM
  with an elevated service install and has not been run yet.
- Defender clean-scan record for the release candidate installer (fill in
  one row per release; a custom scan of the setup exe, e.g. `MpCmdRun.exe
  -Scan -ScanType 3 -File <setup.exe>`, and `Get-MpComputerStatus` for the
  signature version). No row exists yet because the 1.0 candidate installer
  has not been scanned:

  | Version | Date | Defender signature version | Result |
  | --- | --- | --- | --- |
  | 1.0.0 | pending | pending | pending |
- Third-party notices (`THIRD_PARTY_NOTICES`, regenerated by `cargo xtask notices`) ship next to `LICENSE`;
  nothing else is installed at the top level.
- Install directory permissions and the finish-page launch are only verified
  on a VM: install to `C:\Tools\Arcane Uplink`, check `icacls` shows no
  Users write access (only read and execute), and confirm the finish-page
  "Run" checkbox starts `uplink-ui.exe` unelevated (Task Manager, Details,
  "Elevated: No"). `postinstall.ps1` applies the protected DACL
  (`$InstallDirectorySddl` in `common.ps1`) on every install and exits 2 if it
  cannot; the agent refuses in-app updates while its directory or
  `resources\scripts` is writable by non-administrators.
