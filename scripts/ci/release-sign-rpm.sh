#!/usr/bin/env bash
# CI release:sign, before release-sign.sh: GPG-signs the release rpm with the
# project release key so `dnf install ./<rpm>` verifies it (Fedora enforces
# rpm signatures). rpmsign rewrites the rpm, so this runs before the minisign
# .sig is made, and it rewrites the rpm's .sha256 after checking the build
# job's one. It
#   1. checks the unsigned rpm against the build job's .sha256,
#   2. imports the key into a throwaway GNUPGHOME (0700, removed on exit) and
#      refuses any key whose fingerprint is not RPM_GPG_KEY_FINGERPRINT,
#   3. signs with rpmsign; the passphrase reaches gpg on file descriptor 3
#      (loopback pinentry), never on a command line,
#   4. verifies the result with `rpm -K` against a fresh rpm keyring holding
#      only the exported public key,
#   5. writes <dist>/RPM-GPG-KEY-arcane-uplink.asc (armored public key),
#      <dist>/rpm-gpg-fingerprint.txt (fingerprint only, read by
#      release-notes.sh) and the new <rpm>.sha256.
#
# Usage: scripts/ci/release-sign-rpm.sh <dist-dir>
# Env:   RELEASE_VERSION          X.Y.Z (release:version dotenv)
#        RPM_GPG_PRIVATE_KEY      path to the armored secret key (GitLab File
#                                 variable, protected, environment release-signing)
#        RPM_GPG_PASSPHRASE       the key's passphrase (masked, protected, same scope)
#        RPM_GPG_KEY_FINGERPRINT  expected primary key fingerprint (spaces allowed)
#        RELEASE_SKIP             1 = nothing to release, exit 0
# Tools: rpm, rpmsign, gpg, gpg-agent, gpgconf, sha256sum (release-sign-rpm-tools.sh).
# Exit:  0 signed and verified (or skipped), 1 on any failure.
set +x
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
# shellcheck source=scripts/ci/lib.sh
. scripts/ci/lib.sh

dist="${1:?usage: release-sign-rpm.sh <dist-dir>}"

if ci_release_skipped; then
	exit 0
fi

ci_require_env RELEASE_VERSION "from the release:version dotenv"
ci_require_env RPM_GPG_PRIVATE_KEY "File variable holding the armored secret key, Protected, environment scope release-signing"
ci_require_env RPM_GPG_PASSPHRASE "Masked + Protected variable, environment scope release-signing"
ci_require_env RPM_GPG_KEY_FINGERPRINT "the release key's fingerprint (not secret)"
version="$RELEASE_VERSION"
ci_is_semver "$version" || ci_die "RELEASE_VERSION '$version' is not X.Y.Z"
[[ -f "$RPM_GPG_PRIVATE_KEY" && -s "$RPM_GPG_PRIVATE_KEY" ]] ||
	ci_die "RPM_GPG_PRIVATE_KEY is not a path to a non-empty file - set it as a GitLab variable of type File"
[[ "$RPM_GPG_PASSPHRASE" != *$'\n'* ]] || ci_die "RPM_GPG_PASSPHRASE spans more than one line; gpg reads only the first"
for tool in rpm rpmsign gpg gpgconf sha256sum; do
	command -v "$tool" >/dev/null 2>&1 || ci_die "$tool not found in this job image (scripts/ci/release-sign-rpm-tools.sh installs it)"
done
ci_log "$(rpm --version) | $(gpg --version | head -n 1)"

expected="$(printf '%s' "$RPM_GPG_KEY_FINGERPRINT" | tr -d ' ' | tr '[:lower:]' '[:upper:]')"
[[ "$expected" =~ ^([0-9A-F]{40}|[0-9A-F]{64})$ ]] ||
	ci_die "RPM_GPG_KEY_FINGERPRINT is not a 40 or 64 hex digit fingerprint"

