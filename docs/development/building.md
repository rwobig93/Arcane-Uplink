# Building

Audience: developers who build the agent and app, or produce release installers.

## Development build

```powershell
cargo xtask build
```

Runs `cargo build -p uplink-agent -p uplink-app`. A plain build stays default-featured, so it needs no C toolchain.

A release build that runs beside an installed Arcane Uplink, for measurements, needs the `dev-identity` feature and its own target folder, never `target/release`, which packaging reads:

```powershell
cargo build --release -p uplink-app -p uplink-agent --features uplink-app/dev-identity,uplink-agent/dev-identity --target-dir target/dev-identity
```

## Release packages

```powershell
cargo xtask build --release
```

Packages the release installers:

- Windows: `scripts/ci/Build-Windows.ps1` writes the NSIS installer to `target/release/dist`. Needs `cargo-packager` 0.11.8 (`cargo install cargo-packager --version 0.11.8 --locked`). See [`packaging/windows/README.md`](../../packaging/windows/README.md).
- Linux: `packaging/linux/build-packages.sh` writes the deb, rpm, AppImage and Flatpak bundle to `target/release/bundle`. Needs `cargo-packager` 0.11.8, `cargo-generate-rpm` 0.21.1, `appstreamcli` and `flatpak`. See [`packaging/linux/README.md`](../../packaging/linux/README.md).

Release builds always enable the agent's `https-checks` feature (HTTP and TLS service checks). See [Building with/without `https-checks`](../../CONTRIBUTING.md#building-withwithout-https-checks) for what it needs.

## Release guards and reproducibility

The CI build scripts (`scripts/ci/build-linux.sh`, `scripts/ci/Build-Windows.ps1`) run three checks:

- Release guard: the built `uplink-ui` and `uplink-agent` must not contain any string from `scripts/ci/release-markers.txt` (test-only environment variables). `scripts/ci/check-release-binaries.sh <path>...` runs the same check by hand, and `release:publish` scans `dist/` again before uploading.
- Size ceilings: every file in `dist/` must stay under its ceiling in `scripts/ci/artifact-size-ceilings.txt`, and `dist/` under `@total`. The ceilings stop unwanted growth; the GitLab per-job artifact limit on the CI instance (2 GB) is far above them. `scripts/ci/check-artifact-sizes.sh <dist-dir>` runs it by hand.
- Locked dependencies: every release build uses `--locked`.

Builds set `SOURCE_DATE_EPOCH` to the commit time and remap the checkout path (`--remap-path-prefix`), so two builds of one commit on the same toolchain image should produce identical Linux binaries. To compare, build twice with `cargo xtask docker-cargo-ui build --release --locked` (same `RUSTFLAGS` and `SOURCE_DATE_EPOCH` both times) and compare `sha256sum` of `uplink-ui` and `uplink-agent`.

Not reproducible across runs: the NSIS installer and the AppImage embed build timestamps, and binaries are not comparable across operating systems or toolchain versions.

## Linux system packages

The iced desktop app needs development packages for windowing, GPU and D-Bus:

```text
pkg-config build-essential libssl-dev libdbus-1-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libx11-dev libx11-xcb-dev libxcb1-dev libxcursor-dev libxi-dev libxrandr-dev libvulkan-dev libegl1-mesa-dev libfontconfig1-dev
```

This is the list `docker/ui-build/Dockerfile` installs. To avoid installing them, run cargo inside that image:

```bash
cargo xtask docker-cargo-ui <cargo args>
```

## Refreshing the CI image

No pipeline builds the `ui-build` image. A human builds and pushes it with `scripts/publish-ui-build-image.sh` (or `.ps1`), and the CI variables `UI_BUILD_TAG` and `UI_BUILD_DIGEST` in `.gitlab/ci/templates.yml` pin the result.

Refresh it when:

- anything under `docker/ui-build/` changes
- `rust-toolchain.toml` changes
- you deliberately want newer OS packages in the image

Steps:

1. Commit the `docker/ui-build/` or `rust-toolchain.toml` change. The script refuses to run on a dirty tree, so the tag always matches the content.
2. Log in with a credential that has `write_registry`: `docker login <registry>`.
3. Run the script, for example `scripts/publish-ui-build-image.sh --image <registry>/<group>/<project>/ui-build --update-variables`. The image defaults to `$CI_REGISTRY_IMAGE/ui-build`. Use `--no-push` (`-NoPush`) to build only.
4. Commit the `templates.yml` change and push it.

The tag is `<rust-toolchain.toml channel>-<first 12 characters of the git tree hash of docker/ui-build/>`.

## Other tooling

- Changelog and release notes: `git-cliff` 2.14.2 (`cargo install --locked git-cliff@2.14.2`). See [Changelog and release notes](../../CONTRIBUTING.md#changelog-and-release-notes).
- Docker, only for `cargo xtask test-network-linux`, `test-installs-linux`, `test-reachability-netns` and `build-ebpf`.

## Reclaiming Docker disk

The Linux checks keep their build output in Docker volumes inside `docker_data.vhdx`, which never shrinks on its own. `scripts/Clear-DockerBuildCache.ps1` removes this repo's Linux target volumes, prunes unused images and trims the build cache (`-WhatIf` previews). Add `-Compact` (elevated, Hyper-V module) to shut down WSL and compact the vhdx, or `-RegisterScheduledTask` for a weekly elevated compaction.
