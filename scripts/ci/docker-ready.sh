#!/bin/sh
# Waits for the job's docker:dind service (TLS on tcp://docker:2376) and fails
# loudly with the likely cause. POSIX sh, run by the suite:* jobs in the
# ui-build image on the privileged runner named by PRIVILEGED_RUNNER_TAG
# (.gitlab/ci/templates.yml) - dind cannot start on the unprivileged
# `general` runners.
#
# Usage: scripts/ci/docker-ready.sh [timeout-seconds]
set -eu

die() {
	printf 'ERROR: %s\n' "$*" >&2
	exit 1
}

timeout="${1:-90}"
command -v docker >/dev/null 2>&1 || die "docker CLI not found in this job image"
[ -n "${DOCKER_HOST:-}" ] || die "DOCKER_HOST unset - extend .dind (.gitlab/ci/templates.yml)"

if [ "${DOCKER_TLS_VERIFY:-}" = "1" ]; then
	cert_path="${DOCKER_CERT_PATH:-/certs/client}"
	waited=0
	while [ ! -s "$cert_path/ca.pem" ] || [ ! -s "$cert_path/cert.pem" ] || [ ! -s "$cert_path/key.pem" ]; do
		if [ "$waited" -ge "$timeout" ]; then
			die "TLS client certificates never appeared in $cert_path - the privileged runner's config.toml (tag \$PRIVILEGED_RUNNER_TAG=${PRIVILEGED_RUNNER_TAG:-unset}) must list \"/certs/client\" under [runners.docker] volumes and set privileged = true so the dind service can share them"
		fi
		sleep 2
		waited=$((waited + 2))
	done
fi

waited=0
until docker info >/dev/null 2>&1; do
	if [ "$waited" -ge "$timeout" ]; then
		docker info >&2 || true
		die "docker daemon at $DOCKER_HOST not ready after ${timeout}s (is the runner privileged? the general runners are not - see PRIVILEGED_RUNNER_TAG in .gitlab/ci/templates.yml)"
	fi
	sleep 2
	waited=$((waited + 2))
done
printf '== docker ready at %s: server %s\n' "$DOCKER_HOST" "$(docker version --format '{{.Server.Version}}')" >&2
