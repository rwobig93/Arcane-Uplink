# Quick start

Audience: developers who want to clone the repository, build it and run the agent and the desktop app locally.

## Prerequisites

**Windows:**
- Rust `1.97.1` with the `x86_64-pc-windows-msvc` target (pinned in `rust-toolchain.toml`; `rustup` installs it automatically from that file)
- Microsoft C++ Build Tools, "Desktop development with C++" workload (MSVC linker)

**Linux:**
- Rust `1.97.1` with the `x86_64-unknown-linux-gnu` target
- System development packages for the iced desktop app - see [Building](building.md#linux-system-packages)

Tools for packaging, changelog generation and Docker-based suites are listed in [Building](building.md) and [Testing](testing.md).

## Clone and build

```powershell
git clone https://gitlab.wobig.tech/applications/arcane-uplink.git
cd arcane-uplink
cargo xtask build
```

`cargo xtask build` runs `cargo build -p uplink-agent -p uplink-app`, which produces the agent and the desktop app (binary `uplink-ui`, package `uplink-app`).

## Run the agent

Start the agent in console mode - foreground, no elevation, data in a per-user directory:

```powershell
cargo xtask agent
```

On Windows a running process locks its own exe, so `cargo xtask agent` builds `uplink-agent` and runs it from `target/dev-agent/` instead of `target/debug/`. That keeps `target/debug/` free for `cargo build` and `cargo xtask` commands to keep overwriting while the agent runs.

For the privileged collectors (per-app network byte rates, reachability raw-socket probing, Linux SMART), use `--privileged` instead:

```powershell
cargo xtask agent --privileged
```

This raises a UAC prompt itself if the shell is not already elevated and refuses to start otherwise. See [`scripts/perf/README.md`](../../scripts/perf/README.md) for why the plain console mode never attempts those collectors, elevated shell or not.

## Run the desktop app

In another terminal:

```powershell
cargo xtask dev
```

`cargo xtask dev` runs `cargo run -p uplink-app`.

- Debug builds of the app accept an agent running as your own user. Release builds only trust a privileged agent (the installed service, or `console --privileged`), so a release build does not show live data from a plain `cargo xtask agent`.
- If no agent is reachable the app still starts, in degraded mode with install and start guidance instead of live data.

## Data and log locations

- The agent's data lives under `%ProgramData%\ArcaneUplink` (Windows) or `/var/lib/arcane-uplink` (Linux) when it runs as a privileged service, and under a per-user data directory in console mode. Override either with `--data-dir` or the `ARCANE_UPLINK_DATA_DIR` environment variable.
- Country and ASN need the DB-IP Lite databases in `<data root>/geoip/` (`dbip-city-lite.mmdb`, `dbip-asn-lite.mmdb`). The agent never downloads them and logs a `geoip databases not installed` warning at startup when they are missing. Install them with `scripts/update-geoip-db.ps1` (Windows) or `scripts/update-geoip-db.sh`, passing `--data-dir <dir>` for a non-default data root.
- The app's own files live in the per-user config directory `dev.arcaneuplink.app` (`ui.json`, `tray.json`, `widgets.json`, `themes/`).
- The app's lifecycle log is `uplink-ui.log` in the per-user logs directory (`%LOCALAPPDATA%\ArcaneUplink\logs` on Windows, `$XDG_STATE_HOME/arcane-uplink/logs` on Linux).

## Next steps

- [Building](building.md) for release packages and the Linux build image
- [Testing](testing.md) for lint, tests and the smoke check
- [CONTRIBUTING.md](../../CONTRIBUTING.md) for parallel-work rules and the full `xtask` and `scripts` command table
