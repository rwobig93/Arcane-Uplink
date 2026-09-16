# Linux packaging (item 4-2)

Produces deb, rpm and AppImage bundles of the UI (via Tauri's bundler,
configured in `ui/src-tauri/tauri.linux.conf.json`) plus a standalone
`arcane-uplink-agent` tarball for AppImage users. See
`temp/finished/4-2-linux-packaging-systemd.md` for the full plan/decisions
this implements.

## Layout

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
- `appimage/AGENT-README.md` - bundled into the AppImage, explains that it
  cannot ship the daemon and points users at the standalone tarball.
- `tarball/` - `build-agent-tarball.sh` (assembles the release artifact from
  already-built binaries) and the `install.sh`/`uninstall.sh` it bundles.

## Signing

Packages are unsigned for now (see `temp/todo/00-overview.md` decision 5 /
`CONTRIBUTING.md`) - CI publishes SHA-256 checksums
(`cargo xtask checksums`) and GitHub `actions/attest-build-provenance`
provenance attestations alongside every deb/rpm/AppImage/tarball artifact
instead. A GPG-signed apt/rpm repository (so `apt`/`dnf` can verify packages
and users get update notifications without re-downloading a whole new
AppImage/tarball) is a free option to add later - it needs a GPG keypair and
a static file host (e.g. GitHub Pages) serving `Release`/`repomd.xml`
metadata, neither of which exist yet. Not required for this item.

## Distro-specific runtime dependency names

Tauri's bundler config (`tauri.linux.conf.json`) declares explicit
`depends` for the webkit2gtk/appindicator runtime libraries per plan
requirement, since package names differ by distro family:

| Library | Debian/Ubuntu (deb) | Fedora (rpm) |
|---|---|---|
| WebKitGTK | `libwebkit2gtk-4.1-0` | `webkit2gtk4.1` |
| GTK3 | `libgtk-3-0` | `gtk3` |
| AppIndicator | `libayatana-appindicator3-1` | `libappindicator-gtk3` |

The rpm names above are Fedora's; openSUSE/Arch build their own rpm/pkgbuild
metadata independently of this file (Arch has no rpm/deb target at all -
Tauri does not produce a native pacman package, see
`temp/finished/4-2-linux-packaging-systemd.md` "Out of scope" and the
validation matrix note below).

## Validation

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
