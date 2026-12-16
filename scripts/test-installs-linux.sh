#!/usr/bin/env bash
# Live container matrix for the installs pillar's Linux backends.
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
    -e CARGO_INCREMENTAL=0 \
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
# Installs systemd as PID 1 for the --journal checks; a no-op when the image
# already has it.
declare -A SYSTEMD_BOOTSTRAP=(
  [debian]="[ -x /sbin/init ] || (apt-get update -y && apt-get install -y --no-install-recommends systemd systemd-sysv)"
  [ubuntu]="[ -x /sbin/init ] || (apt-get update -y && apt-get install -y --no-install-recommends systemd systemd-sysv)"
  [fedora]="[ -x /sbin/init ] || dnf install -y systemd"
  [arch]="[ -x /sbin/init ] || pacman -Sy --noconfirm systemd-sysvcompat"
  [opensuse]="[ -x /sbin/init ] || zypper --non-interactive install systemd systemd-sysvinit"
)

# systemd MESSAGE_IDs the Linux reliability collector relies on
# (crates/uplink-collectors/src/installs/linux/reliability/mod.rs).
JOURNAL_STOP_ID=d93fb3c9c24d451a97cea615ce59c00b
UNIT_FAILED_ID=d9b373ed55a64feb8242e02dbe79a49c
PROCESS_EXIT_ID=98e322203f7a4ed290d09fe03c09fe15
JOURNAL_IDS=(
  "$JOURNAL_STOP_ID"
  98268866d1d54a499c4e98921d93bc40
  "$UNIT_FAILED_ID"
  "$PROCESS_EXIT_ID"
  fc2e22bc6ee647b6b90729ab34a250b1
  d989611b15e44c9dbf31e3c81256e4ed
)

wait_for_systemd() {
  local c="$1" deadline=$(( SECONDS + 300 )) state
  while (( SECONDS < deadline )); do
    state="$(docker exec "$c" systemctl is-system-running 2>/dev/null || true)"
    case "$state" in running | degraded) return 0 ;; esac
    sleep 2
  done
  echo "  FAIL - $c did not reach a running systemd state" >&2
  return 1
}

# Boots a systemd container and checks, on that distro's systemd version, the
# journal facts the reliability collector depends on: the message ids exist
# in the catalog, the `--list-boots` formats, a failed unit's `UNIT_RESULT`
# and exit details, and that a clean halt persists "Journal stopped".
run_journal_check() {
  local name="$1" image="$2" bootstrap="$3" c="uplink-installs-journal-$1" fail=0 out id
  echo "=== $name ($image) journal ==="
  docker rm -f "$c" >/dev/null 2>&1 || true
  docker_systemd_start "$c" "$image" "$bootstrap" || return 1
  jx() { docker exec "$c" bash -c "$1" 2>&1 || true; }

  echo "  $(jx 'systemctl --version | head -1')"
  out="$(jx "journalctl --list-catalog ${JOURNAL_IDS[*]}")"
  for id in "${JOURNAL_IDS[@]}"; do
    if [[ "$out" == *"$id"* ]]; then
      echo "  ok   - catalog lists $id"
    else
      echo "  warn - catalog does not list $id (catalog not installed or id unknown)"
    fi
  done

  out="$(jx 'journalctl --list-boots --no-pager')"
  if [[ "$out" =~ [0-9a-f]{32} ]]; then
    echo "  ok   - --list-boots text: $(head -1 <<<"$out")"
  else
    echo "  FAIL - --list-boots text has no boot id: $out" >&2; fail=1
  fi
  out="$(jx 'journalctl --list-boots --no-pager -o json')"
  if [[ "$out" == "["* && "$out" == *'"boot_id"'* ]]; then
    echo "  ok   - --list-boots -o json is a JSON array"
  else
    echo "  info - --list-boots ignores -o json (text fallback used): $(head -1 <<<"$out")"
  fi

  jx 'systemd-run --unit=uplink-probe-fail -p Type=oneshot /bin/false' >/dev/null
  sleep 1
  out="$(jx "journalctl -o json --no-pager MESSAGE_ID=$UNIT_FAILED_ID UNIT=uplink-probe-fail.service")"
  if [[ "$out" == *'"UNIT_RESULT":"exit-code"'* ]]; then
    echo "  ok   - unit failure carries UNIT_RESULT"
  else
    echo "  FAIL - no $UNIT_FAILED_ID entry with UNIT_RESULT for the failed unit" >&2; fail=1
  fi
  out="$(jx "journalctl -o json --no-pager MESSAGE_ID=$PROCESS_EXIT_ID UNIT=uplink-probe-fail.service")"
  if [[ "$out" == *'"EXIT_STATUS":"1"'* ]]; then
    echo "  ok   - process exit carries EXIT_STATUS"
  else
    echo "  FAIL - no $PROCESS_EXIT_ID entry with EXIT_STATUS for the failed unit" >&2; fail=1
  fi

  # SIGRTMIN+3 asks systemd as PID 1 for a clean halt (SIGTERM would only
  # make it re-execute itself).
  jx 'mkdir -p /var/log/journal && journalctl --flush' >/dev/null
  docker kill --signal=SIGRTMIN+3 "$c" >/dev/null
  local deadline=$(( SECONDS + 120 ))
  while (( SECONDS < deadline )) && [[ "$(docker inspect -f '{{.State.Running}}' "$c")" == "true" ]]; do
    sleep 1
  done
  docker start "$c" >/dev/null
  if wait_for_systemd "$c"; then
    out="$(jx "journalctl -o json --no-pager MESSAGE_ID=$JOURNAL_STOP_ID")"
    if [[ "$out" == *'"MESSAGE":"Journal stopped"'* ]]; then
      echo "  ok   - clean halt persisted $JOURNAL_STOP_ID (Journal stopped)"
    else
      echo "  FAIL - clean halt left no persisted $JOURNAL_STOP_ID entry" >&2; fail=1
    fi
  else
    fail=1
  fi
  docker rm -f "$c" >/dev/null 2>&1 || true
  return "$fail"
}

mode=tests
if [[ "${1:-}" == "--journal" ]]; then
  mode=journal
  shift
  . packaging/linux/lib/docker-systemd.sh
  ARCANE_REPO_ROOT="$(arcane_repo_root)"
  export ARCANE_REPO_ROOT
fi

distros=("$@")
if [[ ${#distros[@]} -eq 0 ]]; then
  distros=(debian ubuntu fedora arch opensuse)
fi

for name in "${distros[@]}"; do
  if [[ -z "${IMAGES[$name]:-}" ]]; then
    echo "unknown distro '$name' (expected one of: debian ubuntu fedora arch opensuse)" >&2
    exit 1
  fi
  if [[ "$mode" == journal ]]; then
    run_journal_check "$name" "${IMAGES[$name]}" "${SYSTEMD_BOOTSTRAP[$name]}"
  else
    run_distro "$name" "${IMAGES[$name]}" "${BOOTSTRAP[$name]}"
  fi
done

echo "All requested distros passed."
