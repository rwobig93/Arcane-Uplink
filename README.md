# Arcane Uplink

## Developer quickstart

### Prerequisites

**Windows:**
- Rust `1.97.1` with the `x86_64-pc-windows-msvc` target (pinned in `rust-toolchain.toml`; `rustup` installs it automatically from that file)
- Microsoft C++ Build Tools, "Desktop development with C++" workload (MSVC linker, needed by Tauri 2)
- WebView2 Runtime - preinstalled on Windows 10 1803+ and Windows 11; otherwise install the Evergreen Bootstrapper
- Node.js 24 and pnpm 10 (matches `.gitlab-ci.yml`)

**Linux:**
- Rust `1.97.1` with the `x86_64-unknown-linux-gnu` target
- Node.js 24 and pnpm 10
- Tauri 2 build dependencies: `libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev patchelf` (from `.gitlab-ci.yml`)
- Docker, only if you need `cargo xtask test-network-linux`, `test-installs-linux`, `test-reachability-netns` or `build-ebpf`

### Clone and install

```powershell
git clone https://gitlab.wobig.tech/applications/arcane-uplink.git
cd arcane-uplink
pnpm -C ui install --frozen-lockfile
```

### Build

```powershell
cargo xtask build
```

Runs `cargo build --workspace`, then `pnpm -C ui build`, then `cargo build -p uplink-ui --features tauri/custom-protocol`, so the resulting `uplink-ui` exe embeds the frontend instead of loading the Vite dev server URL

Add `--release` to also build with the agent's `https-checks` feature (HTTP/TLS service checks), which release builds always enable; a plain build stays default-featured so it needs no C toolchain

### Run

Start the agent in console mode - foreground, no elevation, data in a per-user directory:

```powershell
cargo xtask agent
```

On Windows a running process locks its own exe, so `cargo xtask agent` builds `uplink-agent` and runs it from `target/dev-agent/` instead of `target/debug/`, keeping `target/debug/` free for `cargo build`/`cargo xtask` commands to keep overwriting while the agent runs

For the privileged collectors (per-app network byte rates, reachability raw-socket probing, Linux SMART), use `cargo xtask agent --privileged` instead, which raises a UAC prompt itself if the shell is not already elevated and refuses to start otherwise - see `scripts/perf/README.md` for why the plain `console` above never attempts those collectors, elevated shell or not

Then, in another terminal, run the UI:

```powershell
cargo xtask dev
```

`cargo xtask dev` builds and stages the `uplink-agent` sidecar, then runs `pnpm -C ui tauri dev`

If no agent is reachable the UI still starts, in degraded mode with install/start guidance instead of live data (`ui/src/app/degradedMode.ts`)

The agent's data lives under `%ProgramData%\ArcaneUplink` (Windows) or `/var/lib/arcane-uplink` (Linux) when it runs as a privileged service, and under a per-user data directory (console mode, or the UI's degraded fallback) otherwise - override either with `--data-dir` or the `ARCANE_UPLINK_DATA_DIR` env var

### Test and lint before committing

```powershell
cargo xtask lint
cargo xtask typecheck
cargo xtask test
```

`lint` runs `cargo fmt --check`, `cargo clippy -D warnings`, `cargo deny check licenses`, `eslint`, `prettier --check` and the JS licence check

`test` runs `cargo test --workspace` plus `pnpm -C ui test`; add `--all-features` to also exercise `https-checks` (needs a C toolchain - see `CONTRIBUTING.md`)

`cargo xtask smoke` builds and starts the agent against a scratch data directory and asserts every pillar responds over real IPC

### Generated TypeScript types

```powershell
cargo xtask gen-ts
```

Regenerates `ui/src/app/ipc/pillars/generated/` from `uplink-proto`'s pillar message types - commit the result

`cargo xtask gen-ts --check` verifies the committed output is current without writing to it (what CI runs)

### Where to look

`.claude/memories/repo/project-map.md` maps every area of the repo

`CONTRIBUTING.md` covers parallel-work rules and the full `xtask`/`scripts` command table

