# Spike 0-4 throwaway build/run image. Based on rust:bookworm (Debian 12 +
# rustup) rather than a bare Ubuntu/Fedora image because bpf-linker ships
# prebuilt musl release tarballs that don't care about the base distro, and
# rustup gives us stable+nightly+rust-src side by side without fighting a
# distro-packaged rustc.
#
# BTF-dependent vmlinux bindings are regenerated at container *run* time
# (see scripts/entrypoint.sh), not at image build time: `docker build` steps
# run in their own ephemeral containers and there is no guarantee they see
# the same live kernel BTF as `docker run` will (in practice both hit this
# machine's WSL2 6.6 kernel, but the entrypoint approach is what would also
# be correct on a fleet of build machines with a different kernel than the
# target - see temp/research/spike-0-4-results.md).
FROM rust:1-bookworm

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        bpftool \
        clang \
        curl \
        iperf3 \
        iproute2 \
        jq \
        libelf-dev \
        llvm \
        net-tools \
        pkg-config \
        procps \
        zstd \
    && rm -rf /var/lib/apt/lists/*

# bpf-linker: prebuilt release binary per upstream's recommendation (a
# plain `cargo install bpf-linker` needs an exactly-matching system LLVM,
# which is brittle across base images) - see
# https://github.com/aya-rs/bpf-linker#installation
RUN curl -fsSL -o /tmp/bpf-linker.tar.zst \
        https://github.com/aya-rs/bpf-linker/releases/latest/download/bpf-linker-x86_64-unknown-linux-musl.tar.zst \
    && mkdir -p /usr/local/bin \
    && tar --zstd -xf /tmp/bpf-linker.tar.zst -C /usr/local/bin \
    && rm /tmp/bpf-linker.tar.zst \
    && bpf-linker --version

# NOTE: this spike hand-reads a couple of stable `sock_common` offsets
# instead of generating full CO-RE bindings with `aya-tool` (`cargo install
# --git https://github.com/aya-rs/aya aya-tool`) - see
# netspike-ebpf/src/main.rs doc comments and results doc "known
# limitations" for why production should switch to aya-tool-generated
# bindings instead of hand offsets.
RUN rustup toolchain install nightly --component rust-src

WORKDIR /workspace
COPY . /workspace

RUN chmod +x /workspace/scripts/entrypoint.sh
ENTRYPOINT ["/workspace/scripts/entrypoint.sh"]
CMD ["build-and-run"]
