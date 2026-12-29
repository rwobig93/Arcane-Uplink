#!/usr/bin/env bash
# Tests release-github.sh with a fake `git` (tag store) and a fake `curl` that
# serves a stateful GitHub releases API and the GitLab package registry from
# files. No network, no repository changes. Needs python3 (or uv, which
# provides one) for the fake API and the script's JSON helper.
#
# Usage: scripts/ci/tests/release-github.sh
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
failures=0

check() { # name expected actual
	if [[ "$2" == "$3" ]]; then
		printf 'ok   %s\n' "$1"
	else
		printf 'FAIL %s (expected %s, got %s)\n' "$1" "$2" "$3"
		failures=$((failures + 1))
	fi
}

bin="$work/bin"
gh="$work/github"
remote="$work/remote"
mkdir -p "$bin" "$gh" "$remote" "$work/release"

if python3 -c 'import sys' >/dev/null 2>&1; then
	python_bin="$(command -v python3)"
elif command -v uv >/dev/null 2>&1 && python_bin="$(uv python find 2>/dev/null)"; then
	command -v cygpath >/dev/null 2>&1 && python_bin="$(cygpath -u "$python_bin")"
else
	echo "FAIL release-github tests need python3 (or uv to provide one)" >&2
	exit 1
fi
printf '#!/bin/sh\nexec "%s" "$@"\n' "$python_bin" >"$bin/python3"

# git: the GitHub tag store is $FAKE_GH_DIR/tag-<tag> (one commit id). Every
# call's argv is logged; GitHub calls must carry the token header from the
# environment.
cat >"$bin/git" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$FAKE_GH_DIR/git-argv.log"
case "$1" in
rev-parse) echo false; exit 0 ;;
cat-file) exit 0 ;;
esac
expected="Authorization: Basic $(printf 'x-access-token:%s' "$FAKE_TOKEN" | base64 | tr -d '\n')"
[[ "${GIT_CONFIG_KEY_0:-}" == "http.https://github.com/.extraHeader" && "${GIT_CONFIG_VALUE_0:-}" == "$expected" ]] ||
	{ echo "fatal: Authentication failed" >&2; exit 128; }
case "$1" in
ls-remote)
	tag_file="$FAKE_GH_DIR/tag-$FAKE_TAG"
	[[ -f "$tag_file" ]] || exit 2
	printf '%s\trefs/tags/%s\n' "$(cat "$tag_file")" "$FAKE_TAG"
	;;
push)
	refspec="${*: -1}"
	printf '%s\n' "${refspec%%:*}" >"$FAKE_GH_DIR/tag-${refspec##*/}"
	echo "PUSH $refspec" >>"$FAKE_GH_DIR/requests.log"
	;;
*) exit 1 ;;
esac
EOF

cat >"$bin/curl" <<'EOF'
#!/bin/sh
exec python3 "$FAKE_GH_DIR/fake_github.py" "$@"
EOF

cat >"$gh/fake_github.py" <<'EOF'
"""Fake curl: a stateful GitHub releases API ($FAKE_GH_DIR/state.json) and the GitLab package registry ($FAKE_REMOTE)."""

import hashlib
import json
import os
import subprocess
import sys
from urllib.parse import parse_qs, urlsplit

VALUED = {"--connect-timeout", "--max-time", "--retry", "--retry-delay", "--header", "--request", "--output", "--data-binary", "--write-out"}


def native(path: str) -> str:
	tmp = os.environ.get("FAKE_TMP_NATIVE")
	if tmp and path.startswith("/tmp/"):
		return tmp + path[4:]
	if os.name == "nt" and path.startswith("/"):
		return subprocess.run(["cygpath", "-w", path], capture_output=True, text=True, check=True).stdout.strip()
	return path


