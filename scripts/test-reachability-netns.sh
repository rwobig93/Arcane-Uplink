#!/usr/bin/env bash
# Reachability drop-localisation lab (item 2-6): builds docker/reachability-lab
# and runs its network-namespace scenarios (tc netem loss, iptables drops) in a
# privileged Linux container, asserting the blamed hop with both the
# privileged trippy-core prober and the degraded ICMP datagram prober.
#
# Usage: scripts/test-reachability-netns.sh [scenario ...]
# Scenarios: healthy netem-loss-hop2 iptables-drop-hop3 destination-drop
#            silent-hop2 firewall-silent-hops (default: all)
set -euo pipefail

readonly IMAGE=arcane-uplink-reachability-lab:latest
readonly TARGET_VOLUME=arcane-uplink-reachability-target
readonly REGISTRY_VOLUME=arcane-uplink-reachability-cargo-registry

repo_root() {
  cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd
}

# Docker Desktop needs a native path for bind mounts under Git Bash/MSYS.
host_path() {
  if command -v cygpath >/dev/null 2>&1; then
    cygpath -m "$1"
  else
    printf '%s' "$1"
  fi
}

build_image() {
  docker build --tag "$IMAGE" "$(host_path "$1")/docker/reachability-lab"
}

run_lab() {
  local root=$1
  shift
  MSYS_NO_PATHCONV=1 docker run --rm --privileged --cap-add NET_ADMIN \
    --mount "type=bind,source=$(host_path "$root"),target=/work" \
    --volume "$TARGET_VOLUME:/target" \
    --volume "$REGISTRY_VOLUME:/usr/local/cargo/registry" \
    "$IMAGE" bash /work/docker/reachability-lab/lab.sh "$@"
}

main() {
  local root
  root=$(repo_root)
  build_image "$root"
  run_lab "$root" "$@"
}

main "$@"
