#!/bin/sh
# CI image:ui-build (item 11-3), POSIX sh in the docker:cli image. Builds
# docker/ui-build/ and pushes $UI_BUILD_IMAGE unless that tag already exists.
# Fails if UI_BUILD_TAG (.gitlab/ci/templates.yml) is not
# <rust-toolchain channel>-<12-char git tree hash of docker/ui-build>, so a
# changed Dockerfile can never be served under a stale tag.
#
# Usage: scripts/ci/build-ui-image.sh
set -eu

die() {
	printf 'ERROR: %s\n' "$*" >&2
	exit 1
}

for name in UI_BUILD_TAG UI_BUILD_IMAGE CI_REGISTRY CI_REGISTRY_USER CI_REGISTRY_PASSWORD; do
	eval "value=\${$name:-}"
	[ -n "$value" ] || die "required CI variable $name is not set"
done
command -v git >/dev/null 2>&1 || die "git not found in this image"

channel="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)"
[ -n "$channel" ] || die "no channel in rust-toolchain.toml"
tree="$(git rev-parse HEAD:docker/ui-build | cut -c1-12)"
expected="$channel-$tree"
[ "$UI_BUILD_TAG" = "$expected" ] ||
	die "UI_BUILD_TAG is '$UI_BUILD_TAG' but docker/ui-build + rust-toolchain.toml give '$expected' - update .gitlab/ci/templates.yml"

printf '%s' "$CI_REGISTRY_PASSWORD" | docker login --username "$CI_REGISTRY_USER" --password-stdin "$CI_REGISTRY" ||
	die "docker login to $CI_REGISTRY failed"

if docker manifest inspect "$UI_BUILD_IMAGE" >/dev/null 2>&1; then
	printf '== %s already in the registry - nothing to build\n' "$UI_BUILD_IMAGE" >&2
	exit 0
fi

printf '== building %s (rust %s)\n' "$UI_BUILD_IMAGE" "$channel" >&2
docker build --pull --build-arg "RUST_VERSION=$channel" --tag "$UI_BUILD_IMAGE" docker/ui-build ||
	die "docker build of docker/ui-build failed"
docker push "$UI_BUILD_IMAGE" || die "docker push $UI_BUILD_IMAGE failed"
