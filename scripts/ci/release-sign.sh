#!/usr/bin/env bash
# CI release:sign (items 11-6/11-7, review fix): the ONLY job that receives
# TAURI_SIGNING_PRIVATE_KEY / _PASSWORD (environment scope release-signing,
# see packaging/updater/README.md). Runs in a digest-pinned node image on a
# fresh `general` container and executes no repo build code: no cargo, no
# pnpm install, no build.rs, no npm lifecycle script. It
#   1. checks the unsigned build output (every contract file, .sha256 matches,
#      no .sig yet),
#   2. fetches @tauri-apps/cli $TAURI_CLI_VERSION + its linux-x64-gnu binary
#      with `npm pack`, refusing tarballs whose sha512 differs from
#      ui/pnpm-lock.yaml (extracted, never installed - no scripts run),
#   3. runs `tauri signer sign` once per installer,
#   4. verifies every .sig against packaging/updater/updater.pub (key id,
#      prehashed Ed25519, trusted comment names the asset) - a wrong key in
#      the CI variables fails here instead of shipping unverifiable updates.
# Checksums are made by the build jobs, before signing (no .sig.sha256).
#
# Usage: scripts/ci/release-sign.sh <dist-dir>
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
# shellcheck source=scripts/ci/lib.sh
. scripts/ci/lib.sh

dist="${1:?usage: release-sign.sh <dist-dir>}"

if ci_release_skipped; then
	exit 0
fi

ci_require_env RELEASE_VERSION "from the release:version dotenv"
ci_require_env TAURI_CLI_VERSION "pinned in .gitlab/ci/release-pipeline.yml"
ci_require_env TAURI_SIGNING_PRIVATE_KEY "Protected + masked variable with environment scope release-signing - see packaging/updater/README.md"
ci_require_env TAURI_SIGNING_PRIVATE_KEY_PASSWORD "Protected + masked variable with environment scope release-signing - see packaging/updater/README.md"
version="$RELEASE_VERSION"
ci_is_semver "$version" || ci_die "RELEASE_VERSION '$version' is not X.Y.Z"
for tool in node npm sha256sum tar base64; do
	command -v "$tool" >/dev/null 2>&1 || ci_die "$tool not found in this job image"
done

lockfile="ui/pnpm-lock.yaml"
public_key="packaging/updater/updater.pub"
ci_require_file "$lockfile"
ci_require_file "$public_key"

# --- 1. unsigned build output ------------------------------------------------
mapfile -t installers < <(ci_release_installers "$version")
tarball="arcane-uplink-agent-${version}-linux-x86_64.tar.gz"
for file in "${installers[@]}" "$tarball"; do
	ci_require_file "$dist/$file"
	ci_require_file "$dist/$file.sha256"
	(cd "$dist" && sha256sum --check --strict --quiet "$file.sha256") ||
		ci_die "$dist/$file does not match $file.sha256 - artifact changed after the build job"
done
for file in "${installers[@]}"; do
	[[ ! -e "$dist/$file.sig" ]] || ci_die "$dist/$file.sig came from a build job - builds must stay unsigned; only release:sign signs"
done

# --- 2. pinned tauri CLI, integrity from the lockfile -------------------------
tool_dir="$(mktemp -d)"
trap 'rm -rf "$tool_dir"' EXIT
export npm_config_update_notifier=false npm_config_fund=false npm_config_audit=false

lockfile_integrity() {
	local spec="$1"
	awk -v key="  '$spec':" '
		{ sub(/\r$/, "") }
		found && /integrity:/ { sub(/.*integrity: */, ""); sub(/[},].*/, ""); print; exit }
		$0 == key { found = 1; next }
		found { exit }
	' "$lockfile"
}

