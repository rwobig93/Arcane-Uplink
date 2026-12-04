# Building

Audience: developers who build the agent and app, or produce release installers.

## Development build

```powershell
cargo xtask build
```

Runs `cargo build -p uplink-agent -p uplink-app`. A plain build stays default-featured, so it needs no C toolchain.

## Release packages

```powershell
cargo xtask build --release
```

Packages the release installers:

- Windows: `scripts/ci/Build-Windows.ps1` writes the NSIS installer to `target/release/dist`. Needs `cargo-packager` 0.11.8 (`cargo install cargo-packager --version 0.11.8 --locked`). See [`packaging/windows/README.md`](../../packaging/windows/README.md).
- Linux: `packaging/linux/build-packages.sh` writes the deb, rpm and AppImage to `target/release/bundle`. Needs `cargo-packager` 0.11.8 and `cargo-generate-rpm` 0.21.1. See [`packaging/linux/README.md`](../../packaging/linux/README.md).

Release builds always enable the agent's `https-checks` feature (HTTP and TLS service checks). See [Building with/without `https-checks`](../../CONTRIBUTING.md#building-withwithout-https-checks) for what it needs.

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
