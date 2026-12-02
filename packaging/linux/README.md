# Linux packaging (item 4-2)

Produces the deb, rpm and AppImage packages of the desktop UI and agent plus
a standalone `arcane-uplink-agent` tarball for AppImage users.

## Build

Run on a Debian-based Linux host (the CI `build:linux` job runs it through
`scripts/ci/build-linux.sh`, which also renames the packages to the release
asset names):

```bash
packaging/linux/build-packages.sh
```

It builds `uplink-ui` and `uplink-agent` in release mode and writes
`target/release/bundle/{deb,rpm,appimage}/`. Prerequisites: the pinned Rust
toolchain, `cargo-packager` 0.11.8, `cargo-generate-rpm` 0.21.1 and
`dpkg-deb`. The AppImage step downloads linuxdeploy, its AppImage plugin and
AppRun from GitHub on first use (cargo-packager pins no version or checksum
for them; the plugin comes from a `continuous` release).

| Format | Tool | Configured in `crates/uplink-app/Cargo.toml` |
|---|---|---|
| deb | cargo-packager | `[package.metadata.packager]` + `.deb` |
| AppImage | cargo-packager | `[package.metadata.packager]` + `.appimage` |
| rpm | cargo-generate-rpm | `[package.metadata.generate-rpm]` |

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

## Layout

- `build-packages.sh` - builds all three packages (see above).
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

## Signing

Packages carry no GPG signature. Release artifacts are signed with minisign
(`cargo xtask sign-artifacts`, see `packaging/updater/README.md`), which is
what the agent's updater verifies. CI also publishes SHA-256 checksums
(`cargo xtask checksums`) and GitLab SLSA artifact metadata provenance
attestations alongside every deb/rpm/AppImage/tarball artifact.

A GPG-signed apt/rpm repository (so `apt`/`dnf` can verify packages and users
get update notifications without re-downloading a whole new AppImage/tarball)
is a free option to add later - it needs a GPG keypair and a static file host
serving `Release`/`repomd.xml` metadata, neither of which exist yet. Fedora 45
enforces rpm signatures, so an unsigned rpm installs there only with the
signature check disabled; the updater falls back to `rpm -U` when `dnf`
is absent (tracked in `BACKLOG.md`).

## Distro-specific runtime dependency names

The UI loads its windowing, keyboard and GPU libraries with `dlopen` at
runtime (winit, wgpu, rfd), so neither tool can detect them: the deb `depends`
and rpm `requires` list them explicitly. The rpm additionally gets the
linked libraries (glibc, libgcc) from cargo-generate-rpm's automatic
requirements; the deb lists them by hand. The tray and notifications speak
D-Bus natively and need only a session bus, which every desktop provides;
file dialogs load `libdbus` (rfd).

| Library | Used for | Debian/Ubuntu (deb) | Fedora (rpm) |
|---|---|---|---|
| glibc, libgcc | linked | `libc6`, `libgcc-s1` | automatic |
| CA certificates | agent HTTPS client - the agent does not start without them | `ca-certificates` | `ca-certificates` |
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
native pacman package is built; see item 4-2's "Out of scope" section and
the validation matrix note below).

## Validation

### Service state across install / upgrade / remove

One contract, implemented per format with that format's own idiom
(item 13-3):

| event | expected | deb | rpm |
| --- | --- | --- | --- |
| fresh install | enabled, **not** started - admins control the first start | `postinst configure` enables only | `%post` enables only |
| upgrade, was running | running, on the new files | `prerm` does **not** stop on `upgrade`; `postinst configure` runs `systemctl try-restart` | old `%preun` does **not** stop when `$1 >= 1`; old `%postun` runs `daemon-reload` + `try-restart` when `$1 >= 1` |
| upgrade, admin had stopped it | still stopped | `try-restart` is a no-op on an inactive unit | same |
| remove | stopped and disabled | `prerm remove` | `%preun` when `$1 = 0` |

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
generated `start`-on-install/`restart`-on-upgrade split would start the unit
on a fresh install, which this package deliberately must not do.

`scriptlet-upgrade-test.sh` proves all four rows above against real dpkg and
real rpm without needing any package build output: it assembles throwaway
v1/v2/v3 packages around the byte-for-byte real maintainer scripts and a
stub binary/unit, then upgrades between them inside a systemd container. It
runs as the third step of `verify-units.sh`.

`test-matrix.sh` drives install/start/upgrade/remove across the plan's
seven distro/version targets (Ubuntu 22.04/24.04, Debian 12/13, Fedora
latest, Arch, openSUSE Tumbleweed - the plan's success-criteria section
calls this "six" but its own context section lists seven; implemented
against the explicit list) in Docker. Arch and openSUSE have no deb/rpm
target to install natively - for those two the matrix instead validates the
standalone tarball's `install.sh`/`uninstall.sh` path, which is
distro-agnostic (plain `systemd-sysusers`/`useradd` fallback, no package
manager involved). `systemd-analyze security arcane-uplink-agent.service`
is recorded during the Ubuntu 24.04 run per the plan's success criterion.

## In-app updates (item 12-4)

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
  `arcane-uplink-update.service` and verb `start`. polkit 0.105 (Ubuntu
  22.04) ignores `.rules` files, so there the start is refused and the
  update fails closed - install the new package manually.
  Decision (item 13-7): stay on `.rules` and accept this gap rather than add
  a second mechanism. A `.pkla` file for 0.105 would keep the same
  D-Bus start/wait/result path working, but it duplicates the authorization
  decision in a second, deprecated-upstream format that has to be kept in
  lockstep with `50-arcane-uplink.rules` forever. A root `.path` unit
  watching a drop file avoids polkit but is fire-and-forget, breaking the
  agent's wait-for-completion contract (it polls the systemd job and the
  unit's `Result` property - see `install_linux.rs`). Ubuntu 22.04 standard
  support ends April 2027. The failure already surfaces to the user with the
  cause and the manual-install fallback (`InstallState::Failed`), so nothing
  hangs or silently no-ops.
- The helper (`uplink-agent update-helper`, root) re-validates everything
  itself (no-follow opens, owner/type/link/size checks, strict request
  schema, newer-than-installed, sha256 + minisign on its own root-owned copy
  in `/var/cache/arcane-uplink-update/`), runs
  `apt-get install -y --no-install-recommends <pkg.deb>` or
  `dnf install -y <pkg.rpm>` (`rpm -U` without dnf), starts
  `arcane-uplink-agent.service` again (belt and braces since item 13-3 - the
  package's own `postinst`/`%postun` already `try-restart` it, and the agent
  is running by definition when it drives its own update, so this `start` is
  normally an idempotent no-op) and deletes the request, the staged
  package and the copy. Logs: `journalctl -u arcane-uplink-update.service`.
- Unit hardening trade-offs are documented in
  `arcane-uplink-update.service` itself (no `NoNewPrivileges=` /
  `ProtectSystem=`: a package transaction runs arbitrary maintainer
  scripts).

`verify-units.sh` checks the shipped files: the polkit rules behaviour test
(`tests/polkit-rules.test.mjs`, node) and `systemd-analyze verify` of both
units in a throwaway Debian container, then `scriptlet-upgrade-test.sh`.
`test-matrix.sh` does not run a real cross-version upgrade of the shipped
package - that needs two releases signed with the production key (item
12-8); its "upgrade" is a same-version reinstall over itself, which
exercises the same scriptlet paths.
