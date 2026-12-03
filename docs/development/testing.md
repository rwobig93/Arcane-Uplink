# Testing

Audience: developers who check changes before committing.

## Lint and test

```powershell
cargo xtask lint
cargo xtask test
```

- `lint` runs `cargo fmt --check`, `cargo clippy -D warnings`, `cargo deny check` and `cargo xtask notices --check` (fails when `THIRD_PARTY_NOTICES` is stale).
- `test` runs `cargo test --workspace` plus the `scripts/perf` Pester specs (skipped without PowerShell). Add `--all-features` to also exercise `https-checks`, which needs a C toolchain - see [Building with/without `https-checks`](../../CONTRIBUTING.md#building-withwithout-https-checks).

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

Runs every repository check in a fixed order and ends with a PASS / FAIL / SKIPPED table. Add `--full` for the Docker-backed steps. Modes, flags and exit codes are in [CONTRIBUTING.md "Checks"](../../CONTRIBUTING.md#checks).