class FakeCurl:
	def __init__(self, argv: list[str]) -> None:
		self.dir = native(os.environ["FAKE_GH_DIR"])
		self.headers: list[str] = []
		self.method = "GET"
		self.output: str | None = None
		self.data: bytes = b""
		self.write_out: str | None = None
		self.fail = False
		self.url = ""
		with open(os.path.join(self.dir, "curl-argv.log"), "a", encoding="utf-8") as log:
			log.write(" ".join(argv) + "\n")
		args = iter(argv)
		for arg in args:
			if arg in VALUED:
				value = next(args)
				if arg == "--header":
					if value.startswith("@"):
						with open(native(value[1:]), encoding="utf-8") as handle:
							self.headers.extend(line.strip() for line in handle if line.strip())
					else:
						self.headers.append(value)
				elif arg == "--request":
					self.method = value
				elif arg == "--output":
					self.output = native(value)
				elif arg == "--data-binary":
					with open(native(value[1:]), "rb") as handle:
						self.data = handle.read()
				elif arg == "--write-out":
					self.write_out = value
			elif arg == "--fail-with-body":
				self.fail = True
			elif not arg.startswith("--"):
				self.url = arg

	def state(self) -> dict:
		with open(os.path.join(self.dir, "state.json"), encoding="utf-8") as handle:
			return json.load(handle)

	def save(self, state: dict) -> None:
		with open(os.path.join(self.dir, "state.json"), "w", encoding="utf-8") as handle:
			json.dump(state, handle)

	def log(self, line: str) -> None:
		with open(os.path.join(self.dir, "requests.log"), "a", encoding="utf-8") as handle:
			handle.write(line + "\n")

	def respond(self, status: int, body: bytes = b"") -> int:
		if self.output:
			with open(self.output, "wb") as handle:
				handle.write(body)
		else:
			sys.stdout.buffer.write(body)
		if self.write_out == "%{http_code}":
			sys.stdout.write(str(status))
		return 22 if self.fail and status >= 400 else 0

	def respond_json(self, status: int, value: object) -> int:
		return self.respond(status, json.dumps(value).encode())

	def run(self) -> int:
		parts = urlsplit(self.url)
		if parts.netloc == "gitlab.example.test":
			if f"JOB-TOKEN: {os.environ['FAKE_JOB_TOKEN']}" not in self.headers:
				return self.respond(401)
			path = os.path.join(native(os.environ["FAKE_REMOTE"]), parts.path.rsplit("/", 1)[-1])
			if not os.path.isfile(path):
				return self.respond(404)
			with open(path, "rb") as handle:
				return self.respond(200, handle.read())
		if parts.netloc not in ("api.github.com", "uploads.github.com"):
			return self.respond(404)
		if f"Authorization: Bearer {os.environ['FAKE_TOKEN']}" not in self.headers or "Accept: application/vnd.github+json" not in self.headers:
			return self.respond_json(401, {"message": "Bad credentials"})
		prefix = f"/repos/{os.environ['FAKE_GH_REPO']}/releases"
		if not parts.path.startswith(prefix):
			return self.respond_json(404, {"message": "Not Found"})
		rest = parts.path[len(prefix):].strip("/").split("/") if parts.path != prefix else []
		query = parse_qs(parts.query)
		state = self.state()
		releases = state["releases"]
		if parts.netloc == "uploads.github.com":
			name = query["name"][0]
			self.log(f"UPLOAD {name}")
			release = next((item for item in releases if str(item["id"]) == rest[0]), None)
			if release is None:
				return self.respond_json(404, {"message": "Not Found"})
			if any(asset["name"] == name for asset in release["assets"]):
				return self.respond_json(422, {"message": "Validation Failed", "errors": [{"code": "already_exists"}]})
			asset = {"id": state["next_id"], "name": name, "size": len(self.data), "digest": "sha256:" + hashlib.sha256(self.data).hexdigest(), "state": "uploaded"}
			state["next_id"] += 1
			marker = os.path.join(self.dir, f"failed-{name}")
			if os.environ.get("FAKE_FAIL_UPLOAD") == name and not os.path.exists(marker):
				open(marker, "w").close()
				asset.update(size=len(self.data) // 2, digest=None, state="open")
				release["assets"].append(asset)
				self.save(state)
				return self.respond_json(502, {"message": "Bad Gateway"})
			release["assets"].append(asset)
			self.save(state)
			return self.respond_json(201, asset)
		self.log(f"{self.method} {parts.path}" + (f" page={query['page'][0]}" if "page" in query else ""))
		if self.method == "GET" and not rest:
			page, per_page = int(query.get("page", ["1"])[0]), int(query.get("per_page", ["30"])[0])
			ordered = sorted(releases, key=lambda item: item["id"], reverse=True)
			return self.respond_json(200, ordered[(page - 1) * per_page:page * per_page])
		if self.method == "POST" and not rest:
			body = json.loads(self.data)
			release = {"id": state["next_id"], "tag_name": body["tag_name"], "name": body.get("name"), "body": body.get("body"), "draft": bool(body.get("draft")), "assets": []}
			state["next_id"] += 1
			releases.append(release)
			self.save(state)
			return self.respond_json(201, release)
		if rest[0] == "assets" and self.method == "DELETE":
			for release in releases:
				release["assets"] = [asset for asset in release["assets"] if str(asset["id"]) != rest[1]]
			self.save(state)
			return self.respond(204)
		release = next((item for item in releases if str(item["id"]) == rest[0]), None)
		if release is None:
			return self.respond_json(404, {"message": "Not Found"})
		if self.method == "PATCH":
			release.update(json.loads(self.data))
			self.save(state)
		return self.respond_json(200, release)


def inspect() -> None:
	"""Prints the fake's state for assertions: one line per release and per asset."""
	with open(os.path.join(native(os.environ["FAKE_GH_DIR"]), "state.json"), encoding="utf-8") as handle:
		state = json.load(handle)
	for release in state["releases"]:
		print(f"release {release['id']} {release['tag_name']} draft={str(release['draft']).lower()} make_latest={release.get('make_latest', '-')}")
		print(f"body {release['id']} {release.get('body') or ''}".rstrip())
		for asset in release["assets"]:
			print(f"asset {release['id']} {asset['name']} {asset['digest']} {asset['state']}")


sys.stdout.reconfigure(newline="\n")
if sys.argv[1:] == ["--inspect"]:
	inspect()
	sys.exit(0)
sys.exit(FakeCurl(sys.argv[1:]).run())
EOF
chmod +x "$bin/python3" "$bin/git" "$bin/curl"
export PATH="$bin:$PATH"

version=1.2.3
tag="v$version"
commit="$(printf 'a%.0s' {1..40})"
other_commit="$(printf 'b%.0s' {1..40})"
token="fake-github-token-for-tests"
job_token="fake-gitlab-job-token"
api="https://gitlab.example.test/api/v4"
export FAKE_GH_DIR="$gh" FAKE_REMOTE="$remote" FAKE_TOKEN="$token" FAKE_JOB_TOKEN="$job_token" FAKE_GH_REPO=o/r FAKE_TAG="$tag"
# The fake translates /tmp paths itself (Git Bash leaves some arguments
# unconverted); one cygpath here saves one per path and call.
if command -v cygpath >/dev/null 2>&1; then
	export FAKE_TMP_NATIVE="$(cygpath -m /tmp)"
fi

printf 'deb bytes\n' >"$remote/a.deb"
(cd "$remote" && sha256sum a.deb >a.deb.sha256)
printf 'signature\n' >"$remote/b.sig"
printf 'bundle bytes\n' >"$remote/c.flatpak"
printf '{"gitlab": true}\n' >"$remote/latest.json"
links=""
for file in a.deb a.deb.sha256 b.sig c.flatpak latest.json; do
	links+="${links:+,}{\"name\":\"$file\",\"url\":\"$api/projects/1/packages/generic/pkg/$version/$file\",\"direct_asset_path\":\"/$file\",\"link_type\":\"other\"}"
done
printf '[%s]\n' "$links" >"$work/release/assets-links.json"
printf 'Release notes line\n' >"$work/release/notes.md"
manifest="$work/github-latest.json"
printf '{"version": "%s", "platforms": {"linux-x86_64-deb": {"url": "https://github.com/o/r/releases/download/%s/a.deb"}}}\n' "$version" "$tag" >"$manifest"

digest() {
	printf 'sha256:%s' "$(sha256sum "$1" | cut -d' ' -f1)"
}
size() {
	wc -c <"$1" | tr -d ' '
}

# seed <releases JSON array>: fresh fake GitHub state, no tag unless set after.
seed() {
	rm -f "$gh"/state.json "$gh"/tag-* "$gh"/failed-*
	printf '{"next_id": 1000, "releases": %s}\n' "$1" >"$gh/state.json"
}

inspect() {
	python3 "$gh/fake_github.py" --inspect
}

requests() { # count of request-log lines matching the extended regex $1
	grep -cE "$1" "$gh/requests.log" || true
}

run_github() { # extra env assignments as args; sets rc
	: >"$gh/requests.log"
	set +e
	env -u GITLAB_CI RELEASE_VERSION="$version" WT_GITHUB_MIRROR_TOKEN="$token" CI_COMMIT_SHA="$commit" \
		CI_JOB_TOKEN="$job_token" CI_API_V4_URL="$api" GITHUB_REPO=o/r "$@" \
		bash "$here/scripts/ci/release-github.sh" "$work/release" "$manifest" >"$work/run.log" 2>&1
	rc=$?
	set -e
	cat "$work/run.log" >>"$work/all-runs.log"
}

asset_json() { # id name file [state]: an asset entry matching <file>
	printf '{"id": %s, "name": "%s", "size": %s, "digest": "%s", "state": "%s"}' "$1" "$2" "$(size "$3")" "$(digest "$3")" "${4:-uploaded}"
}

# Fresh run: no tag, no release.
seed '[]'
run_github
check "fresh: exits 0" 0 "$rc"
check "fresh: tag pushed at the commit" "$commit" "$(cat "$gh/tag-$tag" 2>/dev/null)"
check "fresh: one release created" 1 "$(requests '^POST /repos/o/r/releases$')"
check "fresh: every asset uploaded once" 5 "$(requests '^UPLOAD ')"
check "fresh: release published as latest" 1 "$(inspect | grep -c "^release 1000 $tag draft=false make_latest=true$")"
check "fresh: notes become the body" 1 "$(inspect | grep -c '^body 1000 Release notes line$')"
check "fresh: latest.json is the GitHub manifest" 1 "$(inspect | grep -c "^asset 1000 latest.json $(digest "$manifest") uploaded$")"
check "fresh: Flatpak bundle uploaded intact" 1 "$(inspect | grep -c "^asset 1000 c.flatpak $(digest "$remote/c.flatpak") uploaded$")"
check "fresh: deb uploaded intact" 1 "$(inspect | grep -c "^asset 1000 a.deb $(digest "$remote/a.deb") uploaded$")"

# Retry of the finished release: verified, nothing changes.
run_github
check "published: exits 0" 0 "$rc"
check "published: no mutation" 0 "$(requests '^(POST|PATCH|DELETE|UPLOAD|PUSH)')"

# Published with a differing asset: fails without touching it.
seed "[{\"id\": 5, \"tag_name\": \"$tag\", \"draft\": false, \"assets\": [$(asset_json 51 a.deb "$remote/a.deb"), $(asset_json 52 a.deb.sha256 "$remote/a.deb.sha256"), $(asset_json 53 b.sig "$remote/a.deb"), $(asset_json 54 latest.json "$manifest")]}]"
printf '%s\n' "$commit" >"$gh/tag-$tag"
run_github
check "published mismatch: fails" 1 "$rc"
check "published mismatch: no mutation" 0 "$(requests '^(POST|PATCH|DELETE|UPLOAD|PUSH)')"

# Interrupted draft: one complete asset, one with the wrong bytes, one missing,
# one no longer in the release; the draft sits on page 2 of the listing.
others=""
for i in $(seq 1 100); do
	others+=",{\"id\": $((2000 + i)), \"tag_name\": \"v0.0.$i\", \"draft\": false, \"assets\": []}"
done
seed "[{\"id\": 7, \"tag_name\": \"$tag\", \"draft\": true, \"assets\": [$(asset_json 71 a.deb "$remote/a.deb"), $(asset_json 72 b.sig "$remote/a.deb"), $(asset_json 73 stale.txt "$remote/b.sig")]}$others]"
printf '%s\n' "$commit" >"$gh/tag-$tag"
run_github
check "draft retry: exits 0" 0 "$rc"
check "draft retry: found on page 2" 1 "$(requests '^GET /repos/o/r/releases page=2$')"
check "draft retry: no second release" 0 "$(requests '^POST /repos/o/r/releases$')"
check "draft retry: tag not pushed again" 0 "$(requests '^PUSH')"
check "draft retry: bad asset deleted" 1 "$(requests '^DELETE /repos/o/r/releases/assets/72$')"
check "draft retry: stale asset deleted" 1 "$(requests '^DELETE /repos/o/r/releases/assets/73$')"
check "draft retry: good asset kept" 0 "$(requests '^(UPLOAD a\.deb|DELETE /repos/o/r/releases/assets/71)$')"
check "draft retry: bad asset re-uploaded" 1 "$(requests '^UPLOAD b\.sig$')"
check "draft retry: missing assets uploaded" 3 "$(requests '^UPLOAD (a\.deb\.sha256|c\.flatpak|latest\.json)$')"
check "draft retry: published" 1 "$(inspect | grep -c "^release 7 $tag draft=false make_latest=true$")"
check "draft retry: final asset set" "a.deb a.deb.sha256 b.sig c.flatpak latest.json" "$(inspect | awk '$1 == "asset" && $2 == 7 { print $3 }' | sort | tr '\n' ' ' | sed 's/ $//')"

# An upload that fails half way leaves a partial asset; the run replaces it.
seed '[]'
run_github FAKE_FAIL_UPLOAD=b.sig
check "failed upload: recovered in the same run" 0 "$rc"
check "failed upload: uploaded twice" 2 "$(requests '^UPLOAD b\.sig$')"
check "failed upload: partial asset deleted" 1 "$(requests '^DELETE /repos/o/r/releases/assets/')"
check "failed upload: intact afterwards" 1 "$(inspect | grep -c "^asset 1000 b.sig $(digest "$remote/b.sig") uploaded$")"

# Tag already on GitHub at another commit.
seed '[]'
printf '%s\n' "$other_commit" >"$gh/tag-$tag"
run_github
check "tag elsewhere: fails" 1 "$rc"
check "tag elsewhere: no release work" 0 "$(requests '^(GET|POST|PATCH|DELETE|UPLOAD|PUSH)')"

# Manifest for another repository.
seed '[]'
run_github GITHUB_REPO=o/other FAKE_GH_REPO=o/other
check "foreign manifest: fails" 1 "$rc"
check "foreign manifest: nothing sent" 0 "$(requests '.')"

# A download that does not match its .sha256.
cp "$remote/a.deb" "$work/a.deb.orig"
printf 'tampered\n' >"$remote/a.deb"
seed '[]'
run_github
check "checksum mismatch: fails" 1 "$rc"
check "checksum mismatch: nothing sent" 0 "$(requests '.')"
mv "$work/a.deb.orig" "$remote/a.deb"

# Local dry run: files from GITHUB_ASSETS_DIR, the registry is never asked
# (a wrong job token would fail any download).
seed '[]'
run_github GITHUB_ASSETS_DIR="$remote" CI_JOB_TOKEN=wrong
check "assets dir: exits 0" 0 "$rc"
check "assets dir: published" 1 "$(inspect | grep -c "^release 1000 $tag draft=false make_latest=true$")"

# Nothing to release.
seed '[]'
run_github RELEASE_SKIP=1
check "skip: exits 0" 0 "$rc"
check "skip: nothing sent" 0 "$(requests '.')"

basic="$(printf 'x-access-token:%s' "$token" | base64 | tr -d '\n')"
leaks=0
for secret in "$token" "$basic" "$job_token"; do
	for log in "$work/all-runs.log" "$gh/git-argv.log" "$gh/curl-argv.log"; do
		[[ -f "$log" ]] || continue
		if grep -qF "$secret" "$log"; then
			leaks=$((leaks + 1))
		fi
	done
done
check "no token in output or argv" 0 "$leaks"

[[ "$failures" -eq 0 ]] || { printf '%s test(s) failed\n' "$failures" >&2; exit 1; }
printf 'all release-github tests passed\n'
