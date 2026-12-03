# Arcane Uplink

Arcane Uplink is a desktop monitor for Windows and Linux. It shows what your computer is doing, which apps use the network and what changed on the machine, and it tells you when something needs attention. All data stays on your computer.

![The Overview page](docs/user/images/overview.png)

See more screenshots in the [screens tour](docs/user/screens.md)

## Features

- Live and historical CPU, memory, disk, GPU, temperature and process views
- Per-app network activity, remote servers and a world map of connections
- Reachability monitoring: ping, route and service checks for servers you choose
- An event log of installs, new network apps, device and hardware changes and watched system files, with the criticality levels Log, Event, Notify and Alert
- Alerts from your own rules, delivered to the desktop, email, Discord, Slack, ntfy, Gotify or a webhook, with quiet hours
- Desktop widgets, a tray icon with unread count, and custom themes
- Signed in-app updates

## Install

- [Install on Windows](docs/user/install-windows.md)
- [Install on Linux](docs/user/install-linux.md)

Download installers from the project's [releases page](https://gitlab.wobig.tech/applications/arcane-uplink/-/releases).

## Documentation

The [user guide](docs/user/README.md) covers first run, every screen, widgets, events and alerts, settings, updates, privacy and troubleshooting.

## Development

- [Contributing](CONTRIBUTING.md): parallel-work rules, Conventional Commits and the `xtask` and `scripts` command table
- [Quick start](docs/development/quick-start.md): clone, build and run the agent and app
- [Building](docs/development/building.md): release packages and Linux build dependencies
- [Testing](docs/development/testing.md): lint, tests, smoke check and `cargo xtask verify`
- [Changelog and releases](CONTRIBUTING.md#changelog-and-release-notes)
- Packaging: [Windows](packaging/windows/README.md), [Linux](packaging/linux/README.md)
