#!/bin/sh
# Starts the Linux agent in a slim image that has no CA certificates and
# asserts it keeps running and logs the degraded HTTPS state instead of exiting.
# POSIX sh.
#
# Usage: scripts/ci/test-agent-no-ca.sh [path-to-linux-uplink-agent]
# Without an argument the agent is built with `cargo xtask docker-cargo` into
# the shared `arcane-uplink-linux-target` volume.
# Env: NO_CA_IMAGE (default debian:trixie-slim), NO_CA_RUN_SECS (default 10).
set -eu

# Git Bash on Windows would rewrite the container paths below.
MSYS_NO_PATHCONV=1
export MSYS_NO_PATHCONV

die() {
	printf 'ERROR: %s\n' "$*" >&2
	exit 1
}

image="${NO_CA_IMAGE:-debian:trixie-slim}"
run_secs="${NO_CA_RUN_SECS:-10}"
needle='no HTTPS client could be built'
name="uplink-agent-no-ca-$$"

command -v docker >/dev/null 2>&1 || die "docker CLI not found"

if [ "$#" -ge 1 ]; then
	[ -f "$1" ] || die "agent binary not found: $1"
	mount="type=bind,source=$(cd "$(dirname "$1")" && pwd),target=/agent,readonly"
	binary="/agent/$(basename "$1")"
else
	repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
	(cd "$repo_root" && cargo xtask docker-cargo build -p uplink-agent) || die "building the Linux agent failed"
	mount="type=volume,source=arcane-uplink-linux-target,target=/agent,readonly"
	binary="/agent/debug/uplink-agent"
fi

cleanup() {
	docker rm -f "$name" >/dev/null 2>&1 || true
}
trap cleanup EXIT INT TERM

# Fails the test if the image happens to ship a CA store.
docker run --rm "$image" sh -c 'test ! -e /etc/ssl/certs/ca-certificates.crt' ||
	die "$image already contains CA certificates; the test needs one without"

docker run -d --name "$name" --mount "$mount" "$image" \
	"$binary" console --data-dir /tmp/uplink-data --endpoint /tmp/uplink-agent.sock >/dev/null || die "could not start the agent container"

sleep "$run_secs"

running="$(docker inspect -f '{{.State.Running}}' "$name")"
logs="$(docker logs "$name" 2>&1 || true)"
if [ "$running" != "true" ]; then
	printf '%s\n' "$logs" >&2
	die "the agent exited without a certificate store"
fi
printf '%s\n' "$logs" | grep -q "$needle" || {
	printf '%s\n' "$logs" >&2
	die "the agent log has no degraded HTTPS line ('$needle')"
}
printf 'ok: the agent kept running without a certificate store and logged the degraded state\n'
