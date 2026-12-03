# Build/test/clippy/package image for uplink-app (iced desktop UI) and the
# agent on Linux: the plain `rust:<channel>` image used by
# `cargo xtask docker-cargo` lacks the system development packages winit, wgpu,
# rfd and the dbus-based crates need to compile, and the packaging tools.
# No Node, pnpm or webview packages.
#
# Also the GitLab CI image for every `general` runner job:
# `.gitlab/ci/image.yml` pushes it as `$CI_REGISTRY_IMAGE/ui-build:<tag>`, so
# it additionally carries a pinned cargo-deny and git-cliff, the pinned toolchain's
# rustfmt/clippy/Windows std target (what `rust-toolchain.toml` asks for),
# cargo-packager and cargo-generate-rpm (packaging/linux/build-packages.sh
# checks the exact versions), the AppImage tools cargo-packager would
# otherwise download unpinned, and a docker CLI (the privileged suites reach
# the job's docker:dind service through `cargo xtask test-*`). Changing
# anything in this directory changes its git tree hash - update
# `UI_BUILD_TAG` in `.gitlab/ci/templates.yml`
# (`python scripts/ci/check-gitlab-ci.py` prints the expected value).
#
# The directory and image name `ui-build` are kept for registry and
# volume continuity.
#
# Deliberately `rust:${RUST_VERSION}` with no Debian codename suffix - the
# exact tag `docker_cargo` in xtask uses - not `-bookworm` (unlike
# `docker/ebpf-build/`, which has its own dedicated volumes): this image
# shares `docker-cargo`'s `arcane-uplink-linux-target` /
# `arcane-uplink-cargo-registry` volumes, and a glibc mismatch between two
# Debian releases breaks cached proc-macro `.so` artifacts across them
# (`GLIBC_2.39' not found`).
#
# The repository is bind-mounted at run time (see run.sh), never copied.
ARG RUST_VERSION=1.97.1

# docker 29.10.1-cli, index digest resolved 2026-12-01 (re-pin with
# `docker buildx imagetools inspect docker:<version>-cli`).
FROM docker:29.10.1-cli@sha256:4e60c31615e83523afbb59773b25d055c0da9edcd5f80a4c6a6eebad49de1a25 AS dockercli

FROM rust:${RUST_VERSION}

