# Build and test notes

Verified on the Windows dev machine during the iced migration (2026-12).

- `cargo test --workspace` can crash rustc (`STATUS_STACK_BUFFER_OVERRUN`, `rust_oom`, "rlib format" errors) under default job parallelism, especially with concurrent builds or rust-analyzer running. Rerun with `CARGO_INCREMENTAL=0` and `-j 4` before treating it as a code failure. Scope builds to the crate (`cargo clippy -p <crate> --all-targets -- -D warnings`).
- `Cargo.lock`: never run a bare `cargo update`. If `wgpu-hal` fails with E0308/E0277, run `cargo update -p gpu-allocator --precise 0.27.0`.
- This clone has `core.autocrlf=true`, so `cargo fmt --check` can flag CRLF in untouched files. CR-only diffs vanish on `git add`; use `git diff --ignore-cr-at-eol --stat` to see real changes.
- `cargo xtask lint` includes `cargo xtask notices --check`; after a dependency change run `cargo xtask notices` and commit `THIRD_PARTY_NOTICES`.
- Linux cross-checks from Windows (`cargo check --target x86_64-unknown-linux-gnu`) fail locally for the agent (no linux gcc for cc-rs) and for `uplink-app` (system pkg-config libraries); use `cargo xtask docker-cargo-ui <cargo args>` (the `docker/ui-build` image with the iced system dev packages and packaging tools) for real Linux clippy/test. `uplink-host` Linux checks work natively. It already sets `CARGO_TARGET_DIR=/target`; never pass `--target-dir /work/...` from Git Bash - MSYS rewrites it to `C:/Program Files/Git/work/...` and the container builds into a stray `C:` dir in the repo (set `MSYS_NO_PATHCONV=1` if a container path must be passed).
- Release builds enable the agent `https-checks` feature (needs a C toolchain); plain debug builds do not.
- Packaging needs `cargo-packager` 0.11.8 (Windows and Linux) and `cargo-generate-rpm` 0.21.1 (Linux). `scripts/ci/Build-Windows.ps1` pre-seeds NSIS 3.13 into `%LOCALAPPDATA%\.cargo-packager\NSIS` because cargo-packager would download 3.09 (CVE-2025-43715) and fails if makensis is older than 3.11.
- `HostEvent` variants (`crates/uplink-host/src/events.rs`) are append-only.
- Parallel subagents: give each non-overlapping files; only one may drive the running app at a time.
- Edits that widen the agent privilege boundary (`crates/uplink-agent/src/authz.rs`, `reachability/consent.rs`) are refused by the auto-mode safety classifier even with a relayed approval; the user must allow the edit directly first.
- GitLab runners: `general` is an UNPRIVILEGED Docker executor - docker:dind fails (`mount: permission denied`, no `/certs/client` volume) and buildah cannot unshare; no pipeline builds images: the `ui-build` image is pushed by hand with `scripts/publish-ui-build-image` and pinned by `UI_BUILD_TAG` + `UI_BUILD_DIGEST`. `windows` is a shell executor running Windows PowerShell 5.1. CI has no dind or privileged suites; those run locally via `cargo xtask verify --full`.
- Disk: a full `verify --full` plus Linux Docker checks grows `target/debug/incremental` past 100 GB; at 0 bytes free Docker Desktop fails to start ("unable to start") until space is freed and its VHD compacted. Run all-features tests with `CARGO_INCREMENTAL=0`.
- Docker cache volumes per check: `arcane-uplink-linux-target`, `arcane-uplink-cargo-registry`, `arcane-uplink-rustup` (verify), `arcane-uplink-net-linux-*` (test-network-linux), `arcane-uplink-reachability-*` (test-reachability-netns), `uplink-installs-linux-target` (test-installs-linux).
- rustls: the agent links both aws-lc-rs (reqwest) and ring (lettre), so `ClientConfig::builder()` panics; always use `builder_with_provider`.
- `-p uplink-collectors` alone on Linux needs `once_cell/std` (hickory-proto enables `critical-section` without a provider); full workspace builds hide this.
