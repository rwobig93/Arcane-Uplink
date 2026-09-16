# Reachability lab image (item 2-6): the pinned Rust toolchain plus network
# namespace, tc netem and iptables tooling. Run privileged via
# scripts/test-reachability-netns.{sh,ps1}.
FROM rust:1.97.1

RUN apt-get update \
    && apt-get install -y --no-install-recommends iproute2 iptables util-linux procps \
    && rm -rf /var/lib/apt/lists/*
