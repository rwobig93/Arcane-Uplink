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

- Debug builds of the app accept an agent running as your own user. Packaged builds only trust a privileged agent (the installed service, or `console --privileged`).
- Development builds (debug, or built with the `dev-identity` feature) can run beside an installed Arcane Uplink: they have their own settings, logs, data, stored secrets, agent service (`ArcaneUplinkAgent-Dev`) and endpoint, so they do not see or change the installed service. To connect one to it on purpose, set `$env:ARCANE_UPLINK_ENDPOINT = "\\.\pipe\arcane-uplink"` before starting the app.
- If no agent is reachable the app still starts, in degraded mode with install and start guidance instead of live data.

## Data and log locations

- The agent's data lives under `%ProgramData%\ArcaneUplink` (Windows) or `/var/lib/arcane-uplink` (Linux) when it runs as a privileged service, and under a per-user data directory in console mode. Development builds use `ArcaneUplink-Dev` and `arcane-uplink-dev` instead. One agent at a time can use a data directory: a second one stops with an error that names it. Override either with `--data-dir`; a console agent without `--privileged` also accepts the `ARCANE_UPLINK_DATA_DIR` environment variable.
- Country and ASN need the DB-IP Lite databases in `<data root>/geoip/`, installed as versioned files (`dbip-city-lite-<version>.mmdb`, `dbip-asn-lite-<version>.mmdb`; the unversioned `dbip-city-lite.mmdb` / `dbip-asn-lite.mmdb` of earlier releases still load). The agent maps the newest version that opens, downloads missing or stale ones while GeoIP downloads are on, and deletes older versions after switching. It logs a `geoip databases not installed` warning at startup when they are missing. Install them by hand with `scripts/update-geoip-db.ps1` (Windows) or `scripts/update-geoip-db.sh`, passing `--data-dir <dir>` for a non-default data root; a running agent picks that version up at its next start. Never overwrite a database file in place: it is memory-mapped.
- The app's own files live in the per-user config directory `dev.arcaneuplink.app` (`ui.json`, `tray.json`, `widgets.json`, `themes/`), or `dev.arcaneuplink.app-dev` for a development build.
- The app's lifecycle log is `uplink-ui.log` in the per-user logs directory (`%LOCALAPPDATA%\ArcaneUplink\logs` on Windows, `$XDG_STATE_HOME/arcane-uplink/logs` on Linux). Development builds use `ArcaneUplink-Dev` and `arcane-uplink-dev`, for the app and console-mode agent.

## Diagnostic environment variables

| Variable | Read by | Purpose |
| --- | --- | --- |
| `ARCANE_UPLINK_ENDPOINT` | UI (development builds) | Connect to an agent on another pipe or socket; packaged builds ignore it |
| `ARCANE_UPLINK_DATA_DIR` | non-privileged agent | Data directory override; a privileged agent ignores it and only honours `--data-dir` |
| `UPLINK_FRAME_PROBE=<path>` | UI | Writes frame timings for `scripts/perf` (shipped on purpose) |
| `UPLINK_PRESENT_MODE` | UI | `mailbox`, `fifo_relaxed` or `auto` swap-chain present mode |
| `UPLINK_EFFECTS_SCENE`, `UPLINK_EFFECTS_TIER` | UI | Force a visual effects scene or quality tier |
| `UPLINK_AUMID` | UI (Windows) | Notification app id for dev shortcuts |
| `UPLINK_EBPF_FORCE_KPROBE` | agent (Linux) | Skip the fentry eBPF programs and use kprobes |
| `UPLINK_EBPF_OBJECT` | build and debug agent (Linux) | eBPF object path; release builds embed it at compile time |

Test-only variables (`UPLINK_LIVE_INSTALL_TEST`, `UPLINK_NET_LINUX_LIVE`, `UPLINK_NET_LOAD_SECS`, `UPLINK_TRAY_BADGE_DIR`) live in test code and must not appear in release binaries; the [release guard](building.md#release-guards-and-reproducibility) enforces this.

## Next steps

- [Building](building.md) for release packages and the Linux build image
- [Testing](testing.md) for lint, tests and the smoke check
- [CONTRIBUTING.md](../../CONTRIBUTING.md) for parallel-work rules and the full `xtask` and `scripts` command table