# Fetches $1@$TAURI_CLI_VERSION with npm pack, checks its sha512 against the
# lockfile and extracts it (no install, so no lifecycle script runs) into $2.
fetch_pinned_package() {
	local name="$1" dest="$2" spec expected tgz actual
	spec="$name@$TAURI_CLI_VERSION"
	expected="$(lockfile_integrity "$spec")"
	[[ "$expected" == sha512-* ]] || ci_die "$spec not in $lockfile - TAURI_CLI_VERSION must match the repo's @tauri-apps/cli"
	tgz="$(cd "$tool_dir" && npm pack "$spec" --ignore-scripts --silent)" || ci_die "npm pack $spec failed"
	tgz="$tool_dir/$tgz"
	ci_require_file "$tgz"
	actual="$(node -e 'const c=require("crypto"),f=require("fs");process.stdout.write("sha512-"+c.createHash("sha512").update(f.readFileSync(process.argv[1])).digest("base64"))' "$tgz")"
	[[ "$actual" == "$expected" ]] || ci_die "$spec tarball integrity $actual differs from $lockfile ($expected)"
	mkdir -p "$dest"
	tar -xzf "$tgz" -C "$dest" --strip-components=1 || ci_die "extracting $tgz failed"
	ci_log "fetched $spec ($expected)"
}

cli_dir="$tool_dir/cli"
fetch_pinned_package "@tauri-apps/cli" "$cli_dir"
fetch_pinned_package "@tauri-apps/cli-linux-x64-gnu" "$cli_dir/node_modules/@tauri-apps/cli-linux-x64-gnu"
ci_log "tauri CLI: $(node "$cli_dir/tauri.js" --version)"

# --- 3. sign -------------------------------------------------------------------
for file in "${installers[@]}"; do
	ci_log "signing $file"
	node "$cli_dir/tauri.js" signer sign "$dist/$file" </dev/null >&2 ||
		ci_die "tauri signer sign $file failed"
	ci_require_file "$dist/$file.sig"
done

# --- 4. verify against the embedded public key -----------------------------------
for file in "${installers[@]}"; do
	node - "$public_key" "$dist/$file" "$dist/$file.sig" "$file" <<'EOF' || ci_die "$file.sig does not verify against $public_key - wrong key in TAURI_SIGNING_PRIVATE_KEY?"
const crypto = require("crypto");
const fs = require("fs");
const [publicKeyPath, filePath, sigPath, assetName] = process.argv.slice(2);
const decodeLines = (path) => Buffer.from(fs.readFileSync(path, "utf8").trim(), "base64").toString("utf8").split("\n");
const fail = (message) => { console.error(`verify: ${message}`); process.exit(1); };
const pub = Buffer.from(decodeLines(publicKeyPath)[1], "base64");
if (pub.length !== 42 || pub.subarray(0, 2).toString() !== "Ed") fail("public key is not a minisign Ed25519 key");
const key = crypto.createPublicKey({ key: Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), pub.subarray(10)]), format: "der", type: "spki" });
const lines = decodeLines(sigPath);
const sig = Buffer.from(lines[1] || "", "base64");
if (sig.length !== 74 || sig.subarray(0, 2).toString() !== "ED") fail("signature is not prehashed Ed25519 (ED)");
const keyId = (bytes) => Buffer.from(bytes).reverse().toString("hex").toUpperCase();
if (!sig.subarray(2, 10).equals(pub.subarray(2, 10))) fail(`signed with key id ${keyId(sig.subarray(2, 10))}, public key is ${keyId(pub.subarray(2, 10))}`);
const digest = crypto.createHash("blake2b512").update(fs.readFileSync(filePath)).digest();
if (!crypto.verify(null, digest, key, sig.subarray(10))) fail("file signature invalid");
const prefix = "trusted comment: ";
if (!(lines[2] || "").startsWith(prefix)) fail("no trusted comment");
const trusted = lines[2].slice(prefix.length);
if (!trusted.split(/\s+/).includes(`file:${assetName}`)) fail(`trusted comment '${trusted}' does not name file:${assetName}`);
if (!crypto.verify(null, Buffer.concat([sig.subarray(10), Buffer.from(trusted)]), key, Buffer.from(lines[3] || "", "base64"))) fail("global signature invalid");
EOF
	ci_log "verified $file.sig"
done

ci_log "signed ${#installers[@]} installer(s) for $version"
ls -l "$dist" >&2
