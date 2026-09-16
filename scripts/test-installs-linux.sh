#!/usr/bin/env bash
# Live container matrix for the installs pillar's Linux backends (item 2-3).
#
# For each real distro image this:
#   1. bootstraps that distro's native package manager + a C toolchain +
#      a pinned Rust toolchain (via rustup, respecting rust-toolchain.toml);
#   2. runs the fixture-based unit tests (`cargo test -p uplink-collectors
#      --features rusqlite`), which never touch the live system;
#   3. runs the `#[ignore]`d live tests (`UPLINK_LIVE_INSTALL_TEST=1 ...
#      -- --ignored`) in `dpkg.rs`/`pacman.rs`/`zypper.rs`/`dnf.rs`, each of
#      which installs then removes a real, tiny package (`cowsay`) via that
#      distro's real package manager and asserts the backend observed
#      exactly one Installed and one Uninstalled event.
#
# snap/flatpak/PackageKit are NOT exercised here: snapd and a system D-Bus
# daemon are not available in these minimal, unprivileged containers, so
# those three backends stay fixture/mock-verified only (see their module
# doc comments) - UNVERIFIED against a live system.
#
# Usage: scripts/test-installs-linux.sh [distro ...]
#   No arguments runs the full matrix. Distro names: debian ubuntu fedora
#   arch opensuse.
#
# Uses a dedicated Docker volume (name contains "installs-linux") for
# CARGO_TARGET_DIR so this never collides with the host's own `target/` or
# other sibling items' concurrent builds.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

if [[ "${OSTYPE:-}" == "msys" || "${OSTYPE:-}" == "cygwin" ]]; then
  REPO_ROOT="$(pwd -W)"
else
  REPO_ROOT="$(pwd)"
fi
# Prevent Git Bash on Windows from rewriting the container-side `/workspace`
# path as if it were a local path.
export MSYS_NO_PATHCONV=1

TARGET_VOLUME="uplink-installs-linux-target"
docker volume create "$TARGET_VOLUME" >/dev/null

RUSTUP_INSTALL='curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none && . "$HOME/.cargo/env"'
# The live-package phase filters to `--lib` (the crate's own unit tests only,
# never the integration test binaries under tests/*.rs) plus an
# `installs::linux::` name filter, so it only ever runs the four ignored
# live tests in dpkg.rs/dnf.rs/pacman.rs/zypper.rs. A plain `-- --ignored`
# also picks up unrelated ignored tests in other test binaries (e.g. the
# network pillar's `capture_live_fixtures`, which needs NET_RAW this
# container is not granted) - scope, don't grant extra capabilities.
TEST_CMD='cd /workspace && cargo test --locked -p uplink-collectors --features rusqlite && UPLINK_LIVE_INSTALL_TEST=1 cargo test --locked -p uplink-collectors --features rusqlite --lib -- installs::linux:: --ignored --test-threads=1'

run_distro() {
  local name="$1" image="$2" bootstrap="$3"
  echo "=== $name ($image) ==="
  docker run --rm \
    -v "${REPO_ROOT}:/workspace" \
    -v "${TARGET_VOLUME}:/cargo-target" \
    -e CARGO_TARGET_DIR=/cargo-target \
    -w /workspace \
    "$image" \
    bash -lc "set -euo pipefail; $bootstrap; $RUSTUP_INSTALL; $TEST_CMD"
}

declare -A IMAGES=(
  [debian]="debian:12"
  [ubuntu]="ubuntu:24.04"
  [fedora]="fedora:latest"
  [arch]="archlinux:latest"
  [opensuse]="opensuse/tumbleweed"
)
declare -A BOOTSTRAP=(
  [debian]="apt-get update -y && apt-get install -y --no-install-recommends ca-certificates curl build-essential"
  [ubuntu]="apt-get update -y && apt-get install -y --no-install-recommends ca-certificates curl build-essential"
  [fedora]="dnf install -y gcc make curl findutils"
  [arch]="pacman -Sy --noconfirm curl base-devel"
  [opensuse]="zypper --non-interactive install curl gcc make tar gzip findutils"
)

distros=("$@")
if [[ ${#distros[@]} -eq 0 ]]; then
  distros=(debian ubuntu fedora arch opensuse)
fi

for name in "${distros[@]}"; do
  if [[ -z "${IMAGES[$name]:-}" ]]; then
    echo "unknown distro '$name' (expected one of: debian ubuntu fedora arch opensuse)" >&2
    exit 1
  fi
  run_distro "$name" "${IMAGES[$name]}" "${BOOTSTRAP[$name]}"
done

echo "All requested distros passed."
