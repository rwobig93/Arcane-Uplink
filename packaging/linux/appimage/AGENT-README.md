# Arcane Uplink agent - AppImage users

This AppImage runs the Arcane Uplink UI. AppImage's sandboxing model
cannot ship, install or manage a system daemon, so the privileged
`uplink-agent` (systemd service, polkit policy, `arcane-uplink` system
user/group) is never installed by running this AppImage. The AppImage does
carry an `uplink-agent` binary next to the UI, but never runs it.

Without the agent installed and running, the UI operates in **degraded
mode**: pillars that need elevated/kernel-level access (network flow
attribution, install-event journaling, reachability probing that needs raw
sockets) are unavailable or fall back to best-effort user-space data. See the
in-app degraded-mode indicator for exactly what is and isn't available.

The app and the agent both need glibc 2.39 or newer, such as Ubuntu 24.04,
Debian 13, or Fedora 40 or newer.

To get full functionality, install the agent once using the standalone
tarball published alongside this AppImage in the same GitHub release
(`arcane-uplink-agent-<version>-linux-x86_64.tar.gz`):

```sh
tar xzf arcane-uplink-agent-*-linux-x86_64.tar.gz
cd arcane-uplink-agent-*/
sudo ./install.sh
sudo usermod -aG arcane-uplink "$USER"
# log out and back in (or reboot) for the group change to take effect
```

Alternatively, install the `.deb` or `.rpm` package instead of this
AppImage - both bundle the agent and run this same setup automatically via
their postinstall scripts.

This file is bundled into the AppImage at
`/usr/share/doc/arcane-uplink/AGENT-README.md` (see
`[package.metadata.packager.appimage.files]` in `crates/uplink-app/Cargo.toml`).
