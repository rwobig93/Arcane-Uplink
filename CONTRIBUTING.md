# Contributing

Audience: contributors who change Arcane Uplink's code, scripts or documentation.

Start with the [development docs](docs/development/README.md) to build and run the project and the [architecture overview](docs/architecture/overview.md) for how the parts fit. Report security problems privately, as [SECURITY.md](SECURITY.md) describes.

## Where things live

- Source, merge requests and pipelines: GitLab, `https://gitlab.wobig.tech/applications/arcane-uplink`. Open merge requests there
- Releases, issues and feature requests: GitHub, `https://github.com/rwobig93/Arcane-Uplink` (issues through `/issues/new/choose`)
- The GitHub repository is a read-only mirror: pull requests opened there are not merged

## Parallel work rules

Work is split so that several contributors can change the code at once, each
owning a crate, module or directory so changes don't collide on the same
files. To keep that working:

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
- **`crates/uplink-app/src/features/mod.rs` is append-only.** It holds the
  `Route` and `FeatureMessage` enums and the module declarations; the feature
  set is fixed, so feature changes normally do not edit it. Each feature owns
  only its own `crates/uplink-app/src/features/<feature>/` directory.
- **`crates/uplink-collectors/src/<pillar>/<os>/`** is owned exclusively by
  the change implementing that pillar/OS combination - no file overlap with
  other pillars or OSes.
- **`crates/uplink-app/src/kit/` and `crates/uplink-app/src/theme/`** (the
  component kit and design tokens) are shared: add a new component in its own
  file and append its `mod` line; do not change an existing component's
  public API from a feature change. `platform/mod.rs` and `kit/mod.rs` already
  declare every module. `crates/uplink-host/src/events.rs` is append-only
  (new `HostEvent` variants go last). See `docs/architecture/contracts.md`,
  "iced app file ownership".

## Conventional Commits

