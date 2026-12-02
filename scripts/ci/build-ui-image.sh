#!/bin/sh
# CI image:ui-build, busybox sh in the kaniko debug image (no git, no docker
# daemon: the `general` runners are unprivileged, so the image is built by
# kaniko in the job container itself). Builds docker/ui-build/ and pushes
# $UI_BUILD_IMAGE unless that tag already exists (ui-build on main, ui-build-mr
# in MR pipelines).
# Fails if UI_BUILD_TAG (.gitlab/ci/templates.yml) is not
# <rust-toolchain channel>-<12-char git tree hash of docker/ui-build>, so a
# changed Dockerfile can never be served under a stale tag.
#
# Existence check: kaniko has no `manifest inspect`, so a `--dryrun` build of
# a one-line `FROM $UI_BUILD_IMAGE` Dockerfile resolves the tag's manifest
# with the same credentials and TLS verification as the real push. Success
# means the tag exists; MANIFEST_UNKNOWN/NAME_UNKNOWN means it does not. Any
# other probe error is printed and the image is built anyway - rebuilding an
# existing tag only costs time, and real registry problems fail the push.
#
# Usage: scripts/ci/build-ui-image.sh
set -eu

KANIKO=/kaniko/executor
CONTEXT=docker/ui-build

die() {
	printf 'ERROR: %s\n' "$*" >&2
	exit 1
}

log() {
	printf '== %s\n' "$*" >&2
}

# Exit status 0 when the tag $1 exists, 1 when the registry says it does not,
# 2 when the probe failed for another reason (its log is printed).
image_exists() {
	probe="$scratch/probe"
	mkdir -p "$probe"
	printf 'FROM %s\n' "$1" >"$probe/Dockerfile"
	if "$KANIKO" --dryrun --no-push --context "dir://$probe" --dockerfile "$probe/Dockerfile" >"$probe/log" 2>&1; then
		return 0
	fi
	if grep -q 'MANIFEST_UNKNOWN\|NAME_UNKNOWN' "$probe/log"; then
		return 1
	fi
	cat "$probe/log" >&2
	return 2
}

for name in UI_BUILD_TAG UI_BUILD_IMAGE CI_REGISTRY CI_REGISTRY_IMAGE CI_REGISTRY_USER CI_REGISTRY_PASSWORD CI_PROJECT_DIR; do
	eval "value=\${$name:-}"
	[ -n "$value" ] || die "required CI variable $name is not set"
done
[ -x "$KANIKO" ] || die "$KANIKO not found - this script runs in the kaniko debug image"
cd "$CI_PROJECT_DIR"

# MR pipelines push only to ui-build-mr, everything else only to ui-build
# (UI_BUILD_IMAGE comes from the .gitlab-ci.yml workflow rules), so a main
# or release job never pulls an image an MR pipeline built.
repository=ui-build
[ "${CI_PIPELINE_SOURCE:-}" != "merge_request_event" ] || repository=ui-build-mr
[ "$UI_BUILD_IMAGE" = "$CI_REGISTRY_IMAGE/$repository:$UI_BUILD_TAG" ] ||
	die "UI_BUILD_IMAGE is '$UI_BUILD_IMAGE' but a ${CI_PIPELINE_SOURCE:-unknown} pipeline must push '$CI_REGISTRY_IMAGE/$repository:$UI_BUILD_TAG' - check the workflow rules in .gitlab-ci.yml"

channel="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)"
[ -n "$channel" ] || die "no channel in rust-toolchain.toml"
tree="$(sh scripts/ci/git-tree-hash.sh "$CONTEXT")" || die "cannot hash $CONTEXT"
expected="$channel-$(printf '%s' "$tree" | cut -c1-12)"
[ "$UI_BUILD_TAG" = "$expected" ] ||
	die "UI_BUILD_TAG is '$UI_BUILD_TAG' but $CONTEXT + rust-toolchain.toml give '$expected' - update .gitlab/ci/templates.yml"

mkdir -p "${TMPDIR:-/tmp}"
scratch="$(mktemp -d "${TMPDIR:-/tmp}/ui-build.XXXXXX")"
trap 'rm -rf "$scratch"' EXIT

printf '%s' "$CI_REGISTRY_PASSWORD" | "$KANIKO" login "$CI_REGISTRY" --username "$CI_REGISTRY_USER" --password-stdin ||
	die "kaniko login to $CI_REGISTRY failed"

status=0
image_exists "$UI_BUILD_IMAGE" || status=$?
case "$status" in
	0)
		log "$UI_BUILD_IMAGE already in the registry - nothing to build"
		exit 0
		;;
	1) log "$UI_BUILD_IMAGE not in the registry" ;;
	*) log "WARNING: could not tell whether $UI_BUILD_IMAGE exists (probe log above) - building it" ;;
esac
rm -rf "$scratch"
trap - EXIT

# kaniko unpacks the base images over this container's root filesystem, so
# nothing after this step may rely on files outside $CI_PROJECT_DIR.
log "building $UI_BUILD_IMAGE (rust $channel) with kaniko"
"$KANIKO" \
	--context "dir://$CI_PROJECT_DIR/$CONTEXT" \
	--dockerfile "$CI_PROJECT_DIR/$CONTEXT/Dockerfile" \
	--build-arg "RUST_VERSION=$channel" \
	--destination "$UI_BUILD_IMAGE" ||
	die "kaniko build/push of $CONTEXT failed"
log "pushed $UI_BUILD_IMAGE"