mapfile -t rpms < <(ci_release_installers "$version" | grep '\.rpm$')
[[ ${#rpms[@]} -eq 1 ]] || ci_die "expected exactly one rpm in the release installer list, found ${#rpms[@]}"
rpm_file="${rpms[0]}"
rpm_path="$dist/$rpm_file"
public_key_file="$(ci_rpm_public_key_file)"
fingerprint_file="$(ci_rpm_fingerprint_file)"

# --- 1. unsigned build output ----------------------------------------------------
ci_require_file "$rpm_path"
ci_require_file "$rpm_path.sha256"
(cd "$dist" && sha256sum --check --strict --quiet "$rpm_file.sha256") ||
	ci_die "$rpm_path does not match $rpm_file.sha256 - artifact changed after the build job"
[[ ! -e "$rpm_path.sig" ]] || ci_die "$rpm_path.sig already exists - rpm GPG signing must run before minisign signing"

# --- 2. throwaway keyring ----------------------------------------------------------
umask 077
work="$(mktemp -d)"
export GNUPGHOME="$work/gnupg"
cleanup() {
	gpgconf --kill gpg-agent >/dev/null 2>&1 || true
	rm -rf -- "$work"
}
trap cleanup EXIT
trap 'exit 1' INT TERM HUP
mkdir -m 0700 "$GNUPGHOME"

gpg --batch --no-tty --quiet --import "$RPM_GPG_PRIVATE_KEY" >/dev/null ||
	ci_die "gpg could not import RPM_GPG_PRIVATE_KEY (expects an armored secret key export)"

# One secret primary key, its fingerprint the expected one, able to sign.
mapfile -t primaries < <(gpg --batch --no-tty --with-colons --list-secret-keys |
	awk -F: '$1 == "sec" { capabilities = $12; want = 1; next } want && $1 == "fpr" { print $10 ":" capabilities; want = 0 }')
[[ ${#primaries[@]} -eq 1 ]] || ci_die "RPM_GPG_PRIVATE_KEY holds ${#primaries[@]} secret primary keys, expected exactly 1"
fingerprint="${primaries[0]%%:*}"
capabilities="${primaries[0]#*:}"
[[ "$fingerprint" == "$expected" ]] ||
	ci_die "RPM_GPG_PRIVATE_KEY has fingerprint $fingerprint, RPM_GPG_KEY_FINGERPRINT expects $expected - wrong key or stale variable"
[[ "$capabilities" == *S* ]] || ci_die "key $fingerprint has no usable signing (sub)key (expired or revoked?)"
ci_log "imported release key $fingerprint"

# --- 3. sign -----------------------------------------------------------------------
# rpmsign appends %_gpg_sign_cmd_extra_args to its gpg call; the passphrase
# arrives on fd 3 from a here-document, so it never appears in an argv.
rpmsign --addsign \
	--define "_gpg_path $GNUPGHOME" \
	--define "_gpg_name $fingerprint" \
	--define "_gpg_sign_cmd_extra_args --batch --no-tty --pinentry-mode loopback --passphrase-fd 3" \
	"$rpm_path" >&2 3<<EOF || ci_die "rpmsign failed for $rpm_file"
$RPM_GPG_PASSPHRASE
EOF

# --- 4. verify against the exported public key only -------------------------------
gpg --batch --no-tty --armor --export-options export-minimal --export "$fingerprint" >"$work/$public_key_file"
[[ -s "$work/$public_key_file" ]] || ci_die "gpg exported no public key for $fingerprint"
rpmdb="$work/rpmdb"
mkdir -p "$rpmdb"
rpm --dbpath "$rpmdb" --initdb || ci_die "rpm --initdb failed"
rpm --dbpath "$rpmdb" --import "$work/$public_key_file" || ci_die "rpm --import of the exported public key failed"
check="$(rpm --dbpath "$rpmdb" -K "$rpm_path" 2>&1)" || ci_die "rpm -K failed: $check"
[[ "$check" == *": digests signatures OK" ]] || ci_die "rpm -K did not report a verified signature: $check"
ci_log "rpm -K: $check"

# --- 5. outputs --------------------------------------------------------------------
umask 022
install -m 0644 -- "$work/$public_key_file" "$dist/$public_key_file"
printf '%s\n' "$fingerprint" >"$dist/$fingerprint_file"
(cd "$dist" && sha256sum "$rpm_file" >"$rpm_file.sha256") || ci_die "writing $rpm_file.sha256 failed"
ci_log "signed $rpm_file with $fingerprint; wrote $public_key_file, $fingerprint_file and a new $rpm_file.sha256"