Every commit subject on an MR, and the MR title, must follow [Conventional Commits 1.0](https://www.conventionalcommits.org/en/v1.0.0/):

```text
<type>[(<scope>)][!]: <description>
```

e.g. `feat(network): add per-host history view`, `fix!: drop the v1 IPC
handshake`. The MR pipeline's `commits:conventional` job enforces it with
`cargo xtask version lint <MR base>..<MR head> --title "<MR title>"`
(`scripts/ci/lint-commits.sh`). Merge commits are ignored; history before
the MR base is exempt. A leading `Draft:` marker on the title is stripped
before linting. Renaming the MR does not re-run the pipeline - re-run the
job after fixing the title.

Merges to `main` keep the MR's commits (no squash), so every commit subject
is what the release tooling reads. Commit descriptions are the release notes,
so write them for someone using the app.

Every merge to `main` releases when something release-worthy landed since
the latest `v*` tag (`cargo xtask version next`):

| Commit | Release |
|---|---|
| `!` after the type/scope, or a `BREAKING CHANGE:` footer | major (minor while the version is `0.x`; the 0.x rule stops applying from `1.0.0`) |
| `feat` | minor |
| `fix`, `perf`, `refactor` | patch |
| `docs`, `ci`, `chore`, `test`, `style`, `build` only | none - the release pipeline skips cleanly |

A `Release-As: X.Y.Z` footer on any commit since the latest tag sets the next version explicitly, overriding the table (for example `Release-As: 1.0.0` cuts `1.0.0` from `0.x`). The value must be a plain `X.Y.Z` strictly above the latest tag - `commits:conventional` rejects a malformed footer and `version next` ignores one that is not above the tag. Releases are tag-only: CI stamps
the version into the job workspace (`cargo xtask version write`) and creates
tag `v<version>` on the merge commit - nothing is committed back.

### Changelog and release notes

The changelog and every release's notes are generated from the commits with
[git-cliff](https://git-cliff.org) 2.14.2 (`cargo install --locked
git-cliff@2.14.2`; the CI image pins the same release), configured in
[`cliff.toml`](cliff.toml). Nothing is curated by hand and `CHANGELOG.md` is
not committed:

| Command | Output |
|---|---|
| `cargo xtask changelog [--version X.Y.Z] [--output <file>]` | The whole history as `CHANGELOG.md` (gitignored); commits since the latest `v*` tag form `[Unreleased]`, or `[X.Y.Z]` with `--version` |
| `cargo xtask version notes [--version X.Y.Z]` | One release's section, without its heading: an existing `v<X.Y.Z>` tag renders that release, otherwise the commits since the latest `v*` tag up to `HEAD` (`CI_COMMIT_SHA` in CI) |
| `cargo xtask version notes --version X.Y.Z --summary <release-url>` | The short plain text `latest.json` carries for the app's Updates view: up to five changes listed, else counts per group, then the release page link |

The notes list, in this order and only when they have entries, Breaking
changes (any type or scope with `!` or a `BREAKING CHANGE:` footer), New
features (`feat`), Fixes (`fix`) and Performance (`perf`). The sections are
`##` headings in one release's notes and `###` in `CHANGELOG.md`. Each entry is
`- **Scope:** Message ([short sha](commit link))`, the scope and message with a
first capital, `-` and `_` in the scope shown as spaces, no full stop at the
end, and a `BREAKING CHANGE:` text added as a second sentence. Entries are
sorted by scope, then message, with unscoped entries last, and an entry that
repeats within a section is listed once. Other types, the `ci`, `xtask`, `docs`
and `scripts` scopes and commits that are not Conventional Commits are left
out unless breaking; a release with nothing to list reads "Maintenance release
with internal improvements".

In CI, `version:check` renders the notes a merge would publish and their
summary, so a broken `cliff.toml` or Markdown left in the summary fails the
MR. The release pipeline renders them over
`<previous v* tag>..<merge commit>`: `release:publish` adds the Install and
Verify blocks to the sections (`scripts/ci/release-notes.sh`),
`release:manifest` puts the summary in `latest.json`.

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
always enable it explicitly.

## Checks

[Testing](docs/development/testing.md) explains when to run which check. `cargo xtask verify` (wrappers `scripts/verify.{ps1,sh}`) runs every repository
check in a fixed order and ends with one PASS / FAIL / SKIPPED table.

| Mode | Steps |
|---|---|
| `--quick` (default) | `fmt`, `clippy`, `tests`, `lint` (cargo-deny licences) |
| `--full` | quick plus `deny`, `notices`, `ci-check` (`scripts/ci/check-gitlab-ci.py` via `uv`), `pester`, `linux-clippy`, `linux-tests`, `verify-units`, `scriptlet-upgrade`, `cross-version-upgrade`, `agent-no-ca`, `linux-runtime` |

- `--only a,b` runs just the named steps (any mode); `--skip a,b` removes steps.
- Docker steps (Linux clippy/tests, units, upgrade tests, no-CA agent, Linux
  runtime harness) are SKIPPED with a reason when docker is missing; the
  scriptlet, cross-version and runtime steps also need a daemon that allows
  privileged containers (not rootless).
- Exit code: 0 all passed, 1 a step failed, 2 `--full` skipped a step. Pass
  `--allow-skip` to accept skips (for example on a machine without docker).
- Run `--full` once before you hand work over, not after every small change.

## CI

GitLab CI lives in `.gitlab-ci.yml` and `.gitlab/ci/*.yml`. Check the structure offline before pushing with `uv run --with pyyaml python scripts/ci/check-gitlab-ci.py`

| Runner tag | Executor | Runs |
|---|---|---|
| `general` | Docker, not privileged | Every Linux job in the pinned `ui-build` image (`UI_BUILD_TAG` at `UI_BUILD_DIGEST`); no pipeline builds it |
| `windows` | Shell, Windows PowerShell 5.1 | Every Windows job |

A merge request pipeline is lean and fully automatic: every job is required (no manual jobs, no `allow_failure`), so a green pipeline means the MR is ready for production. As a `needs:` DAG it runs `commits:conventional`, `lint:linux`, `lint:windows`, `test:linux`, `test:windows`, `version:check`, `scan:secrets`, and the unsigned production builds `build:linux` and `build:windows` (artifacts kept 7 days). Merges are fast-forward, so `main` repeats none of it: it runs the `release` child pipeline (clean-checkout rebuild, sign, manifest, publish, create).

`scan:secrets` runs gitleaks over the commits the MR adds. A false positive is triaged into `scripts/ci/gitleaks-baseline.json` with `sh scripts/ci/scan-secrets.sh --baseline` (needs docker); a true leak means rotating the secret. The release pipeline adds `release:sbom` (CycloneDX archives, no secrets) and `release:sign`, which reads the protected `UPDATER_SIGNING_KEY` and `UPDATER_SIGNING_KEY_PASSWORD` variables. See [release cut](docs/development/release-cut.md) for the setup and the first-release checks.

The privileged Docker lab suites (network, eBPF, reachability, distro installs) are not CI jobs because no privileged runner exists. Run them locally with Docker (Docker Desktop with Git Bash on Windows, or Linux), all at once through `cargo xtask verify --full` or individually:

| Suite | Local command |
|---|---|
| network | `cargo xtask test-network-linux all-unprivileged` |
| live eBPF | `cargo xtask test-network-linux live-ebpf` |
| reachability | `cargo xtask test-reachability-netns` |
| installs | `cargo xtask test-installs-linux <debian\|ubuntu\|fedora\|arch\|opensuse>` |

Changing anything under `docker/ui-build/` changes the CI image tag: push a new image with `scripts/publish-ui-build-image` (see `docs/development/building.md`), which updates `UI_BUILD_TAG` and `UI_BUILD_DIGEST` in `.gitlab/ci/templates.yml`

## Scripts

All repeatable processes (build, test, lint, dev) are implemented
once in the `xtask` crate (`xtask/src/main.rs`) and invoked via
`cargo xtask <command>` (aliased in `.cargo/config.toml`). This keeps
Windows and Linux behaviour identical - no PowerShell/bash logic duplication.

`scripts/*.ps1` and `scripts/*.sh` are thin wrappers that just `cd` to the
repo root and call the matching `cargo xtask` command, so CI and developers
can invoke either the OS-native script or `cargo xtask` directly with the
same result:

| Script | xtask command | What it runs |
|---|---|---|
| `scripts/build.{ps1,sh}` | `cargo xtask build` | `cargo build -p uplink-agent -p uplink-app` (debug); with `--release`, packages the installers instead - `scripts/ci/Build-Windows.ps1` (NSIS) or `packaging/linux/build-packages.sh` (deb, rpm, AppImage) |
| `scripts/test.{ps1,sh}` | `cargo xtask test` | `cargo test --workspace` + the `scripts/perf` Pester specs (skipped without PowerShell) |
| `scripts/lint.{ps1,sh}` | `cargo xtask lint` | `cargo fmt --check`, `cargo clippy -D warnings`, `cargo deny check`, `cargo xtask notices --check` |
| `scripts/dev.{ps1,sh}` | `cargo xtask dev` | `cargo run -p uplink-app` (start an agent first with `cargo xtask agent`) |

`cargo xtask license` (licence check only), `cargo xtask notices [--check]`
(regenerate or verify `THIRD_PARTY_NOTICES`) and `cargo xtask checksums [dir]`
(SHA-256 files for release artifacts) are additional release-support
commands. `cargo xtask sign-artifacts`, `verify-signature` and
`updater-manifest` implement release signing (`packaging/updater/README.md`).

More one-command-per-repeatable-process entries:

| Command | What it runs |
|---|---|
| `cargo xtask agent [--privileged]` | Builds the agent and runs it in console mode from `target/dev-agent/`; `--privileged` runs it elevated (Windows UAC prompt) for the privileged collectors. |
| `cargo xtask docker-cargo[-ui] <cargo args>` | Runs cargo in a Linux container (`-ui`: the image with the iced app's system dev packages and packaging tools, e.g. `clippy -p uplink-app --all-targets -- -D warnings`). |
| `cargo xtask smoke` | Builds and starts the agent in console mode against a scratch `target/smoke-<pid>` data directory (removed afterwards), queries `agent` status over real IPC and asserts every pillar is listed, then stops the agent. |
| `cargo xtask test-network-linux [mode]` | The Linux network collector tests in Docker (`docker/ebpf-build/run.sh`; default mode `fixtures`). |
| `cargo xtask test-installs-linux [distro...]` | The Linux install-tracker live tests in Docker (`scripts/test-installs-linux.sh`). |
| `cargo xtask test-reachability-netns [scenario...]` | The network-namespace drop-localisation lab in Docker (`scripts/test-reachability-netns.sh`). |
| `cargo xtask build-ebpf` | Builds `crates/uplink-ebpf` (nightly + `bpf-linker`) in Docker. |

`uplink-agent console`/`service` accept `--data-dir <dir>` (or the
`ARCANE_UPLINK_DATA_DIR` env var, CLI wins) to point the store/settings/geoip
location at a scratch directory instead of the real per-user or per-machine
one - what `cargo xtask smoke` uses internally.

## UI text

Text that users read follows [docs/development/ui-text-style.md](docs/development/ui-text-style.md); shared phrases live in `crates/uplink-app/src/copy.rs`.

## Toolchain versions

- Rust: pinned via `rust-toolchain.toml` (matches the CI/dev machine's
  installed toolchain).
- Desktop UI: iced 0.14 (`crates/uplink-app`), wgpu renderer with a tiny-skia
  software fallback. iced 0.14 has no screen reader support, and its stock
  buttons are not Tab-focusable (use `kit::focus_button` for Tab stops).
- `cargo-deny` for dependency licence and advisory checking (`deny.toml`);
  `cargo xtask notices` generates `THIRD_PARTY_NOTICES` from the same
  dependency graph.
- Packaging: `cargo-packager` 0.11.8 (NSIS, deb, AppImage) and
  `cargo-generate-rpm` 0.21.1.
- Changelog and release notes: `git-cliff` 2.14.2 (`cliff.toml`; pinned in
  `docker/ui-build/Dockerfile` and `xtask/src/changelog.rs`).

## Storage/time crate choice

The workspace uses the `time` crate (not `chrono`) for timestamps
(`uplink_core::time::Timestamp`), pre-declared in `[workspace.dependencies]`.

### Windows service restarts

A requested restart of the Windows agent service (the app's Restart service
button) stops the service with a clean exit and starts a detached PowerShell
helper that waits for `SERVICE_STOPPED` and then starts the service again
(`restart-helper.log` in the service log directory). It needs no SCM recovery
actions, so a service installed with `cargo xtask agent-install` restarts the
same way as an installed one. If the helper cannot start, the agent exits with
code 75 and only the installer's SCM recovery actions bring it back. Real
crashes always use the SCM recovery actions.
