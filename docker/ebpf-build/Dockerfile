# Build + test image for the Linux network collector (item 2-5):
# - stable Rust pinned to the workspace toolchain (rust-toolchain.toml) for
#   `uplink-collectors`;
# - pinned dated nightly + rust-src for `crates/uplink-ebpf` (`-Z build-std=core` on
#   `bpfel-unknown-none`), which has its own crate-local rust-toolchain.toml;
# - prebuilt bpf-linker (bundles its own LLVM, so no system LLVM match needed);
# - iperf3/curl/iproute2 for the live attribution tests.
#
# The repository is bind-mounted at run time (see run.sh), never copied, so
# the image only carries toolchains. Kernel BTF is read from the running
# kernel at load time by the collector itself; nothing kernel-specific is
# baked in here.
ARG RUST_VERSION=1.97.1
FROM rust:${RUST_VERSION}-bookworm

# Dated nightly for crates/uplink-ebpf; keep equal to the channel in
# crates/uplink-ebpf/rust-toolchain.toml and docker/ui-build/Dockerfile.
ARG NIGHTLY_TOOLCHAIN=nightly-2026-11-25
# bpf-linker release pinned with a SHA-256; keep equal to docker/ui-build/Dockerfile.
ARG BPF_LINKER_VERSION=0.13.0
ARG BPF_LINKER_SHA256=0e9b2b30f68898177f1cb6f0ecbfa909a82479473a49a0ef66529fd088e3e410

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        curl \
        iperf3 \
        iproute2 \
        procps \
        zstd \
    && rm -rf /var/lib/apt/lists/*

# https://github.com/aya-rs/bpf-linker#installation - prebuilt musl binary,
# checksum-verified.
RUN set -eu; \
    asset="bpf-linker-x86_64-unknown-linux-musl.tar.zst"; \
    curl -fsSL -o "/tmp/${asset}" "https://github.com/aya-rs/bpf-linker/releases/download/v${BPF_LINKER_VERSION}/${asset}"; \
    echo "${BPF_LINKER_SHA256}  /tmp/${asset}" | sha256sum -c -; \
    tar --zstd -xf "/tmp/${asset}" -C /usr/local/bin; \
    rm "/tmp/${asset}"; \
    bpf-linker --version

RUN rustup toolchain install "${NIGHTLY_TOOLCHAIN}" --profile minimal --component rust-src \
    && rustup component add clippy rustfmt

# Unprivileged user for the degraded (sock_diag, own-user sockets) test run.
RUN useradd --create-home --uid 1000 uplink

WORKDIR /work
