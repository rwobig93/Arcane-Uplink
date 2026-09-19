# Build/test/clippy image for uplink-ui (Tauri 2 desktop shell) on Linux:
# `ui/src-tauri/src/geolocation/geoclue*.rs` and
# `ui/src-tauri/src/widgets/desktop_linux.rs` (GTK keep-below/skip-taskbar/
# skip-pager, GDK backend detection) never compile on a Windows dev host and
# need the Tauri 2 Linux system packages (webkit2gtk 4.1, gtk3, dbus,
# appindicator, rsvg) that the plain `rust:<channel>` image used by
# `cargo xtask docker-cargo` doesn't carry.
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
FROM rust:${RUST_VERSION}

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        pkg-config \
        build-essential \
        curl \
        wget \
        file \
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

WORKDIR /work
