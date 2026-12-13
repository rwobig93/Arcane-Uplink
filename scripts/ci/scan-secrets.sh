#!/bin/sh
# MR secret scan: gitleaks over the commits a merge request adds (or over the
# whole history when CI_MERGE_REQUEST_DIFF_BASE_SHA is unset, as in a local run).
# Blocking: any finding outside the baseline fails the job. The ruleset is the
# gitleaks default plus scripts/ci/gitleaks.toml; findings already triaged live
# in scripts/ci/gitleaks-baseline.json (a gitleaks JSON report, keyed by the
# finding fingerprint). Gitleaks has no telemetry and reads no remote rules.
#
# The image is the digest-pinned GITLEAKS_IMAGE from .gitlab/ci/templates.yml;
# the CI job runs this script inside it, so git and gitleaks come from there.
#
# Usage: sh scripts/ci/scan-secrets.sh            (gitleaks and git on PATH)
#        sh scripts/ci/scan-secrets.sh --docker   (runs the pinned image locally)
#        sh scripts/ci/scan-secrets.sh --baseline (docker; rewrites the baseline
#                                                  from the current findings)
# Env:   CI_MERGE_REQUEST_DIFF_BASE_SHA (range start), GITLEAKS_IMAGE (override).
# Exit:  0 clean, 1 findings or a setup error.
set -eu

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$repo_root"

config=scripts/ci/gitleaks.toml
baseline=scripts/ci/gitleaks-baseline.json

die() {
	printf 'scan-secrets: %s\n' "$*" >&2
	exit 1
}

image="${GITLEAKS_IMAGE:-}"
if [ -z "$image" ]; then
	image="$(sed -n 's/^[[:space:]]*GITLEAKS_IMAGE:[[:space:]]*"\(.*\)"[[:space:]]*$/\1/p' .gitlab/ci/templates.yml)"
fi

mode="${1:-scan}"
case "$mode" in
	--docker | --baseline)
		[ -n "$image" ] || die "GITLEAKS_IMAGE not found in .gitlab/ci/templates.yml"
		command -v docker >/dev/null 2>&1 || die "docker not found"
		inner="scripts/ci/scan-secrets.sh"
		[ "$mode" = "--baseline" ] && inner="scripts/ci/scan-secrets.sh --write-baseline"
		exec docker run --rm --entrypoint sh -v "$repo_root:/repo" -w /repo "$image" -c "sh $inner"
		;;
	scan | --write-baseline) ;;
	*) die "unknown argument '$mode'" ;;
esac

command -v gitleaks >/dev/null 2>&1 || die "gitleaks not found (use --docker)"
[ -f "$config" ] || die "missing $config"
[ -f "$baseline" ] || die "missing $baseline"

# The container user may not own the checkout.
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0="$repo_root"

if [ -n "${CI_MERGE_REQUEST_DIFF_BASE_SHA:-}" ]; then
	git cat-file -e "$CI_MERGE_REQUEST_DIFF_BASE_SHA^{commit}" 2>/dev/null ||
		die "merge base $CI_MERGE_REQUEST_DIFF_BASE_SHA is not in the clone (the job needs GIT_DEPTH: \"0\")"
	log_opts="$CI_MERGE_REQUEST_DIFF_BASE_SHA..HEAD"
else
	log_opts="--all"
fi

if [ "$mode" = "--write-baseline" ]; then
	gitleaks git --config "$config" --redact --no-banner --exit-code 0 \
		--report-format json --report-path "$baseline" --log-opts "$log_opts" .
	printf 'scan-secrets: baseline written to %s\n' "$baseline" >&2
	exit 0
fi

printf 'scan-secrets: scanning %s\n' "$log_opts" >&2
gitleaks git --config "$config" --baseline-path "$baseline" --redact --no-banner \
	--exit-code 1 --log-opts "$log_opts" . ||
	die "gitleaks reported findings - remove the secret (and rotate it), or triage it into $baseline if it is a false positive"
printf 'scan-secrets: no new findings\n' >&2
