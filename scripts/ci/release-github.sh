#!/usr/bin/env bash
# CI release:github: publishes release v<V> on GitHub ($GITHUB_REPO, default
# rwobig93/Arcane-Uplink) with the notes and files of the GitLab release, plus
# the GitHub manifest (<github-manifest>, uploaded as `latest.json` in place of
# GitLab's). Safe to retry at every step:
#
# 1. Assets: every file release:publish linked in <release-dir>/assets-links.json
#    is downloaded from the GitLab package registry with CI_JOB_TOKEN (or, for a
#    local dry run, copied from $GITHUB_ASSETS_DIR) and checked against its
#    .sha256 when it has one. The manifest must declare V and download only
#    those assets from this repository's v<V> release (GITHUB_RELEASE_URL in
#    release-manifest.sh must name the same repository).
# 2. Tag: $CI_COMMIT_SHA is pushed as refs/tags/v<V> (a push mirror may lag
#    behind release:create). A tag already there at that commit is accepted, at
#    any other commit the job fails.
# 3. Release: looked up in the release list, which includes drafts for a token
#    with push access (releases/tags/<tag> returns published releases only, so a
#    retry would create a second draft), else created as a draft.
# 4. Draft assets: one with the same name, size and sha256 digest is kept; a
#    differing or partial one is deleted and uploaded again; one not in the set
#    is deleted.
# 5. Publish: draft=false, make_latest=true once the asset set is complete
#    (drafts are invisible to releases/latest, which the updater reads).
# An already published release is only verified, never modified.
#
# Secrets: WT_GITHUB_MIRROR_TOKEN and CI_JOB_TOKEN reach curl through header
# files and git through GIT_CONFIG_* environment variables, never argv, a URL
# or the log. Never enable `set -x` here.
#
# Needs bash, curl, git, sha256sum and python3 (JSON only, standard library).
#
# Usage: scripts/ci/release-github.sh <release-dir> <github-manifest>
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
# shellcheck source=scripts/ci/lib.sh
. scripts/ci/lib.sh

release_dir="${1:?usage: release-github.sh <release-dir> <github-manifest>}"
manifest="${2:?usage: release-github.sh <release-dir> <github-manifest>}"
GITHUB_REPO="${GITHUB_REPO:-rwobig93/Arcane-Uplink}"
readonly GITHUB_REPO
readonly GITHUB_WEB_URL="https://github.com"
readonly GITHUB_API_URL="https://api.github.com"
readonly GITHUB_UPLOADS_URL="https://uploads.github.com"
readonly GITHUB_API_VERSION="2026-03-10"
readonly GITHUB_PAGE_SIZE=100
readonly GITHUB_MAX_PAGES=50
readonly UPLOAD_ATTEMPTS=3

if ci_release_skipped; then
	exit 0
fi

