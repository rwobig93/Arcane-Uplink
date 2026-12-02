# Changelog

All notable changes to Arcane Uplink are documented here. The format follows [Keep a Changelog 1.1](https://keepachangelog.com/en/1.1.0/) and the project uses [Semantic Versioning](https://semver.org/). Later releases are generated from Conventional Commits with `cargo xtask version notes`; the 0.1.0 section is curated.

## [0.1.0] - unreleased

### Highlights

- A system monitor that records what your machine is doing: resource usage, installed software, network activity, reachability of the hosts you care about, and alerts - all kept locally, with history.
- A background agent (Windows service or Linux systemd service) collects the data; a native desktop app and tray icon show it live.
- Updates are downloaded, verified against a built-in signing key and installed from inside the app.

### Added

#### Agent pillars
- Resources: CPU, memory, disk, network and temperature samples with persisted history and per-metric series.
- Installs: package inventory and an install/uninstall/update journal on Windows and Linux.
- Network: live per-flow view with DNS names, geolocation and first-seen tracking; per-application byte rates when the agent runs privileged.
- Reachability: scheduled ICMP and path probes with per-hop statistics and history.
- Alerts: rules over every pillar with desktop toasts and configurable notification channels; channel secrets are encrypted at rest.
- Updates: release checks, signature verification, download and platform installer, with quiet hours and optional automatic updates.
- Configurable history retention and a database size cap.

#### Event log
- A unified event log across pillars with unread tracking, details per event and retention.

#### Desktop app
- Native desktop app with Overview, Resources, Network, Reachability, Installs, Alerts, Events, Widgets, Updates, Settings and About screens.
- Overview dashboard with equal-height live tiles, a disk space tile and recent alerts and installs.
- Degraded mode with install/start guidance when no agent is reachable.
- Single-instance enforcement, autostart and close-to-tray behaviour.

#### Themes
- Built-in themes and user themes loaded from the per-user config directory.

#### Widgets
- Always-available desktop widget tiles with sparklines and a low-overhead renderer.

#### Tray
- Tray icon with an unread-events badge and quick actions.

#### Updater
- Installers are signed with minisign; the app and agent verify the signature before installing.
- `latest.json` manifest published with every release.

#### Packaging
- Windows NSIS installer; Linux `.deb`, `.rpm` and AppImage packages; a Linux agent tarball.
- Every installer ships with a `.sha256` checksum and a minisign `.sig`.

### Security

- The agent API is local-only; privileged operations require an in-the-moment elevation consent.
- Release builds of the app only trust a privileged agent (the installed service or a privileged console agent).
- Notification channel credentials are encrypted at rest and never returned to read-tier clients.
- Update packages are verified with minisign before installation.

### Known limitations

- Windows installers are not Authenticode-signed; SmartScreen shows a warning on first run (see the install notes on the release page).
- No screen-reader support yet.
- The AppImage runs in a degraded mode: no installed service, so live data needs an agent started separately.
- Where no GPU is available the app falls back to the software renderer, which draws glass effects without blur.
