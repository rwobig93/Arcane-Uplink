# Linux packaging

Produces the deb, rpm and AppImage packages of the desktop UI and agent, a
Flatpak bundle of the UI, and a standalone `arcane-uplink-agent` tarball for
AppImage and Flatpak users.

## Build

Run on a Debian-based Linux host (the CI `build:linux` job runs it through
`scripts/ci/build-linux.sh`, which also renames the packages to the release
asset names):

```bash
packaging/linux/build-packages.sh
```

It builds `uplink-ui` and `uplink-agent` in release mode and writes
`target/release/bundle/{deb,rpm,appimage,flatpak}/`. Prerequisites: the pinned
Rust toolchain, `cargo-packager` 0.11.8, `cargo-generate-rpm` 0.21.1,
`dpkg-deb`, `appstreamcli` and `flatpak`. The AppImage step downloads linuxdeploy, its AppImage plugin and
AppRun from GitHub on first use (cargo-packager pins no version or checksum
for them; the plugin comes from a `continuous` release).

| Format | Tool | Configured in `crates/uplink-app/Cargo.toml` |
|---|---|---|
| deb | cargo-packager | `[package.metadata.packager]` + `.deb` |
| AppImage | cargo-packager | `[package.metadata.packager]` + `.appimage` |
| rpm | cargo-generate-rpm | `[package.metadata.generate-rpm]` |
| Flatpak | `flatpak/build-bundle.sh` | the script itself |

Why the script and not a bare `cargo packager`:

- cargo-packager 0.11.8 cannot attach Debian maintainer scripts, so
  `build-packages.sh` adds `agent/debian/{postinst,prerm,postrm}` to the
  built deb with `dpkg-deb`. A deb built without the script never creates
  the service account or enables the unit.
- `binaries` and `resources` are shared by every cargo-packager format. The
  Windows-only `resources` use backslash paths that resolve to nothing on
  Linux (see the comment in `Cargo.toml`); the script fails if a deb or
  AppImage would carry them. The agent binary is shared too, so the AppImage
  contains an `uplink-agent` it never runs.

cargo-packager names the desktop entry and icons after the main binary:
`/usr/share/applications/uplink-ui.desktop` (from `app/uplink-ui.desktop`)
and `/usr/share/icons/hicolor/<size>/apps/uplink-ui.png` (from `app/icons/`).
The rpm installs the same files explicitly.

`app/dev.arcaneuplink.app.metainfo.xml` is the AppStream metainfo that gives
software centers (Discover, GNOME Software) the app name, description and
icon. Its `<launchable>` bridges the component id to `uplink-ui.desktop`. The
script fills `@VERSION@` and `@DATE@`, validates the result with
`appstreamcli validate --no-net` and writes it to the git-ignored
`app/generated/`; the deb, rpm and AppImage install it to
`/usr/share/metainfo/`.

The agent's per-app network attribution loads an eBPF object from
`/usr/lib/arcane-uplink/uplink-ebpf.bpf.o`; without it the Network page falls
back to the sock_diag/procfs sources. `build-ebpf.sh` builds
`crates/uplink-ebpf` (nightly with `rust-src` plus `bpf-linker`, both in the
`docker/ui-build` image) and stages it at the git-ignored
`agent/generated/uplink-ebpf.bpf.o`; set `UPLINK_EBPF_OBJECT` to stage a
prebuilt object (for example from `cargo xtask build-ebpf`) instead.
`build-packages.sh` runs it, installs the object in the deb and rpm (the
agent tarball carries it too) and fails the build when the deb or rpm listing
lacks it. The AppImage never runs the agent, so it does not carry it. When the
agent cannot use eBPF it logs each reason at `warn`
(`journalctl -u arcane-uplink-agent`).

Install a local deb with `sudo apt install ./<file>.deb`; it is the
recommended route, since apt resolves the dependencies and reads the package
metadata. A software center may still show a filename-derived placeholder
name for a deb that is not installed yet.

## Flatpak

