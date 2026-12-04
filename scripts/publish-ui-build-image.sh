#!/usr/bin/env bash
# Builds docker/ui-build/ and pushes it with the tag the CI variables expect:
# <rust-toolchain.toml channel>-<first 12 chars of the git tree hash of docker/ui-build/>.
# Refuses to run when docker/ui-build/ or rust-toolchain.toml has uncommitted
# changes. Push needs a prior `docker login` with a credential that has
# write_registry. Same behaviour as publish-ui-build-image.ps1.
#
# Stops when the tag already exists in the registry (a re-push would overwrite it with a new digest) unless --force.
#
# Usage: scripts/publish-ui-build-image.sh [--image <registry/repo>] [--no-push] [--force] [--update-variables]
#   --image             registry repository without a tag (default: $CI_REGISTRY_IMAGE/ui-build)
#   --no-push           build only; --update-variables then rewrites the tag only
#   --force             build and push even when the tag already exists
#   --update-variables  rewrite UI_BUILD_TAG and UI_BUILD_DIGEST in .gitlab/ci/templates.yml
set -euo pipefail

ui_build_channel() {
	sed -n 's/^[[:space:]]*channel[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$1" | head -n 1
}

ui_build_tag() {
	local channel=$1 tree=$2
	[[ $channel =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "channel '$channel' is not a pinned X.Y.Z version" >&2; return 1; }
	[[ $tree =~ ^[0-9a-f]{12,64}$ ]] || { echo "tree hash '$tree' is not a git object id" >&2; return 1; }
	printf '%s-%s\n' "$channel" "${tree:0:12}"
}

# Reads `docker manifest inspect` exit code and output: 0 when the tag exists, 1 when it does not, 2 when it cannot tell.
ui_build_tag_exists() {
	local code=$1 output=$2
	((code == 0)) && return 0
	if grep -Eiq 'no such manifest|manifest unknown|not found|name unknown' <<<"$output"; then
		return 1
	fi
	echo "cannot tell whether the tag exists (docker manifest inspect exit $code): $output" >&2
	return 2
}

# Reads RepoDigests lines on stdin, prints the digest of "<image>@sha256:<64 hex>".
ui_build_parse_digest() {
	local image=$1 line digest
	while IFS= read -r line; do
		if [[ $line == "$image@"* ]]; then
			digest=${line#"$image@"}
			[[ $digest =~ ^sha256:[0-9a-f]{64}$ ]] || { echo "malformed digest '$digest'" >&2; return 1; }
			printf '%s\n' "$digest"
			return 0
		fi
	done
	echo "no digest for $image in the pushed image's RepoDigests" >&2
	return 1
}

# Rewrites UI_BUILD_TAG and, when given, UI_BUILD_DIGEST in a file; inserts the digest after the tag line when absent.
ui_build_rewrite_variables() {
	local file=$1 tag=$2 digest=${3:-}
	grep -Eq '^[[:space:]]*UI_BUILD_TAG:[[:space:]]*"[^"]*"' "$file" || { echo "UI_BUILD_TAG not found in $file" >&2; return 1; }
	sed -E -i "s|^([[:space:]]*)UI_BUILD_TAG:[[:space:]]*\"[^\"]*\"|\1UI_BUILD_TAG: \"$tag\"|" "$file"
	[[ -z $digest ]] && return 0
	[[ $digest =~ ^sha256:[0-9a-f]{64}$ ]] || { echo "malformed digest '$digest'" >&2; return 1; }
	if grep -Eq '^[[:space:]]*UI_BUILD_DIGEST:' "$file"; then
		sed -E -i "s|^([[:space:]]*)UI_BUILD_DIGEST:[[:space:]]*\"[^\"]*\"|\1UI_BUILD_DIGEST: \"$digest\"|" "$file"
	else
		sed -E -i "s|^([[:space:]]*)UI_BUILD_TAG: \"[^\"]*\"|&\n\1UI_BUILD_DIGEST: \"$digest\"|" "$file"
	fi
}

main() {
	local image=${CI_REGISTRY_IMAGE:+$CI_REGISTRY_IMAGE/ui-build} no_push=0 update=0 force=0
	while (($#)); do
		case $1 in
			--image) image=${2:?--image needs a value}; shift 2 ;;
			--no-push) no_push=1; shift ;;
			--force) force=1; shift ;;
			--update-variables) update=1; shift ;;
			*) echo "unknown argument: $1" >&2; return 2 ;;
		esac
	done
	[[ -n $image ]] || { echo "--image is required when CI_REGISTRY_IMAGE is not set" >&2; return 2; }

	cd "$(dirname "${BASH_SOURCE[0]}")/.."

	local dirty
	dirty=$(git status --porcelain -- docker/ui-build rust-toolchain.toml)
	if [[ -n $dirty ]]; then
		printf 'docker/ui-build/ or rust-toolchain.toml has uncommitted changes; commit them first so the tag matches the content:\n%s\n' "$dirty" >&2
		return 1
	fi

	local channel tree tag digest=""
	channel=$(ui_build_channel rust-toolchain.toml)
	tree=$(git rev-parse HEAD:docker/ui-build)
	tag=$(ui_build_tag "$channel" "$tree")
	echo "Tag: $tag"

	if ((!no_push && !force)); then
		local inspect code=0
		inspect=$(docker manifest inspect "$image:$tag" 2>&1) || code=$?
		local exists=0
		ui_build_tag_exists "$code" "$inspect" || exists=$?
		case $exists in
			0) echo "$image:$tag already exists in the registry; pushing again would overwrite it with a new digest. Pass --force to push anyway" >&2; return 1 ;;
			1) ;;
			*) return 1 ;;
		esac
	fi

	docker build --build-arg "RUST_VERSION=$channel" -t "$image:$tag" docker/ui-build
	if ((!no_push)); then
		docker push "$image:$tag"
		digest=$(docker inspect --format '{{range .RepoDigests}}{{println .}}{{end}}' "$image:$tag" | ui_build_parse_digest "$image")
	fi

	echo "UI_BUILD_TAG: \"$tag\""
	[[ -z $digest ]] || echo "UI_BUILD_DIGEST: \"$digest\""
	if ((update)); then
		ui_build_rewrite_variables .gitlab/ci/templates.yml "$tag" "$digest"
		echo "Updated .gitlab/ci/templates.yml"
	fi
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
	main "$@"
fi