ARG CARGO_DENY_VERSION=0.20.2
# SHA-256 of cargo-deny-<version>-x86_64-unknown-linux-musl.tar.gz, pinned here
# rather than read from the .sha256 published next to the download.
ARG CARGO_DENY_SHA256=9f12ed4c49936e09b48bf862b595cde2fe64fcbd9d74dfacac6131ca824c8d5f
# git-cliff renders the changelog and release notes (cliff.toml); keep in step
# with GIT_CLIFF_VERSION in xtask/src/changelog.rs. SHA-256 of
# git-cliff-<version>-x86_64-unknown-linux-musl.tar.gz, computed from the
# release asset (its published .sha512 matched), pinned here.
ARG GIT_CLIFF_VERSION=2.14.2
ARG GIT_CLIFF_SHA256=fa21e2fc70046fcfd0e43e5e4613873ab799aff3d9dc8559c00d31b270e417d0
ARG CARGO_PACKAGER_VERSION=0.11.8
ARG CARGO_GENERATE_RPM_VERSION=0.21.1
# bpf-linker links crates/uplink-ebpf (the eBPF object the Linux packages ship).
# SHA-256 of bpf-linker-x86_64-unknown-linux-musl.tar.zst for the release tag.
ARG BPF_LINKER_VERSION=0.13.0
ARG BPF_LINKER_SHA256=0e9b2b30f68898177f1cb6f0ecbfa909a82479473a49a0ef66529fd088e3e410

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        pkg-config \
        build-essential \
        curl \
        wget \
        file \
        patchelf \
        xdg-utils \
        zstd \
        dpkg-dev \
        appstream \
        libssl-dev \
        libdbus-1-dev \
        libxkbcommon-dev \
        libxkbcommon-x11-dev \
        libwayland-dev \
        libx11-dev \
        libx11-xcb-dev \
        libxcb1-dev \
        libxcursor-dev \
        libxi-dev \
        libxrandr-dev \
        libvulkan-dev \
        libegl1-mesa-dev \
        libfontconfig1-dev \
    && rm -rf /var/lib/apt/lists/*

# Toolchain pieces rust-toolchain.toml requests, baked in so CI jobs never
# download them per run.
RUN rustup component add rustfmt clippy \
    && rustup target add x86_64-pc-windows-msvc

# Packagers, pinned to the versions packaging/linux/build-packages.sh requires.
RUN cargo install --locked --version "${CARGO_PACKAGER_VERSION}" cargo-packager \
    && cargo install --locked --version "${CARGO_GENERATE_RPM_VERSION}" cargo-generate-rpm \
    && rm -rf /usr/local/cargo/registry /usr/local/cargo/git

# cargo-packager reads its AppImage tools from <cache dir>/.cargo-packager/AppImage
# and only downloads the missing ones (unpinned). Seed them here,
# checksum-verified, and point the cache dir at the seeded location for every
# user. The linuxdeploy appimage plugin comes from its fixed
# `1-alpha-20250213-1` release, not the rolling `continuous` one whose asset
# upstream re-uploads (which broke the checksum on every rebuild).
ENV XDG_CACHE_HOME=/opt/cache
RUN set -eu; \
    dir="${XDG_CACHE_HOME}/.cargo-packager/AppImage"; \
    mkdir -p "$dir"; \
    fetch() { \
        curl -fsSL -o "$dir/$1" "$2"; \
        echo "$3  $dir/$1" | sha256sum -c -; \
        chmod 0755 "$dir/$1"; \
    }; \
    fetch AppRun-x86_64 \
        https://github.com/tauri-apps/binary-releases/releases/download/apprun-old/AppRun-x86_64 \
        f30140a43a0a59e46db21bdefdf749b9e9f2c6946e92afabbacf98b8ae73fb4f; \
    fetch linuxdeploy-x86_64.AppImage \
        https://github.com/tauri-apps/binary-releases/releases/download/linuxdeploy/linuxdeploy-x86_64.AppImage \
        e762bea85c8eb0d4b3508d46e5c1f037f717d0f9303ae3b4aafc8b04991fa1ef; \
    fetch linuxdeploy-plugin-appimage.AppImage \
        https://github.com/linuxdeploy/linuxdeploy-plugin-appimage/releases/download/1-alpha-20250213-1/linuxdeploy-plugin-appimage-x86_64.AppImage \
        992d502a248e14ab185448ddf6f6e7d25558cb84d4623c354c3af350c25fccb3; \
    chmod -R a+rX "$XDG_CACHE_HOME"

# Pinned cargo-deny (prebuilt, checksum-verified) for `cargo xtask lint`.
RUN set -eu; \
    name="cargo-deny-${CARGO_DENY_VERSION}-x86_64-unknown-linux-musl"; \
    base="https://github.com/EmbarkStudios/cargo-deny/releases/download/${CARGO_DENY_VERSION}"; \
    curl -fsSL -o "/tmp/${name}.tar.gz" "${base}/${name}.tar.gz"; \
    echo "${CARGO_DENY_SHA256}  /tmp/${name}.tar.gz" | sha256sum -c -; \
    tar -xzf "/tmp/${name}.tar.gz" -C /tmp; \
    install -m755 "/tmp/${name}/cargo-deny" /usr/local/cargo/bin/cargo-deny; \
    rm -rf "/tmp/${name}" "/tmp/${name}.tar.gz"; \
    cargo deny --version

# Nightly + rust-src and bpf-linker for `packaging/linux/build-ebpf.sh`:
# crates/uplink-ebpf builds with `-Z build-std=core` on bpfel-unknown-none under
# its own rust-toolchain.toml (nightly), so the toolchain is baked in rather
# than downloaded per job. bpf-linker is the prebuilt musl binary (bundles its
# own LLVM), checksum-verified.
RUN set -eu; \
    asset="bpf-linker-x86_64-unknown-linux-musl.tar.zst"; \
    curl -fsSL -o "/tmp/${asset}" "https://github.com/aya-rs/bpf-linker/releases/download/v${BPF_LINKER_VERSION}/${asset}"; \
    echo "${BPF_LINKER_SHA256}  /tmp/${asset}" | sha256sum -c -; \
    tar --zstd -xf "/tmp/${asset}" -C /usr/local/bin; \
    rm "/tmp/${asset}"; \
    bpf-linker --version; \
    rustup toolchain install nightly --profile minimal --component rust-src

# Pinned git-cliff (prebuilt static musl build, checksum-verified) for
# `cargo xtask changelog` and `cargo xtask version notes`.
RUN set -eu; \
    name="git-cliff-${GIT_CLIFF_VERSION}"; \
    asset="${name}-x86_64-unknown-linux-musl.tar.gz"; \
    curl -fsSL -o "/tmp/${asset}" "https://github.com/orhun/git-cliff/releases/download/v${GIT_CLIFF_VERSION}/${asset}"; \
    echo "${GIT_CLIFF_SHA256}  /tmp/${asset}" | sha256sum -c -; \
    tar -xzf "/tmp/${asset}" -C /tmp; \
    install -m755 "/tmp/${name}/git-cliff" /usr/local/cargo/bin/git-cliff; \
    rm -rf "/tmp/${name}" "/tmp/${asset}"; \
    git-cliff --version

# Docker CLI + buildx only (the daemon is the job's docker:dind service).
COPY --from=dockercli /usr/local/bin/docker /usr/local/bin/docker
COPY --from=dockercli /usr/local/libexec/docker/cli-plugins/docker-buildx /usr/local/libexec/docker/cli-plugins/docker-buildx

WORKDIR /work
