# Build/test/clippy image for uplink-ui (Tauri 2 desktop shell) on Linux:
# `ui/src-tauri/src/geolocation/geoclue*.rs` and
# `ui/src-tauri/src/widgets/desktop_linux.rs` (GTK keep-below/skip-taskbar/
# skip-pager, GDK backend detection) never compile on a Windows dev host and
# need the Tauri 2 Linux system packages (webkit2gtk 4.1, gtk3, dbus,
# appindicator, rsvg) that the plain `rust:<channel>` image used by
# `cargo xtask docker-cargo` doesn't carry.
#
# Also the GitLab CI image for every `general` runner job (item 11-3):
# `.gitlab/ci/image.yml` pushes it as `$CI_REGISTRY_IMAGE/ui-build:<tag>`, so
# it additionally carries Node 24 + pnpm 10 (via corepack), a pinned
# cargo-deny, the pinned toolchain's rustfmt/clippy/Windows std target (what
# `rust-toolchain.toml` asks for), the AppImage bundler's helpers and a
# docker CLI (the privileged suites reach the job's docker:dind service
# through `cargo xtask test-*`). Changing anything in this directory changes
# its git tree hash - update `UI_BUILD_TAG` in `.gitlab/ci/templates.yml`
# (`python scripts/ci/check-gitlab-ci.py` prints the expected value).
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
ARG NODE_MAJOR=24
ARG DOCKER_MAJOR=29

FROM node:${NODE_MAJOR}-slim AS node
FROM docker:${DOCKER_MAJOR}-cli AS dockercli

FROM rust:${RUST_VERSION}

ARG CARGO_DENY_VERSION=0.20.2
ARG PNPM_MAJOR=10

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        pkg-config \
        build-essential \
        curl \
        wget \
        file \
        patchelf \
        xdg-utils \
        libwebkit2gtk-4.1-dev \
        libjavascriptcoregtk-4.1-dev \
        libsoup-3.0-dev \
        libgtk-3-dev \
        libayatana-appindicator3-dev \
        librsvg2-dev \
        libdbus-1-dev \
        libxdo-dev \
        libssl-dev \
    && rm -rf /var/lib/apt/lists/*

# Toolchain pieces rust-toolchain.toml requests, baked in so CI jobs never
# download them per run.
RUN rustup component add rustfmt clippy \
    && rustup target add x86_64-pc-windows-msvc

# Node 24 (official build, glibc-compatible with this base) + corepack-managed
# pnpm 10.
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules /usr/local/lib/node_modules
ENV COREPACK_ENABLE_DOWNLOAD_PROMPT=0
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
    && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx \
    && ln -s ../lib/node_modules/corepack/dist/corepack.js /usr/local/bin/corepack \
    && corepack enable \
    && corepack prepare "pnpm@${PNPM_MAJOR}" --activate \
    && node --version \
    && pnpm --version

# Pinned cargo-deny (prebuilt, checksum-verified) for `cargo xtask lint`.
RUN set -eu; \
    name="cargo-deny-${CARGO_DENY_VERSION}-x86_64-unknown-linux-musl"; \
    base="https://github.com/EmbarkStudios/cargo-deny/releases/download/${CARGO_DENY_VERSION}"; \
    curl -fsSL -o "/tmp/${name}.tar.gz" "${base}/${name}.tar.gz"; \
    expected="$(curl -fsSL "${base}/${name}.tar.gz.sha256" | cut -d' ' -f1)"; \
    echo "${expected}  /tmp/${name}.tar.gz" | sha256sum -c -; \
    tar -xzf "/tmp/${name}.tar.gz" -C /tmp; \
    install -m755 "/tmp/${name}/cargo-deny" /usr/local/cargo/bin/cargo-deny; \
    rm -rf "/tmp/${name}" "/tmp/${name}.tar.gz"; \
    cargo deny --version

# Docker CLI + buildx only (the daemon is the job's docker:dind service).
COPY --from=dockercli /usr/local/bin/docker /usr/local/bin/docker
COPY --from=dockercli /usr/local/libexec/docker/cli-plugins/docker-buildx /usr/local/libexec/docker/cli-plugins/docker-buildx

WORKDIR /work