`flatpak/build-bundle.sh` turns the built `uplink-ui` into
`dev.arcaneuplink.app` on `org.freedesktop.Platform` 26.08, branch `stable`,
and writes a single-file bundle. It needs no `flatpak-builder`, runtime, SDK
or privileged container. The bundle holds the app only; it talks to the agent
installed on the host through `/run/arcane-uplink`, and there is no hosted
repository, so users install each new release's bundle themselves. The release
asset is `arcane-uplink_<version>_linux_x86_64.flatpak`; it is not an updater
asset. It needs the service of the same version or newer: an older service
deletes `/run/arcane-uplink` on restart, and a running app then stays
disconnected until it is restarted. A `bwrap` that is setuid is not supported
(the app says so). User steps are in
[Install on Linux](../../docs/user/install-linux.md#install-the-flatpak). The desktop
entry, icons and metainfo are the ones in `app/`, renamed to the app id.

The permissions are listed in the script. Desktop portals (file dialogs,
links, autostart, settings) need none. Add one only for a feature that fails
without it; network, home and `org.gnome.Shell` access are deliberately absent.

## Layout

- `build-packages.sh` - builds all four packages (see above).
- `flatpak/` - `build-bundle.sh` (see "Flatpak").
- `app/` - desktop entry and hicolor icon set for the UI.
- `agent/` - files bundled *inside* the deb/rpm packages alongside the UI:
  - `debian/{postinst,prerm,postrm,copyright}` - Debian maintainer scripts
    and copyright/licensing metadata.
  - `rpm/{post_install,pre_remove,post_remove}.sh` - the equivalent RPM
    `%post`/`%preun`/`%postun` scriptlets. Self-contained rather than
    sharing `scripts/common.sh` - see that file's header comment for why.
  - `scripts/common.sh` - shared helpers sourced by the Debian scripts only.
  - `sysusers.d/arcane-uplink.conf`, `tmpfiles.d/arcane-uplink.conf` -
    declarative system user/group and directory creation, installed to
    `/usr/lib/{sysusers.d,tmpfiles.d}/`.
  - `tmpfiles.d/arcane-uplink-sudoers.conf` - gives the agent account read
    access to `/etc/sudoers.d`, which is 0750 `root:root` on Fedora and RHEL,
    so that new, changed and removed files there are reported. In the rpm and
    the agent tarball, not the deb (the folder is 0755 on Debian). The rpm
    `%post` applies it and systemd applies it again at each boot;
    `install.sh` installs it only where the account cannot read the folder.
    `%postun` (`$1 = 0`) and `uninstall.sh` remove the entry when `setfacl`
    exists. It is applied by bare name, so an empty file of the same name in
    `/etc/tmpfiles.d/` switches it off.
  - The systemd unit and polkit policy/rules themselves live in
    `crates/uplink-agent/dist/linux/` (owned by the agent crate, packaged
    from here) rather than under `agent/` - see that directory.
- `lib/docker-systemd.sh` - shared bash helpers for the Docker test drivers
  below (boot a privileged systemd-as-PID-1 container, assert a unit's
  state). Sourced, never executed; bash, unlike the POSIX-sh maintainer
  scripts it tests.
- `appimage/AGENT-README.md` - bundled into the AppImage, explains that it
  cannot ship the daemon and points users at the standalone tarball.
- `tarball/` - `build-agent-tarball.sh` (assembles the release artifact from
  already-built binaries) and the `install.sh`/`uninstall.sh` it bundles.
  Running `install.sh` over an install restarts a running agent and fails
  unless the new version then runs; a stopped or disabled agent stays so
  (`tarball-upgrade-test.sh`).

## Signing

Release artifacts are signed with minisign (`cargo xtask sign-artifacts`, see
`packaging/updater/README.md`), which is what the agent's updater verifies.
CI also publishes SHA-256 checksums (`cargo xtask checksums`) and GitLab SLSA
artifact metadata provenance attestations alongside every
deb/rpm/AppImage/Flatpak/tarball artifact.

The release rpm also carries an rpm GPG signature from the project release
key, so `rpm` and `dnf` verify it like any distribution package. `release:sign`
runs `scripts/ci/release-sign-rpm.sh` before minisign signing (rpmsign rewrites
the file) and publishes the public key as `RPM-GPG-KEY-arcane-uplink.asc` and
its fingerprint as `rpm-gpg-fingerprint.txt` with every release. The deb is
not GPG-signed; apt does not check signatures on a local `.deb`.

### Verifying the rpm

Download the rpm and `RPM-GPG-KEY-arcane-uplink.asc` from the release page,
then:

```bash
gpg --show-keys RPM-GPG-KEY-arcane-uplink.asc
sudo rpm --import RPM-GPG-KEY-arcane-uplink.asc
rpm -K arcane-uplink_<version>_linux_x86_64.rpm
sudo dnf install --setopt=localpkg_gpgcheck=1 ./arcane-uplink_<version>_linux_x86_64.rpm
```

- The fingerprint `gpg --show-keys` prints must equal the one in the release
  notes. The key is the same across releases, so a changed fingerprint without
  an announced key rotation means stop
- `rpm -K` must report `digests signatures OK`. `SIGNATURES NOT OK` means the
  key is not imported or the file is not the one CI signed
- `rpm --import` is needed once per machine; later releases signed with the
  same key verify without it
- No `--nogpgcheck` is needed. dnf skips the GPG check for local files by
  default (`localpkg_gpgcheck=0` on Fedora 45); `--setopt=localpkg_gpgcheck=1`
  makes it refuse an unsigned file or one signed by a key that is not
  imported. The in-app updater's `rpm -U` fallback (no dnf) skips the GPG
  check; the minisign verification before it still guards the file

A GPG-signed apt/rpm repository (so `apt`/`dnf` get update notifications
without re-downloading a whole new AppImage/tarball) is a free option to add
later - it needs a static file host serving `Release`/`repomd.xml` metadata,
which does not exist yet.

## Distro-specific runtime dependency names

The UI loads its windowing, keyboard and GPU libraries with `dlopen` at
runtime (winit, wgpu, rfd), so neither tool can detect them: the deb `depends`
and rpm `requires` list them explicitly. The rpm additionally gets the
linked libraries (glibc, libgcc) from cargo-generate-rpm's automatic
requirements; the deb lists them by hand. The binaries are built on Debian 13
and need glibc 2.39 or newer (Ubuntu 24.04, Debian 13, Fedora 40 or newer),
AppImage and agent tarball included; `build-packages.sh` fails when they need
more than the deb declares. The tray and notifications speak
D-Bus natively and need only a session bus, which every desktop provides;
file dialogs load `libdbus` (rfd).

| Library | Used for | Debian/Ubuntu (deb) | Fedora (rpm) |
|---|---|---|---|
| glibc, libgcc | linked | `libc6 (>= 2.39)`, `libgcc-s1` | automatic |
| CA certificates | agent HTTPS client (updates and HTTP alert channels) - without them the agent still runs and those features report the error | `ca-certificates` | `ca-certificates` |
| libxkbcommon (+ X11 variant) | keyboard input | `libxkbcommon0`, `libxkbcommon-x11-0` | `libxkbcommon`, `libxkbcommon-x11` |
| Wayland client, Wayland EGL | Wayland windows | `libwayland-client0`, `libwayland-egl1` | `libwayland-client`, `libwayland-egl` |
| Xlib, xcb, Xcursor, XInput | X11 windows | `libx11-6`, `libx11-xcb1`, `libxcb1`, `libxcursor1`, `libxi6` | `libX11`, `libX11-xcb`, `libxcb`, `libXcursor`, `libXi` |
| Vulkan loader or EGL | GPU rendering | `libvulkan1 \| libegl1` | `(vulkan-loader or libglvnd-egl)` |
| libdbus | file dialogs (xdg-desktop-portal) | `libdbus-1-3` | `dbus-libs` |

Not declared, provided by the desktop: a GPU driver (Mesa or vendor
Vulkan/EGL), a tray host implementing StatusNotifierItem, a notification
daemon and `xdg-desktop-portal` for file dialogs. Without a working GPU
driver the UI falls back to software rendering.

The rpm names above are Fedora's; openSUSE/Arch build their own rpm/pkgbuild
metadata independently of this file (Arch has no rpm/deb target at all - no
native pacman package is built; see the validation matrix note below).

## Validation

### Service state across install / upgrade / remove

One contract, implemented per format with that format's own idiom:

| event | expected | deb | rpm |
| --- | --- | --- | --- |
| fresh install | enabled and started when systemd is running (`/run/systemd/system`); the installing account is added to the `arcane-uplink` group | `postinst configure` runs `systemctl enable` + `start`, then adds the user | `%post` (`$1 = 1`) runs `systemctl enable` + `start`, then adds the user |
| upgrade, was running | running, on the new files | `prerm` does **not** stop on `upgrade`; `postinst configure` runs `systemctl try-restart` | old `%preun` does **not** stop when `$1 >= 1`; old `%postun` runs `daemon-reload` + `try-restart` when `$1 >= 1` |
| upgrade, admin had stopped it | still stopped | `try-restart` is a no-op on an inactive unit | same |
| older over newer | allowed by the package manager (rpm only when asked), with a warning that names `store.db.pre-upgrade` if it exists | `postinst configure`, `dpkg --compare-versions` | `%post` compares the two installed versions |
| remove | stopped and disabled | `prerm remove` | `%preun` when `$1 = 0` |
| `/run/arcane-uplink` | the same folder across restart, stop and upgrade (a running Flatpak app holds the folder it started with), deleted on remove | `RuntimeDirectoryPreserve=yes` in the unit; `postrm remove` (also the first half of a purge) deletes it | same directive; `%postun` when `$1 = 0` deletes it |

The sockets of the root helpers (`arcane-uplink-act.socket` and
`arcane-uplink-smart.socket`, see "Root action helper" and "Disk health
helper" below) follow a simpler rule: `postinst configure` and `%post`
enable and start each on every install and upgrade unless it is masked, and
`prerm remove` / `%preun` with `$1 = 0` stop it, stop helper instances still
running and disable it. `start` is a no-op on an active socket, so an upgrade
never drops a connection.

Two ordering facts drive the placement, and both were verified by running
real dpkg/rpm (see `scriptlet-upgrade-test.sh`):

- deb: old `prerm upgrade` -> unpack -> new `postinst configure <oldver>`.
  This is `dh_installsystemd`'s compat-10+ default ("the unit file is not
  stopped until after the package upgrade has been completed"): stopping in
  `prerm` would erase the only record of whether the admin had it running,
  and `try-restart` would then never restart anything.
- rpm: new `%pre` -> unpack -> new `%post` -> old `%preun` -> old `%postun`.
  The new `%post` runs *before* the old `%preun`, so a restart there can be
  undone; `%postun` runs last, which is exactly why
  `%systemd_postun_with_restart` lives there.

`try-restart` (rather than `restart`) is the primitive in both, because it
is the one verb that means "only if it was running" - `dh_installsystemd`'s
generated `start`-on-install/`restart`-on-upgrade split could restart a unit
the admin had stopped; here the fresh-install `start` is explicit and an
upgrade never starts or enables the unit (running stays running, stopped or
disabled stays so).

The installing account comes from `SUDO_USER`, else `PKEXEC_UID` mapped to a
name via `getent passwd` / `id -nu`; root is never added and nothing happens
when no user is identified. Both scripts print what was done. Group
membership applies to new login sessions only, so until the user signs in
again `sg arcane-uplink -c uplink-ui` starts the UI with the group applied.
The deb logic lives in `agent/scripts/common.sh`; the rpm `%post` mirrors it
because rpm scriptlets cannot source shipped files.

`scriptlet-upgrade-test.sh` proves all five rows above against real dpkg and
real rpm without needing any package build output: it assembles throwaway
v1/v2/v3 packages around the byte-for-byte real maintainer scripts and a
stub binary/unit, then upgrades between them inside a systemd container. It
runs as the third step of `verify-units.sh`.

`test-matrix.sh` drives install/start/upgrade/remove across Ubuntu 24.04,
Debian 13, Fedora latest, Arch and openSUSE Tumbleweed in Docker, and checks
that apt refuses the deb on Ubuntu 22.04. Arch and openSUSE have no deb/rpm
target to install natively - for those two the matrix instead validates the
standalone tarball's `install.sh`/`uninstall.sh` path, which is
distro-agnostic (plain `systemd-sysusers`/`useradd` fallback, no package
manager involved). `systemd-analyze security arcane-uplink-agent.service`
is recorded during the Ubuntu 24.04 run so the hardening score is tracked.
Every install path also asserts the polkit policy, rules and `.pkla` are in
place with the group grant and owner annotations, and gone after removal.

### Cross-version upgrade with the real agent

`cross-version-upgrade.sh` proves the same contract with real packages of
two versions and the real `Type=notify` agent:

```bash
packaging/linux/cross-version-upgrade.sh build   # sets A (current) and B (next patch) -> temp/cross-upgrade/pkgs/{A,B}
packaging/linux/cross-version-upgrade.sh test    # Debian 13 (deb) and Fedora (rpm) in privileged systemd containers
packaging/linux/cross-version-upgrade.sh         # both; optional second argument: deb | rpm
```

`build` works on a throwaway export of HEAD (`ARCANE_SOURCE=worktree` for uncommitted changes) in the `ui-build`
image and stamps B with `cargo xtask version write`, so the repo is never
modified (two release builds, long). `test` asserts: a fresh install enables and
starts the unit on its own (no manual start), the agent reaches `READY=1`, the upgrade restarts it onto the new
binary (new MainPID, `/proc/<pid>/exe` is B's agent; the agent has no
`--version`), the data directory survives, and an admin-disabled unit stays
disabled. A built set can also be fed to `test-matrix.sh --bundle-dir <dir>`.

#### Upgrade from published releases

`cross-version-upgrade.sh release` upgrades the REAL published v0.1.0 and v0.5.0 packages to the candidate
(`FROM_RELEASE="v0.1.0 v0.5.0"` by default; `ARCANE_CANDIDATE_DIR` is the flat CI `dist/` directory):

```bash
packaging/linux/cross-version-upgrade.sh release          # deb and rpm, every FROM_RELEASE tag
FROM_RELEASE=v0.5.0 ARCANE_CANDIDATE_DIR=dist packaging/linux/cross-version-upgrade.sh release deb
```

Each package is downloaded from the project's package registry, checked against its `.sha256` and verified with
`cargo xtask verify-signature` before it is installed. The leg asserts: the published unit reaches `active`; after
the candidate installs, the unit is `active` on the candidate binary with a new MainPID, still enabled, the data
marker and every `store.db` table survive (no table loses rows), the action helper socket (absent from the
published releases) is enabled and active, the polkit action, rule and `.pkla` files are present and the package files
verify (`dpkg --verify` / `rpm -V`), and no file of the old package is left on disk. An admin-disabled unit stays
disabled and stopped. The in-app updater's Linux path (privileged update helper) is not part of this leg.

## Group access and polkit

Membership in the `arcane-uplink` group is the user-facing grant. It covers
two independent checks:

| Check | What it reads | When a new membership applies |
|---|---|---|
| Agent socket (`/run/arcane-uplink/agent.sock` file mode, then agent admission) | the app process's supplementary groups | after the user signs out and back in, or under `sg arcane-uplink -c uplink-ui` |
| polkit `dev.arcaneuplink.configure-egress` (everyday changes) | the user's groups from NSS at check time | immediately, from any session |

Files, all in `crates/uplink-agent/dist/linux/` and installed by the deb,
rpm and agent tarball (removed again on uninstall):

| File | Installed to | Purpose |
|---|---|---|
| `dev.arcaneuplink.policy` | `/usr/share/polkit-1/actions/` | the four actions and their defaults; each names `unix-user:arcane-uplink` in `org.freedesktop.policykit.owner` |
| `50-arcane-uplink.rules` | `/usr/share/polkit-1/rules.d/` | polkit 0.106+: `configure-egress` is `YES` for `subject.isInGroup("arcane-uplink")`; the start rule for the update helper and the disk health setup |
| `dev.arcaneuplink.pkla` | `/var/lib/polkit-1/localauthority/10-vendor.d/` | polkit 0.105, which ignores `.rules`: the same group grant |

Why each piece exists:

- The agent runs as `arcane-uplink` and asks polkit about the app's process,
  which runs as the user. polkit answers that only for root or an account
  named in the action's owner annotation; without it every check errors
  with "Only trusted callers (e.g. uid 0 or an action owner) can use
  CheckAuthorization() for subjects belonging to other identities".
- `allow_active=yes` alone is not enough: an app launched into a systemd
  user scope (KDE Plasma, some launchers) or over SSH is in no active logind
  session, so polkit treats it as inactive and refuses. The rule and the
  `.pkla` grant the group regardless of session.
- `configure` stays `auth_admin` and `act` / `inspect` stay
  `auth_admin_keep`; neither file grants them.
- polkitd watches both directories and reloads on change, so the
  maintainer scripts do not restart it. An administrator can revoke the
  group grant with a later `.pkla` in `/etc/polkit-1/localauthority/50-local.d/`
  or a lower-numbered `.rules` file in `/etc/polkit-1/rules.d/` that returns
  `polkit.Result.NO` for `dev.arcaneuplink.configure-egress`.

Diagnose a refused change:

```bash
journalctl -u arcane-uplink-agent | grep -E "request denied|polkit"
```

```bash
sudo pkcheck --action-id dev.arcaneuplink.configure-egress --process "$(pgrep -n uplink-ui)"
```

`pkcheck` as root exits 0 when the app's process is allowed.

## In-app updates

deb/rpm installs update through a root oneshot the unprivileged agent can
only *start*:

- The agent (`arcane-uplink`, `ProtectSystem=strict`) detects its format from
  the package DB (`dpkg -S` / `rpm -qf` on its own binary; owner must be
  exactly `arcane-uplink`), downloads and verifies the package into
  `/var/lib/arcane-uplink/updates/`, writes `install-request.json` next to it
  and starts `arcane-uplink-update.service` over the systemd D-Bus API.
  AppImage, tarball and non-service runs stay notify-only.
- polkit (`crates/uplink-agent/dist/linux/50-arcane-uplink.rules`) grants the
  `arcane-uplink` user `org.freedesktop.systemd1.manage-units` only for unit
  `arcane-uplink-update.service` and verb `start`. polkit 0.105 (older than
  any supported system) ignores `.rules` files: the start is refused and the
  update fails closed (`InstallState::Failed`, with the manual install as the
  fallback). No `.pkla` covers it: a `.pkla` cannot scope by unit or verb.
- The helper (`uplink-agent update-helper`, root) re-validates everything
  itself (no-follow opens, owner/type/link/size checks, strict request
  schema, newer-than-installed, sha256 + minisign on its own root-owned copy
  in `/var/cache/arcane-uplink-update/`), runs
  `apt-get install -y --no-install-recommends <pkg.deb>` or
  `dnf install -y <pkg.rpm>` (`rpm -U` without dnf), neither with
  recommended packages, starts
  `arcane-uplink-agent.service` again (belt and braces - the
  package's own `postinst`/`%postun` already `try-restart` it, and the agent
  is running by definition when it drives its own update, so this `start` is
  normally an idempotent no-op) and deletes the request, the staged
  package and the copy. Logs: `journalctl -u arcane-uplink-update.service`.
- No time limit ends a running package transaction
  (`TimeoutStartSec=infinity`). A stop or a shutdown lets it finish: it sends
  `SIGCONT`, which does nothing, and kills only after 15 minutes
  (`TimeoutStopSec=`), so a hung package script cannot block a shutdown forever.
  To end a hung helper by hand: `sudo systemctl kill arcane-uplink-update`.
  The agent follows the unit without a deadline, reports it as overdue after
  10 minutes, refuses another install while it is active and goes on following
  it after its own restart.
- Unit hardening trade-offs are documented in
  `arcane-uplink-update.service` itself (no `NoNewPrivileges=` /
  `ProtectSystem=`: a package transaction runs arbitrary maintainer
  scripts).

## Root action helper

Privileged entity actions (ending processes, controlling system services,
deleting, lock holders, measuring unreadable folders, deleted-but-open
files) run in a root helper the agent reaches through a socket:

- `arcane-uplink-act.socket` listens on `/run/arcane-uplink-act.sock`, mode
  0600, owned by `arcane-uplink`, so only the agent's service account can
  connect. Enabled by the deb/rpm and the agent tarball's `install.sh`.
- Each connection starts one `arcane-uplink-act@.service` instance
  (`Accept=yes`, at most 4 at a time, further ones are closed) running
  `uplink-agent act-helper` as root with five capabilities,
  `ProtectSystem=full`, no network and a 1 h limit. It serves one request and
  exits.
- The helper checks the peer is the agent account, re-applies the safety
  policy and asks polkit (`dev.arcaneuplink.act` / `dev.arcaneuplink.inspect`)
  for the app process itself before acting. Details: B18 in
  `docs/security/privilege-boundary-review.md`.
- Logs, one line per request: `journalctl -u 'arcane-uplink-act@*'`.
- To turn the actions off: `sudo systemctl mask --now arcane-uplink-act.socket`
  (survives upgrades). The AppImage ships no units, so the app reports the
  actions as unavailable there.

## Disk health helper

Disk health (SMART) is off until it is turned on in the app. The agent has no
access to disks and asks a root helper every 10 minutes:

- `arcane-uplink-smart.socket` listens on `/run/arcane-uplink-smart.sock`,
  mode 0600, owned by `arcane-uplink`. Enabled like the action helper's socket.
- Each connection starts one `arcane-uplink-smart@.service` instance
  (`Accept=yes`, one at a time, further ones are closed) running
  `uplink-agent smart-helper` as root with two capabilities, read-only access
  to `sd` and NVMe disks, no network and a 2 min limit.
- The helper checks that the peer is the agent account, takes no input, finds
  the disks in `/sys` and runs `/usr/sbin/smartctl` for each. Virtual disks,
  USB disks and disks behind a RAID controller are not asked, and a sleeping
  disk is not woken. Details: B22 in
  `docs/security/privilege-boundary-review.md`.
- `smartctl` comes from `smartmontools`, which the deb and rpm only suggest,
  because it starts its own service `smartd`. The app installs it on request,
  see "Disk health setup".
- Logs, one line per check: `journalctl -u 'arcane-uplink-smart@*'`.
- To turn it off for the machine:
  `sudo systemctl mask --now arcane-uplink-smart.socket` (survives upgrades).
  Deb and rpm only: systemd cannot mask the tarball's units in
  `/etc/systemd/system`.

## Disk health setup

`arcane-uplink-disk-setup.service` installs `smartmontools` and turns
`arcane-uplink-smart.socket` on, whichever is missing. The agent may only
start it (same polkit rule as the updater), after an administrator confirmed
the action in the app:

- It takes no input. apt-get or dnf is chosen by `ID` and `ID_LIKE` in
  `/etc/os-release`; other distributions and image based systems are refused
  and the app shows the command to run.
- The package comes from the sources the system already has. When installing
  would remove or upgrade another package, nothing is installed.
- `apt-get update` runs only when the package cannot be found or downloaded
  with the lists that are there.
- It waits up to 2 minutes for another package manager, and never runs
  together with an app update (`/run/arcane-uplink-packages.lock`).
- A masked `arcane-uplink-smart.socket` is left alone.
- Logs: `journalctl -u arcane-uplink-disk-setup`. Exit statuses: 10 package
  manager busy, 11 package not available or no network, 12 other packages
  would change, 13 read-only system, 1 anything else.
- To turn it off for the machine:
  `sudo systemctl mask arcane-uplink-disk-setup.service` (deb and rpm only).

`verify-units.sh` checks the shipped files: the polkit rules behaviour test
(`tests/polkit-rules.test.mjs`, node) and `systemd-analyze verify` of the
agent, update, disk setup and helper units in a throwaway Debian container, then
`scriptlet-upgrade-test.sh`.
`test-matrix.sh` does not run a real cross-version upgrade of the shipped
package - that needs two releases signed with the production key (item
12-8); its "upgrade" is a same-version reinstall over itself, which
exercises the same scriptlet paths.
