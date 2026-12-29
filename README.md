# Arcane Uplink

Arcane Uplink is a desktop monitor for Windows and Linux. It shows what your computer is doing, which apps use the network and what changed on the machine, and it tells you when something needs attention. All data stays on your computer.

Status: 1.0, stable. Supported platforms: Windows 11 and Linux on x86_64 with glibc 2.39 or newer, such as Ubuntu 24.04, Debian 13 and Fedora 40 or newer (Debian and Ubuntu through the deb, Fedora and other rpm distributions through the rpm, other distributions through the AppImage or the Flatpak plus the service tarball).

![The Overview page](docs/user/images/overview.png)

The screenshots in the documentation were captured on Windows. See more in the [screens tour](docs/user/screens.md)

## Features

- Live and historical CPU, memory, disk, GPU, temperature, waiting-time and process views, with per-app CPU, memory and I/O charts
- Storage: scan a drive for what uses space, and end processes, stop services or delete files from the app with the right confirmation and administrator approval
- Per-app network activity, remote servers and a world map of connections, with history you can step back through
- Reachability monitoring: ping, route and service checks for servers you choose, with likely causes and saveable HTML or PDF incident reports
- An event log of installs, reliability events (crashes, failed services), new network apps, device and hardware changes and watched system files, with the criticality levels Log, Event, Notify and Alert
- Right-click menus on most rows, entity exclusions and links between related pages
- Alerts from your own rules, delivered to the desktop, email, Discord, Slack, ntfy, Gotify or a webhook, with quiet hours
- Desktop widgets, a tray icon with unread count, and custom themes
- On Windows, optional CPU package temperature through the third-party PawnIO driver
- In-app updates, verified with a signature before they install

Windows installers are not code signed, so SmartScreen and UAC show "Unknown publisher". The installers' integrity is protected by the update signature and published checksums; see the [Windows install guide](docs/user/install-windows.md).

## Install

- [Install on Windows](docs/user/install-windows.md)
- [Install on Linux](docs/user/install-linux.md): deb, rpm, AppImage or Flatpak

Download installers from the project's [releases page](https://github.com/rwobig93/Arcane-Uplink/releases). Each release page carries the changelog for that version.

## Where things live

- Source code, merge requests and pipelines: [GitLab](https://gitlab.wobig.tech/applications/arcane-uplink)
- Releases, issues, feature requests and reports: [GitHub](https://github.com/rwobig93/Arcane-Uplink), where [new issues](https://github.com/rwobig93/Arcane-Uplink/issues/new/choose) start from a template

The GitHub repository is a read-only mirror of GitLab.

## Documentation

The [user guide](docs/user/README.md) covers first run, every screen, widgets, events and alerts, settings, updates, privacy and troubleshooting.

## Security

Report vulnerabilities privately as [SECURITY.md](SECURITY.md) describes. The design and its accepted risks are in [docs/security](docs/security/README.md).

## Development

Start at the [development docs](docs/development/README.md).

- [Contributing](CONTRIBUTING.md): parallel-work rules, Conventional Commits and the `xtask` and `scripts` command table
- [Architecture overview](docs/architecture/overview.md): processes, crates, data flow and the privilege model
- [Quick start](docs/development/quick-start.md): clone, build and run the agent and app
- [Building](docs/development/building.md): release packages and Linux build dependencies
- [Testing](docs/development/testing.md): lint, tests, smoke check and `cargo xtask verify`
- [Changelog and releases](CONTRIBUTING.md#changelog-and-release-notes)
- Packaging: [Windows](packaging/windows/README.md), [Linux](packaging/linux/README.md), [updater](packaging/updater/README.md)
