#!/usr/bin/env bash
# CI release:sign: installs the rpm signing tools (rpmsign, rpm, gpg,
# gpg-agent) into the digest-pinned Debian image at the exact versions in
# RPM_SIGN_TOOL_PACKAGES, from the signed Debian archive. A version Debian has
# since replaced fails the install - re-pin then: run
#   docker run --rm <release:sign image> sh -c 'apt-get update -qq && apt-cache policy rpm gpg gpg-agent'
# and copy the Candidate versions into release-pipeline.yml.
#
# Usage: scripts/ci/release-sign-rpm-tools.sh
# Env:   RPM_SIGN_TOOL_PACKAGES  space-separated <package>=<version> list
#        RELEASE_SKIP            1 = nothing to release, exit 0
# Exit:  0 installed (or skipped), 1 on any failure.
set +x
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
# shellcheck source=scripts/ci/lib.sh
. scripts/ci/lib.sh

if ci_release_skipped; then
	exit 0
fi

ci_require_env RPM_SIGN_TOOL_PACKAGES "pinned <package>=<version> list from release-pipeline.yml"
read -r -a packages <<<"$RPM_SIGN_TOOL_PACKAGES"
for package in "${packages[@]}"; do
	[[ "$package" =~ ^[a-z0-9][a-z0-9.+-]*=[A-Za-z0-9.+:~-]+$ ]] ||
		ci_die "RPM_SIGN_TOOL_PACKAGES entry '$package' is not <package>=<version>"
done
command -v apt-get >/dev/null 2>&1 || ci_die "apt-get not found - release:sign runs a Debian image"

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq --error-on=any || ci_die "apt-get update failed"
apt-get install -y -qq --no-install-recommends "${packages[@]}" >/dev/null ||
	ci_die "installing ${packages[*]} failed - a pinned version may have been replaced in the Debian archive (see this script's header to re-pin)"
for package in "${packages[@]}"; do
	installed="$(dpkg-query -W -f '${Version}' "${package%%=*}")"
	[[ "$installed" == "${package#*=}" ]] || ci_die "${package%%=*} is $installed, pinned ${package#*=}"
	ci_log "${package%%=*} $installed"
done
