#!/usr/bin/env bash
# Tests check-release-binaries.sh and check-artifact-sizes.sh against fixture
# files in a throwaway directory.
#
# Usage: scripts/ci/tests/release-guards.sh
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
failures=0

check() { # name expected-exit actual-exit
	if [[ "$2" -eq "$3" ]]; then
		printf 'ok   %s\n' "$1"
	else
		printf 'FAIL %s (expected exit %s, got %s)\n' "$1" "$2" "$3"
		failures=$((failures + 1))
	fi
}

run() { # prints nothing; returns the exit code
	local rc=0
	"$@" >/dev/null 2>&1 || rc=$?
	echo "$rc"
}

clean="$work/clean.bin"
seeded="$work/seeded.bin"
head -c 4096 /dev/urandom >"$clean"
{ head -c 2048 /dev/urandom; printf 'UPLINK_TRAY_BADGE_DIR'; head -c 2048 /dev/urandom; } >"$seeded"
mkdir "$work/pack"
cp "$seeded" "$work/pack/agent"
tar -C "$work/pack" -czf "$work/seeded.tar.gz" agent

guard="$here/scripts/ci/check-release-binaries.sh"
check "guard passes a clean binary" 0 "$(run bash "$guard" "$clean")"
check "guard fails a seeded binary" 1 "$(run bash "$guard" "$seeded")"
check "guard fails a seeded tarball" 1 "$(run bash "$guard" "$work/seeded.tar.gz")"
check "guard fails a directory holding a seeded file" 1 "$(run bash "$guard" "$work")"

demo="$work/demo.bin"
{ head -c 1024 /dev/urandom; printf 'arcane-uplink-demo-data.marker'; head -c 1024 /dev/urandom; } >"$demo"
check "guard fails a binary with the demo data marker" 1 "$(run bash "$guard" "$demo")"

for name in dev.arcaneuplink.app-dev '\\.\pipe\arcane-uplink-dev' /run/arcane-uplink-dev/agent.sock \
	ArcaneUplinkAgent-Dev ArcaneUplink-Dev /var/lib/arcane-uplink-dev arcane-uplink-alerts-dev; do
	{ head -c 1024 /dev/urandom; printf '%s' "$name"; head -c 1024 /dev/urandom; } >"$work/dev.bin"
	check "guard fails a binary with the dev name $name" 1 "$(run bash "$guard" "$work/dev.bin")"
done
installed="$work/installed.bin"
printf '%s\n' dev.arcaneuplink.app '\\.\pipe\arcane-uplink' /run/arcane-uplink/agent.sock ArcaneUplink-Net \
	ArcaneUplinkAgent 'Arcane Uplink Agent' ArcaneUplink /var/lib/arcane-uplink arcane-uplink-alerts >"$installed"
check "guard passes a binary with the installed names" 0 "$(run bash "$guard" "$installed")"

sizes="$here/scripts/ci/check-artifact-sizes.sh"
mkdir "$work/dist"
head -c 1000 /dev/zero >"$work/dist/a.deb"
printf '*.deb 2000\n@total 5000\n' >"$work/ceilings.txt"
check "sizes pass within ceilings" 0 "$(ARTIFACT_CEILINGS="$work/ceilings.txt" run bash "$sizes" "$work/dist")"
head -c 3000 /dev/zero >"$work/dist/a.deb"
check "sizes fail an oversized file" 1 "$(ARTIFACT_CEILINGS="$work/ceilings.txt" run bash "$sizes" "$work/dist")"
head -c 1000 /dev/zero >"$work/dist/a.deb"
head -c 10 /dev/zero >"$work/dist/unknown.bin"
check "sizes fail a file without a ceiling" 1 "$(ARTIFACT_CEILINGS="$work/ceilings.txt" run bash "$sizes" "$work/dist")"

[[ $failures -eq 0 ]] || exit 1
