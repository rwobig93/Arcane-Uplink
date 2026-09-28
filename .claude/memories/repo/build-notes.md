# Build and test notes

Verified 2026-09-28 during phase 20 on the Windows dev machine.

- `cargo test --workspace` can crash rustc (`STATUS_STACK_BUFFER_OVERRUN`, `rust_oom`, "rlib format" errors) under default job parallelism, especially with concurrent builds or rust-analyzer running. Rerun with `CARGO_INCREMENTAL=0` and `-j 4` before treating it as a code failure.
- This clone has `core.autocrlf=true`, so `cargo fmt --check` and prettier `format:check` flag CRLF in hundreds of untouched files. CR-only diffs vanish on `git add`; use `git diff --ignore-cr-at-eol --stat` to see real changes.
- `ui/src/app/shell/routing.test.tsx` takes ~4.1s of its 5s limit alone and times out under full-suite parallelism; a lone failure there is not evidence of a regression.
- `uplink-ui` builds need the staged sidecar (`cargo xtask stage-sidecar`); a parallel build can restage or remove it mid-run.
- Parallel subagents: only one may drive the running app over CDP at a time; `cargo xtask gen-ts` regenerates every pillar, so run it last and check with `--check`.
- Edits that widen the agent privilege boundary (`crates/uplink-agent/src/authz.rs`, `reachability/consent.rs`) are refused by the auto-mode safety classifier even with a relayed approval; the user must allow the edit directly first.
