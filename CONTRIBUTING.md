# Contributing

## Parallel work rules

Arcane Uplink's plan (`temp/todo/00-overview.md`) is executed as a set of
mostly-parallel work items, each owning its own crate/module/directory so
independent agents/contributors don't collide on the same files. To keep
that promise:

- **Never edit the root `Cargo.toml`.** Shared dependency versions live once
  in `[workspace.dependencies]` (tokio, serde, serde_json, thiserror, anyhow,
  tracing, tracing-subscriber, time, uuid, parking_lot). If your crate needs
  one of these, reference it with `dep = { workspace = true }` in your own
  crate's `Cargo.toml` - do not add a second, differently-versioned copy.
  If you need a dependency that isn't already declared at the workspace
  level, add it with an explicit version **in your own crate's
  `Cargo.toml`** instead of adding it to the root.
- **`crates/uplink-proto/src/lib.rs` is append-only.** Add your pillar's
  message types in your own `crates/uplink-proto/src/<pillar>.rs` and append
  a single `pub mod <pillar>;` line - never edit another pillar's line or
  file.
- **`ui/src/app/routes.tsx` is append-only.** Each phase-3 UI item adds or
  adjusts only its own route entry, pointing at its own
  `ui/src/features/<feature>/` module.
- **`crates/uplink-collectors/src/<pillar>/<os>/`** is owned exclusively by
  the item implementing that pillar/OS combination - no file overlap with
  other pillars or OSes.
- **`ui/src/design/`** is owned exclusively by item 1-4 (design system) until
  that item lands.

## Conventional Commits

