# Arcane Uplink

Arcane Uplink is a desktop monitor for Windows and Linux. It shows what your computer is doing, which apps use the network and what changed on the machine, and it tells you when something needs attention. All data stays on your computer.

![The Overview page](docs/user/images/overview.png)

## Features

- Live and historical CPU, memory, disk, GPU, temperature and process views
- Per-app network activity, remote servers and a world map of connections
- Reachability monitoring: ping, route and service checks for servers you choose
- An event log of installs, new network apps, device and hardware changes and watched system files, with the importance levels Log only, Notify and Alert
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

### Prerequisites

**Windows:**
- Rust `1.97.1` with the `x86_64-pc-windows-msvc` target (pinned in `rust-toolchain.toml`; `rustup` installs it automatically from that file)
- Microsoft C++ Build Tools, "Desktop development with C++" workload (MSVC linker)
- Release installers only: `cargo-packager` 0.11.8 (`cargo install cargo-packager --version 0.11.8 --locked`) - see `packaging/windows/README.md`
- Changelog and release notes only: `git-cliff` 2.14.2 (`cargo install --locked git-cliff@2.14.2`)

**Linux:**
- Rust `1.97.1` with the `x86_64-unknown-linux-gnu` target
- System development packages for the iced desktop app (windowing, GPU, D-Bus): `pkg-config build-essential libssl-dev libdbus-1-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libx11-dev libx11-xcb-dev libxcb1-dev libxcursor-dev libxi-dev libxrandr-dev libvulkan-dev libegl1-mesa-dev libfontconfig1-dev` (the list `docker/ui-build/Dockerfile` installs). `cargo xtask docker-cargo-ui <cargo args>` runs cargo in that image if you would rather not install them
- Release packages only: `cargo-packager` 0.11.8 and `cargo-generate-rpm` 0.21.1 - see `packaging/linux/README.md`
- Changelog and release notes only: `git-cliff` 2.14.2, as on Windows
- Docker, only if you need `cargo xtask test-network-linux`, `test-installs-linux`, `test-reachability-netns` or `build-ebpf`

### Clone

```powershell
git clone https://gitlab.wobig.tech/applications/arcane-uplink.git
cd arcane-uplink
```

### Build

```powershell
cargo xtask build
```

Runs `cargo build -p uplink-agent -p uplink-app`, which produces the agent and the desktop app (binary `uplink-ui`, package `uplink-app`)

`cargo xtask build --release` instead packages the release installers: `scripts/ci/Build-Windows.ps1` (NSIS installer in `target/release/dist`) on Windows, `packaging/linux/build-packages.sh` (deb, rpm and AppImage in `target/release/bundle`) on Linux. Release builds always enable the agent's `https-checks` feature (HTTP/TLS service checks); a plain build stays default-featured so it needs no C toolchain

### Run

Start the agent in console mode - foreground, no elevation, data in a per-user directory:

```powershell
cargo xtask agent
```

On Windows a running process locks its own exe, so `cargo xtask agent` builds `uplink-agent` and runs it from `target/dev-agent/` instead of `target/debug/`, keeping `target/debug/` free for `cargo build`/`cargo xtask` commands to keep overwriting while the agent runs

For the privileged collectors (per-app network byte rates, reachability raw-socket probing, Linux SMART), use `cargo xtask agent --privileged` instead, which raises a UAC prompt itself if the shell is not already elevated and refuses to start otherwise - see `scripts/perf/README.md` for why the plain `console` above never attempts those collectors, elevated shell or not

Then, in another terminal, run the desktop app:

```powershell
cargo xtask dev
```

`cargo xtask dev` runs `cargo run -p uplink-app`

Debug builds of the app accept an agent running as your own user; release builds only trust a privileged agent (the installed service, or `console --privileged`). So a release build will not show live data from a plain `cargo xtask agent`

If no agent is reachable the app still starts, in degraded mode with install/start guidance instead of live data

The agent's data lives under `%ProgramData%\ArcaneUplink` (Windows) or `/var/lib/arcane-uplink` (Linux) when it runs as a privileged service, and under a per-user data directory (console mode) otherwise - override either with `--data-dir` or the `ARCANE_UPLINK_DATA_DIR` env var

The app's own files live in the per-user config directory `dev.arcaneuplink.app` (`ui.json`, `tray.json`, `widgets.json`, `themes/`); its lifecycle log is `uplink-ui.log` in the per-user logs directory (`%LOCALAPPDATA%\ArcaneUplink\logs` on Windows, `$XDG_STATE_HOME/arcane-uplink/logs` on Linux)

### Test and lint before committing

```powershell
cargo xtask lint
cargo xtask test
```

`lint` runs `cargo fmt --check`, `cargo clippy -D warnings`, `cargo deny check` and `cargo xtask notices --check` (fails when `THIRD_PARTY_NOTICES` is stale)

`test` runs `cargo test --workspace` plus the `scripts/perf` Pester specs (skipped without PowerShell); add `--all-features` to also exercise `https-checks` (needs a C toolchain - see `CONTRIBUTING.md`)

`cargo xtask smoke` builds and starts the agent against a scratch data directory and asserts every pillar responds over real IPC

`cargo xtask notices` regenerates `THIRD_PARTY_NOTICES` after a dependency change - commit the result

### Changelog

```powershell
cargo xtask changelog
```

Renders `CHANGELOG.md` from the Conventional Commits with git-cliff (`cliff.toml`). It is generated, not committed; each release's notes on the releases page come from the same config - see `CONTRIBUTING.md` "Changelog and release notes"

### Where to look

`.claude/memories/repo/project-map.md` maps every area of the repo

`CONTRIBUTING.md` covers parallel-work rules and the full `xtask`/`scripts` command table
