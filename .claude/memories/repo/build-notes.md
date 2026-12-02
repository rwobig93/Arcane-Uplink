# Build and test notes

Verified on the Windows dev machine during the iced migration (2026-12).

- `cargo test --workspace` can crash rustc (`STATUS_STACK_BUFFER_OVERRUN`, `rust_oom`, "rlib format" errors) under default job parallelism, especially with concurrent builds or rust-analyzer running. Rerun with `CARGO_INCREMENTAL=0` and `-j 4` before treating it as a code failure. Scope builds to the crate (`cargo clippy -p <crate> --all-targets -- -D warnings`).
- `Cargo.lock`: never run a bare `cargo update`. If `wgpu-hal` fails with E0308/E0277, run `cargo update -p gpu-allocator --precise 0.27.0`.
- This clone has `core.autocrlf=true`, so `cargo fmt --check` can flag CRLF in untouched files. CR-only diffs vanish on `git add`; use `git diff --ignore-cr-at-eol --stat` to see real changes.
- `cargo xtask lint` includes `cargo xtask notices --check`; after a dependency change run `cargo xtask notices` and commit `THIRD_PARTY_NOTICES`.
- Linux cross-checks from Windows (`cargo check --target x86_64-unknown-linux-gnu`) fail locally for the agent (no linux gcc for cc-rs) and for `uplink-app` (system pkg-config libraries); use `cargo xtask docker-cargo-ui <cargo args>` (the `docker/ui-build` image with the iced system dev packages and packaging tools) for real Linux clippy/test. `uplink-host` Linux checks work natively.
- Release builds enable the agent `https-checks` feature (needs a C toolchain); plain debug builds do not.
- Packaging needs `cargo-packager` 0.11.8 (Windows and Linux) and `cargo-generate-rpm` 0.21.1 (Linux). `scripts/ci/Build-Windows.ps1` pre-seeds NSIS 3.13 into `%LOCALAPPDATA%\.cargo-packager\NSIS` because cargo-packager would download 3.09 (CVE-2025-43715) and fails if makensis is older than 3.11.
- `HostEvent` variants (`crates/uplink-host/src/events.rs`) are append-only.
- Parallel subagents: give each non-overlapping files; only one may drive the running app at a time.
- Edits that widen the agent privilege boundary (`crates/uplink-agent/src/authz.rs`, `reachability/consent.rs`) are refused by the auto-mode safety classifier even with a relayed approval; the user must allow the edit directly first.
- GitLab runners: `general` is an UNPRIVILEGED Docker executor - docker:dind fails (`mount: permission denied`, no `/certs/client` volume) and buildah cannot unshare; build images with kaniko (`image:ui-build`, `scripts/ci/build-ui-image.sh`, busybox sh, no git - `scripts/ci/git-tree-hash.sh` computes the tag's tree hash). `windows` is a shell executor running Windows PowerShell 5.1. dind suites only run on a runner named by the `PRIVILEGED_RUNNER_TAG` project variable; otherwise they are manual + allow_failure.