Every commit subject on an MR, and the MR title (it becomes the squash commit
on `main`), must follow [Conventional Commits 1.0](https://www.conventionalcommits.org/en/v1.0.0/):

```
<type>[(<scope>)][!]: <description>
```

e.g. `feat(network): add per-host history view`, `fix!: drop the v1 IPC
handshake`. The MR pipeline's `commits:conventional` job enforces it with
`cargo xtask version lint <MR base>..<MR head> --title "<MR title>"`
(`scripts/ci/lint-commits.sh`). Merge commits are ignored; history before
the MR base is exempt. A leading `Draft:` marker on the title is stripped
before linting. Renaming the MR does not re-run the pipeline - re-run the
job after fixing the title.

Every merge to `main` releases when something release-worthy landed since
the latest `v*` tag (`cargo xtask version next`):

| Commit | Release |
|---|---|
| `!` after the type/scope, or a `BREAKING CHANGE:` footer | major (minor while the version is `0.x`) |
| `feat` | minor |
| `fix`, `perf`, `refactor` | patch |
| `docs`, `ci`, `chore`, `test`, `style`, `build` only | none - the release pipeline skips cleanly |

The first release is the declared `0.1.0`. Releases are tag-only: CI stamps
the version into the job workspace (`cargo xtask version write`) and creates
tag `v<version>` on the merge commit - nothing is committed back.

## eBPF crate (Linux-only)

`crates/uplink-ebpf` is **not** a member of the root Cargo workspace (see the
`exclude` list in root `Cargo.toml`). Reasons:

1. It only builds on Linux (BPF bytecode target + `bpf-linker`/`aya`
   toolchain), which would break `cargo check --workspace` on Windows.
2. It is dual licensed `MIT OR GPL-2.0-only` to satisfy the Linux kernel's
   GPL-only BPF helper requirement, whereas the rest of the workspace is
   plain MIT.

Build/check it explicitly and only on Linux (or in a Linux Docker container),
e.g. `cd crates/uplink-ebpf && cargo check` on a Linux host, or
`cargo xtask build-ebpf` (see the Scripts table below).

## Building with/without `https-checks`

Plain `cargo build`/`cargo xtask build`/`cargo xtask test` leave the
HTTP(S)/TLS service checks' `https-checks` feature off (needs a C toolchain
for rustls' `aws-lc-sys`), so local dev works without one. Build or test with
it on via `cargo build -p uplink-agent --features https-checks` / `cargo
xtask test --all-features` (the latter needs that toolchain). Release builds
(`cargo xtask build --release`, the GitLab `build:*` jobs in `.gitlab/ci/build.yml`)
always enable it explicitly - see 2026-09-15 decision, item 5-4 step 1.

## Scripts

All repeatable processes (build, test, lint, typecheck, dev) are implemented
once in the `xtask` crate (`xtask/src/main.rs`) and invoked via
`cargo xtask <command>` (aliased in `.cargo/config.toml`). This keeps
Windows and Linux behaviour identical - no PowerShell/bash logic duplication.

`scripts/*.ps1` and `scripts/*.sh` are thin wrappers that just `cd` to the
repo root and call the matching `cargo xtask` command, so CI and developers
can invoke either the OS-native script or `cargo xtask` directly with the
same result:

| Script | xtask command | What it runs |
|---|---|---|
| `scripts/build.{ps1,sh}` | `cargo xtask build` | `cargo build --workspace` + `pnpm --dir ui build` + `cargo build -p uplink-ui --features tauri/custom-protocol` (embeds the frontend, so the `uplink-ui` exe never loads the Vite dev server URL) |
| `scripts/test.{ps1,sh}` | `cargo xtask test` | `cargo test --workspace` + `pnpm --dir ui test` |
| `scripts/lint.{ps1,sh}` | `cargo xtask lint` | `cargo fmt --check`, `cargo clippy -D warnings`, `cargo deny check licenses`, `pnpm --dir ui lint`, `pnpm --dir ui format:check`, `pnpm --dir ui license:check` |
| `scripts/typecheck.{ps1,sh}` | `cargo xtask typecheck` | `pnpm --dir ui typecheck` (`tsc --noEmit`) |
| `scripts/dev.{ps1,sh}` | `cargo xtask dev` | `pnpm --dir ui tauri dev` |

`cargo xtask license` and `cargo xtask checksums [dir]` are additional
release-support commands (Rust licence check only, and SHA-256 checksums for
release artifacts respectively) used by the release workflow.

Item 2-10's additional one-command-per-repeatable-process entries:

| Command | What it runs |
|---|---|
| `cargo xtask gen-ts [--check]` | Generates `ui/src/app/ipc/pillars/generated/` TypeScript bindings from `uplink-proto`'s pillar message types (`ts-rs`); `--check` fails if the committed output is stale. |
| `cargo xtask stage-sidecar [--release] [--target <triple>]` | Builds `uplink-agent` and stages it into `ui/src-tauri/binaries/` as the Tauri `externalBin` sidecar; `lint`/`test`/`dev`/`build` call it automatically when the staged file is missing or stale. |
| `cargo xtask smoke` | Builds and starts the agent in console mode against a scratch `target/smoke-<pid>` data directory (removed afterwards), queries `agent` status over real IPC and asserts every pillar is listed, then stops the agent. |
| `cargo xtask test-network-linux [mode]` | Item 2-5's Linux network collector tests in Docker (`docker/ebpf-build/run.sh`; default mode `fixtures`). |
| `cargo xtask test-installs-linux [distro...]` | Item 2-3's Linux install-tracker live tests in Docker (`scripts/test-installs-linux.sh`). |
| `cargo xtask test-reachability-netns [scenario...]` | Item 2-6's network-namespace drop-localisation lab in Docker (`scripts/test-reachability-netns.sh`). |
| `cargo xtask build-ebpf` | Builds `crates/uplink-ebpf` (nightly + `bpf-linker`) in Docker. |

`uplink-agent console`/`service` accept `--data-dir <dir>` (or the
`ARCANE_UPLINK_DATA_DIR` env var, CLI wins) to point the store/settings/geoip
location at a scratch directory instead of the real per-user or per-machine
one - what `cargo xtask smoke` uses internally.

## Toolchain versions (pinned at scaffold time, 2026-09-13)

- Rust: pinned via `rust-toolchain.toml` (matches the CI/dev machine's
  installed toolchain).
- Tauri: 2.11.x (CLI and core).
- Vite 8.x, React 19.x, TypeScript 6.0.x (pinned below TypeScript 7.0
  deliberately - see note below), Vitest 5.x, ESLint 10.x (flat config) with
  `typescript-eslint` 8.x, react-router 8.x.
- `cargo-deny` for Rust licence checking; `license-checker-rseidelsohn` for
  JS licence checking (same allowlist as `deny.toml`).

**Why TypeScript is pinned to `~6.0.3` instead of the newer 7.0.x line:**
TypeScript 7.0 (the Go-based compiler rewrite) has no stable programmatic
compiler API yet, so `typescript-eslint` (and therefore ESLint type-aware
linting) cannot run on it. TypeScript 6.0 is the last release on the previous
codebase and is what the rest of the toolchain (`typescript-eslint`, Vitest,
Vite) currently supports. Revisit this pin once `typescript-eslint` ships
TypeScript 7 support.

## Storage/time crate choice

The workspace uses the `time` crate (not `chrono`) for timestamps
(`uplink_core::time::Timestamp`), pre-declared in `[workspace.dependencies]`.
