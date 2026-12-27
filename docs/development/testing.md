# Testing

Audience: developers who check changes before committing.

## Lint and test

```powershell
cargo xtask lint
cargo xtask test
```

- `lint` runs `cargo fmt --check`, `cargo clippy -D warnings`, `cargo deny check` and `cargo xtask notices --check` (fails when `THIRD_PARTY_NOTICES` is stale).
- `test` runs `cargo test --workspace --no-fail-fast`, so every crate's failures are reported in one run, plus the `scripts/perf` Pester specs (skipped without PowerShell). Add `--all-features` to also exercise `https-checks`, which needs a C toolchain - see [Building with/without `https-checks`](../../CONTRIBUTING.md#building-withwithout-https-checks).
- To run one crate or test, call cargo directly: `cargo test -p uplink-agent <filter>`.
- Unused dependencies: run `cargo install cargo-machete` once, then `cargo machete --with-metadata` (about 10 seconds, also in `crates/uplink-ebpf`); it is not part of `lint` because it needs a separate tool install. A dependency referenced only by `build.rs` or a `#[serde(with = "...")]` path is listed under `[package.metadata.cargo-machete] ignored` in its crate manifest
- Lint policy: the workspace `[workspace.lints.clippy]` table warns on `unwrap()` and denies `dbg!`, `todo!` and `unimplemented!`; tests may unwrap (`.clippy.toml`, plus `#![allow(clippy::unwrap_used)]` in integration test and example roots). Production code uses `expect("reason")` only for real invariants

### rustc crashes during tests

On the Windows development machine, `cargo test --workspace` can crash rustc (`STATUS_STACK_BUFFER_OVERRUN`, `rust_oom` or "rlib format" errors) under default parallelism, mostly when another build or rust-analyzer is running. Treat that as an environment failure, not a code failure, and rerun with less parallelism:

```powershell
$env:CARGO_INCREMENTAL = '0'
cargo test --workspace --no-fail-fast -j 4
```

Scope the run to one crate with `-p <crate>` when you only changed that crate.

### Linux code from Windows

Linux-only code does not compile on a Windows host. Run cargo in the CI image instead, which carries the iced system packages:

```powershell
cargo xtask docker-cargo-ui clippy -p uplink-app --all-targets -- -D warnings
cargo xtask docker-cargo-ui test -p uplink-collectors
```

This needs Docker. See [Building](building.md#linux-system-packages).

## Smoke check

```powershell
cargo xtask smoke
```

Builds and starts the agent against a scratch data directory and asserts every pillar responds over real IPC.

## Third-party notices

```powershell
cargo xtask notices
```

Regenerates `THIRD_PARTY_NOTICES` after a dependency change. Commit the result.

## Full sweep

```powershell
cargo xtask verify
```

Runs every repository check in a fixed order and ends with a PASS / FAIL / SKIPPED table.

| Mode | Steps | Time |
|---|---|---|
| `--quick` (default) | `fmt`, `clippy`, `tests`, `lint` | Minutes on a warm build |
| `--full` | Quick plus `deny`, `notices`, `ci-check`, `pester`, `linux-clippy`, `linux-tests`, `verify-units`, `scriptlet-upgrade`, `cross-version-upgrade`, `agent-no-ca`, `linux-runtime` | About 2 hours, mostly the Docker steps |

Run `--quick` before committing and `--full` once at the end of a larger piece of work. Docker steps are skipped with a reason when Docker is missing, and `--full` then exits 2 unless you pass `--allow-skip`. The step list lives in `steps()` in `xtask/src/verify.rs`; flags and exit codes are in [CONTRIBUTING.md "Checks"](../../CONTRIBUTING.md#checks).

## Pester specs

PowerShell scripts are tested with Pester. `cargo xtask test` and the `pester` step run `scripts/perf/tests/Run-PesterTests.ps1`. Other specs sit beside their scripts: `scripts/tests/`, `scripts/docs/tests/` and `packaging/windows/tests/`. Run one with `Invoke-Pester <file>`.

## Documentation checks

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/docs/Test-DocLinks.ps1
```

Fails on a relative link, heading anchor or image in tracked Markdown that does not resolve, and warns about images in `docs/user/images/` that nothing references. `cargo xtask lint` runs it.

### Capturing user-guide screenshots

`scripts/docs/Capture-DocScreenshots.ps1` rebuilds the images in `docs/user/images/` from a built `uplink-ui` and the shot plan `scripts/docs/doc-screenshots.json`. It drives the real window with mouse and keyboard input and saves it with `PrintWindow`, so it runs on Windows in an interactive session. Every screenshot in the docs is therefore a Windows screenshot, and the Linux app looks the same apart from window decoration and fonts. The script header lists the plan fields (`route`, `theme`, `clicks`, `uiState` and so on). It drives development builds only, with their own settings and agent, so an installed Arcane Uplink may stay running; close any other development instance first. Its windows can still cover the captured ones, so move installed widgets out of the way.

The 1.0 set was captured on 2026-12-13 from the demo agent (`-Demo`) with a 1.0.0 stamped build on Windows 11, window 1280x800, then compressed losslessly with `oxipng -o 4 --strip safe`. The scripted entries are all produced; the entries flagged `manual` in the plan are not captured and no page references them. When recapturing only `about` and `settings-updates`, stamp the version first (`cargo xtask version write <version>`) and build `uplink-app`, because both show the version.