ci_require_env RELEASE_VERSION "from the release:version dotenv"
ci_require_env WT_GITHUB_MIRROR_TOKEN "a GitHub token with contents:write on $GITHUB_REPO (masked, protected, environment scope release-github)"
ci_require_env CI_COMMIT_SHA
version="$RELEASE_VERSION"
ci_is_semver "$version" || ci_die "RELEASE_VERSION '$version' is not X.Y.Z"
tag="v$version"
[[ "$GITHUB_REPO" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || ci_die "GITHUB_REPO '$GITHUB_REPO' is not <owner>/<name>"
[[ "$CI_COMMIT_SHA" =~ ^[0-9a-f]{40}$ ]] || ci_die "CI_COMMIT_SHA '$CI_COMMIT_SHA' is not a full commit id"
if [[ -z "${GITHUB_ASSETS_DIR:-}" ]]; then
	ci_require_env CI_JOB_TOKEN
	ci_require_env CI_API_V4_URL
fi
for tool in curl git python3 sha256sum base64; do
	command -v "$tool" >/dev/null 2>&1 || ci_die "$tool not found in this image"
done
ci_require_file "$release_dir/assets-links.json"
ci_require_file "$release_dir/notes.md"
ci_require_file "$manifest"
ci_require_release_history
git cat-file -e "$CI_COMMIT_SHA^{commit}" 2>/dev/null || ci_die "commit $CI_COMMIT_SHA is not in this clone"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
chmod 700 "$work"
assets="$work/assets"
mkdir "$assets"

api_repo="$GITHUB_API_URL/repos/$GITHUB_REPO"
git_url="$GITHUB_WEB_URL/$GITHUB_REPO.git"
github_headers="$work/github.headers"
printf 'Accept: application/vnd.github+json\nX-GitHub-Api-Version: %s\nAuthorization: Bearer %s\n' \
	"$GITHUB_API_VERSION" "$WT_GITHUB_MIRROR_TOKEN" >"$github_headers"
git_basic="$(printf 'x-access-token:%s' "$WT_GITHUB_MIRROR_TOKEN" | base64 | tr -d '\n')"

# JSON reads and writes, standard library only: gh_json <command> <args...>.
gh_json() {
	python3 -I - "$@" <<'PY'
import json
import sys


class GithubJson:
	"""Reads GitHub API responses and the release inputs as tab-separated lines."""

	@staticmethod
	def load(path: str) -> object:
		with open(path, encoding="utf-8") as handle:
			return json.load(handle)

	def length(self, path: str) -> None:
		data = self.load(path)
		if not isinstance(data, list):
			raise SystemExit(f"{path}: expected a JSON array")
		print(len(data))

	def match_releases(self, path: str, tag: str) -> None:
		for release in self.load(path):
			if release.get("tag_name") == tag:
				print(f"{release['id']}\t{str(bool(release.get('draft'))).lower()}")

	def field(self, path: str, key: str) -> None:
		value = self.load(path).get(key)
		print(str(value).lower() if isinstance(value, bool) else "" if value is None else value)

	def assets(self, path: str) -> None:
		for asset in self.load(path).get("assets") or []:
			print(f"{asset['id']}\t{asset['name']}\t{asset.get('size', '')}\t{asset.get('digest') or '-'}\t{asset.get('state') or '-'}")

	def links(self, path: str) -> None:
		for link in self.load(path):
			print(f"{link['name']}\t{link['url']}")

	def manifest(self, path: str) -> None:
		data = self.load(path)
		print(f"version\t{data.get('version', '')}")
		for platform in (data.get("platforms") or {}).values():
			print(f"url\t{platform.get('url', '')}")

	def release_body(self, notes: str, tag: str, name: str, commit: str, out: str) -> None:
		with open(notes, encoding="utf-8") as handle:
			body = handle.read()
		with open(out, "w", encoding="utf-8", newline="\n") as handle:
			json.dump({"tag_name": tag, "target_commitish": commit, "name": name, "body": body, "draft": True}, handle)


sys.stdout.reconfigure(encoding="utf-8", newline="\n")
command, *arguments = sys.argv[1:]
getattr(GithubJson(), command.replace("-", "_"))(*arguments)
PY
}

# gh_json into <out-file>, failing the job on unexpected input.
gh_json_file() { # <out-file> <command> <args...>
	local out="$1"
	shift
	gh_json "$@" >"$out" || ci_die "gh_json $1 failed on $2"
}

file_size() {
	wc -c <"$1" | tr -d ' '
}

file_digest() {
	printf 'sha256:%s\n' "$(sha256sum "$1" | cut -d' ' -f1)"
}

# git against GitHub with the token as an http.extraHeader scoped to GitHub
# (environment, not argv) and every trace that could print it switched off.
github_git() (
	unset GIT_TRACE GIT_TRACE_CURL GIT_TRACE_PACKET GIT_CURL_VERBOSE
	export GIT_TERMINAL_PROMPT=0 GIT_CONFIG_COUNT=1
	export GIT_CONFIG_KEY_0="http.$GITHUB_WEB_URL/.extraHeader"
	export GIT_CONFIG_VALUE_0="Authorization: Basic $git_basic"
	git "$@"
)

# github_call <retry 0|1> <method> <url> <out-file> [curl args...]
# Only idempotent calls retry: a retried POST could create a second release or
# hit an asset name a half-finished upload already holds.
github_call() {
	local retry="$1" method="$2" url="$3" out="$4"
	shift 4
	local retry_args=()
	if [[ "$retry" == 1 ]]; then
		retry_args=(--retry 3 --retry-delay 5)
	fi
	if ! curl --fail-with-body --silent --show-error --connect-timeout 20 \
		"${retry_args[@]}" --header "@$github_headers" --request "$method" --output "$out" "$@" "$url"; then
		if [[ -s "$out" ]]; then
			cat "$out" >&2
			printf "\n" >&2
		fi
		return 1
	fi
}

# Downloads a published file from the GitLab package registry. Redirects are
# not followed (the JOB-TOKEN header would go along); anything but 200 fails.
gitlab_download() {
	local url="$1" out="$2" status
	status="$(curl --silent --show-error --connect-timeout 20 --max-time 600 --retry 3 --retry-delay 5 \
		--header "@$gitlab_headers" --output "$out" --write-out '%{http_code}' "$url")" ||
		ci_die "download of $url failed"
	[[ "$status" == 200 ]] || ci_die "download of $url returned HTTP $status"
}


gh_json_file "$work/links.tsv" links "$release_dir/assets-links.json"
declare -a asset_names=()
while IFS=$'\t' read -r name url; do
	[[ "$name" =~ ^[A-Za-z0-9._-]+$ ]] || ci_die "asset name '$name' has characters unsafe for GitHub asset names"
	[[ "$name" == latest.json ]] && continue
	asset_names+=("$name")
	if [[ -n "${GITHUB_ASSETS_DIR:-}" ]]; then
		ci_require_file "$GITHUB_ASSETS_DIR/$name"
		cp -- "$GITHUB_ASSETS_DIR/$name" "$assets/$name"
	else
		[[ "$url" == "$CI_API_V4_URL/"* ]] || ci_die "asset $name links outside $CI_API_V4_URL: $url"
		if [[ -z "${gitlab_headers:-}" ]]; then
			gitlab_headers="$work/gitlab.headers"
			printf 'JOB-TOKEN: %s\n' "$CI_JOB_TOKEN" >"$gitlab_headers"
		fi
		gitlab_download "$url" "$assets/$name"
	fi
	ci_require_file "$assets/$name"
done <"$work/links.tsv"
[[ ${#asset_names[@]} -gt 0 ]] || ci_die "no assets listed in $release_dir/assets-links.json"
cp -- "$manifest" "$assets/latest.json"
asset_names+=("latest.json")

for name in "${asset_names[@]}"; do
	[[ "$name" == *.sha256 && -f "$assets/${name%.sha256}" ]] || continue
	(cd "$assets" && sha256sum --check --strict --quiet "$name") || ci_die "${name%.sha256} does not match $name - not publishing"
done

download_base="$GITHUB_WEB_URL/$GITHUB_REPO/releases/download/$tag/"
manifest_urls=0
gh_json_file "$work/manifest.tsv" manifest "$manifest"
while IFS=$'\t' read -r kind value; do
	if [[ "$kind" == version ]]; then
		[[ "$value" == "$version" ]] || ci_die "$manifest declares version '$value', expected $version"
		continue
	fi
	[[ "$value" == "$download_base"* ]] ||
		ci_die "$manifest downloads $value, outside $download_base (set GITHUB_RELEASE_URL for release-manifest.sh to $GITHUB_WEB_URL/$GITHUB_REPO)"
	[[ -f "$assets/${value#"$download_base"}" ]] || ci_die "$manifest downloads ${value#"$download_base"}, which this release does not publish"
	manifest_urls=$((manifest_urls + 1))
done <"$work/manifest.tsv"
[[ "$manifest_urls" -gt 0 ]] || ci_die "$manifest lists no platform URLs"
ci_log "${#asset_names[@]} assets ready for $GITHUB_REPO $tag"

# Prints the commit refs/tags/<tag> points at on GitHub (peeled), or nothing.
github_tag_commit() {
	local listing status=0
	listing="$(github_git ls-remote --exit-code --tags "$git_url" "refs/tags/$tag" "refs/tags/$tag^{}")" || status=$?
	case "$status" in
		0) ;;
		2) return 0 ;;
		*) ci_die "git ls-remote $git_url failed (exit $status)" ;;
	esac
	local peeled plain
	peeled="$(awk -v ref="refs/tags/$tag^{}" '$2 == ref { print $1 }' <<<"$listing")"
	plain="$(awk -v ref="refs/tags/$tag" '$2 == ref { print $1 }' <<<"$listing")"
	printf '%s\n' "${peeled:-$plain}"
}

remote_commit="$(github_tag_commit)"
if [[ -z "$remote_commit" ]]; then
	ci_log "pushing $tag at $CI_COMMIT_SHA to $git_url"
	github_git push --quiet "$git_url" "$CI_COMMIT_SHA:refs/tags/$tag" ||
		ci_log "push of $tag failed; checking whether it landed meanwhile"
	remote_commit="$(github_tag_commit)"
	[[ -n "$remote_commit" ]] || ci_die "tag $tag is not on $git_url after the push"
fi
[[ "$remote_commit" == "$CI_COMMIT_SHA" ]] ||
	ci_die "tag $tag on $git_url points at $remote_commit, not $CI_COMMIT_SHA - refusing to publish a release for another commit"
ci_log "tag $tag on $GITHUB_REPO points at $CI_COMMIT_SHA"

release_id=""
page=1
while [[ -z "$release_id" ]]; do
	github_call 1 GET "$api_repo/releases?per_page=$GITHUB_PAGE_SIZE&page=$page" "$work/releases.json" --max-time 60 ||
		ci_die "listing releases of $GITHUB_REPO failed"
	gh_json_file "$work/matches.tsv" match-releases "$work/releases.json" "$tag"
	mapfile -t matches <"$work/matches.tsv"
	if [[ ${#matches[@]} -gt 0 ]]; then
		# A published release wins; otherwise the first draft listed.
		release_id="${matches[0]%%$'\t'*}"
		for match in "${matches[@]}"; do
			[[ "${match#*$'\t'}" == false ]] && release_id="${match%%$'\t'*}" && break
		done
		[[ ${#matches[@]} -eq 1 ]] || ci_log "WARNING: ${#matches[@]} releases carry tag $tag; using $release_id, the others are left untouched"
		break
	fi
	gh_json_file "$work/length.txt" length "$work/releases.json"
	[[ "$(<"$work/length.txt")" -ge "$GITHUB_PAGE_SIZE" ]] || break
	page=$((page + 1))
	[[ "$page" -le "$GITHUB_MAX_PAGES" ]] || ci_die "no release $tag in the first $GITHUB_MAX_PAGES pages of $GITHUB_REPO releases"
done

if [[ -z "$release_id" ]]; then
	gh_json release-body "$release_dir/notes.md" "$tag" "Arcane Uplink $tag" "$CI_COMMIT_SHA" "$work/release-body.json" ||
		ci_die "composing the release body from $release_dir/notes.md failed"
	github_call 0 POST "$api_repo/releases" "$work/release.json" --max-time 60 \
		--header "Content-Type: application/json" --data-binary "@$work/release-body.json" ||
		ci_die "creating draft release $tag on $GITHUB_REPO failed"
	release_id="$(gh_json field "$work/release.json" id)"
	ci_log "created draft release $tag ($release_id)"
fi
[[ "$release_id" =~ ^[0-9]+$ ]] || ci_die "release id '$release_id' for $tag is not numeric"

fetch_release() {
	github_call 1 GET "$api_repo/releases/$release_id" "$work/release.json" --max-time 60 ||
		ci_die "reading release $tag ($release_id) failed"
}

declare -A remote_id=() remote_size=() remote_digest=() remote_state=()
load_remote_assets() {
	remote_id=() remote_size=() remote_digest=() remote_state=()
	gh_json_file "$work/assets.tsv" assets "$work/release.json"
	local id name size digest state
	while IFS=$'\t' read -r id name size digest state; do
		remote_id["$name"]="$id"
		remote_size["$name"]="$size"
		remote_digest["$name"]="$digest"
		remote_state["$name"]="$state"
	done <"$work/assets.tsv"
}

# True when the release asset <name> is complete and byte-identical to ours.
# Without a digest (GitHub omits it for some assets) <strict>=1 treats it as
# different and <strict>=0 accepts a size match.
asset_matches() {
	local name="$1" strict="$2"
	[[ -n "${remote_id[$name]:-}" && "${remote_state[$name]}" == uploaded ]] || return 1
	[[ "${remote_size[$name]}" == "$(file_size "$assets/$name")" ]] || return 1
	if [[ "${remote_digest[$name]}" == - ]]; then
		[[ "$strict" == 0 ]] || return 1
		ci_log "WARNING: GitHub reports no digest for $name; matched on size only"
		return 0
	fi
	[[ "${remote_digest[$name]}" == "$(file_digest "$assets/$name")" ]]
}

# Fails listing every difference between the release and the local asset set.
verify_release_assets() {
	local name problems=0
	load_remote_assets
	for name in "${asset_names[@]}"; do
		asset_matches "$name" 0 && continue
		ci_log "release asset $name is missing, incomplete or differs from the GitLab release"
		problems=$((problems + 1))
	done
	for name in "${!remote_id[@]}"; do
		[[ -f "$assets/$name" ]] && continue
		ci_log "release asset $name is not part of the GitLab release"
		problems=$((problems + 1))
	done
	[[ "$problems" -eq 0 ]]
}

delete_asset() {
	local name="$1"
	ci_log "deleting release asset $name (${remote_id[$name]})"
	github_call 1 DELETE "$api_repo/releases/assets/${remote_id[$name]}" "$work/delete.json" --max-time 60 ||
		ci_die "deleting release asset $name failed"
	unset 'remote_id[$name]'
}

# A failed upload can leave a partial asset under the same name, so every
# retry first deletes whatever the draft now holds for it.
upload_asset() {
	local name="$1" attempt
	for ((attempt = 1; attempt <= UPLOAD_ATTEMPTS; attempt++)); do
		ci_log "uploading $name ($(file_size "$assets/$name") bytes, attempt $attempt)"
		if github_call 0 POST "$GITHUB_UPLOADS_URL/repos/$GITHUB_REPO/releases/$release_id/assets?name=$name" "$work/upload.json" \
			--max-time 900 --header "Content-Type: application/octet-stream" --data-binary "@$assets/$name"; then
			return 0
		fi
		[[ "$attempt" -lt "$UPLOAD_ATTEMPTS" ]] || break
		sleep 5
		fetch_release
		load_remote_assets
		[[ -z "${remote_id[$name]:-}" ]] || delete_asset "$name"
	done
	ci_die "uploading $name to release $tag failed $UPLOAD_ATTEMPTS times"
}

fetch_release
draft="$(gh_json field "$work/release.json" draft)" || ci_die "reading the draft flag of release $tag failed"
[[ "$draft" == true || "$draft" == false ]] || ci_die "release $tag has no draft flag (got '$draft')"
if [[ "$draft" == false ]]; then
	verify_release_assets || ci_die "release $tag on $GITHUB_REPO is already published with different assets - not modifying a published release"
	ci_log "release $tag on $GITHUB_REPO is already published with all ${#asset_names[@]} assets; nothing to do"
	exit 0
fi

load_remote_assets
for name in "${!remote_id[@]}"; do
	[[ -f "$assets/$name" ]] || delete_asset "$name"
done
for name in "${asset_names[@]}"; do
	if asset_matches "$name" 1; then
		ci_log "keeping release asset $name (same size and digest)"
		continue
	fi
	[[ -z "${remote_id[$name]:-}" ]] || delete_asset "$name"
	upload_asset "$name"
done

fetch_release
verify_release_assets || ci_die "draft release $tag does not hold the expected assets after uploading - not publishing"
printf '{"draft":false,"make_latest":"true"}' >"$work/publish.json"
github_call 1 PATCH "$api_repo/releases/$release_id" "$work/release.json" --max-time 60 \
	--header "Content-Type: application/json" --data-binary "@$work/publish.json" ||
	ci_die "publishing release $tag failed"
[[ "$(gh_json field "$work/release.json" draft)" == false ]] || ci_die "release $tag is still a draft after publishing"
ci_log "published release $tag on $GITHUB_REPO with ${#asset_names[@]} assets"

