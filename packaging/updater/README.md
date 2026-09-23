# Updater signing (item 11-6)

Every release installer is signed with a minisign keypair so the agent can
verify a downloaded update before installing it. This is entirely separate
from Windows code signing (Authenticode) - see
`packaging/windows/README.md` "Unsigned builds" for that decision. Minisign
signing does **not** remove the SmartScreen "unknown publisher" warning

## Algorithm

Ed25519, prehashed (BLAKE2b-512 over the file, then Ed25519 over the hash -
minisign's `RU` signature prefix, produced by `tauri signer sign`). The key
id is `6C71D6EBF0FF83D3` - it appears in the public key file's comment and in
every signature's trusted comment, so a signature can be matched to the
correct key without parsing the raw bytes

## Generating a key

Generate once, on a trusted machine, outside the repo (never inside a repo
checkout, so it can never be accidentally committed):

```
pnpm --dir ui exec tauri signer generate -w "$HOME/.arcane-uplink/updater.key"
```

This prompts for a password interactively. For a non-interactive generate
(e.g. scripting a rotation), pass `--ci -p <password>` instead

Two files are produced:

- `updater.key` - the private key. Single-line base64 (~348 chars) wrapping
  `untrusted comment: rsign encrypted secret key` plus the scrypt-encrypted
  secret. Useless without the password. **Never commit this file** - the
  root `.gitignore` blocks `*.key` and `packaging/updater/*.key` as a guard,
  but the real protection is generating it outside the repo in the first
  place
- `updater.key.pub` - the public key. Single-line base64 (~152 chars)
  wrapping `untrusted comment: minisign public key: <key id>` plus
  `Ed<key id><32-byte key>`. Commit this one, as
  `packaging/updater/updater.pub`

### Password

16+ characters from `A-Z a-z 0-9 _ : @ - + . ~ = /` only, no spaces - that
character set is what lets GitLab's variable masking match it reliably in
job logs

## Storing the key in CI

GitLab -> Settings -> CI/CD -> Variables. Add both, each **Protected** and
**"Masked and hidden"**, type **Variable** (not File), environment scope
**`release-signing`** (never `*`):

| Variable | Value |
|---|---|
| `TAURI_SIGNING_PRIVATE_KEY` | contents of `updater.key` |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | the password chosen above |

Protected restricts the variables to protected branches/tags (`main` must be
protected); masked+hidden keeps the value out of job logs and out of the
variables UI after saving. The environment scope is what keeps the key away
from every job except `release:sign` - see "How CI signs a release"

## Backup

Back up `updater.key` and its password together, offline, in a password
manager - not in the repo, not in an unencrypted file share. Losing either
one is unrecoverable: every client that already trusts the old public key
can never be pushed a new signed update again, and would need a manual
reinstall carrying the new public key baked in

## Public key location

`packaging/updater/updater.pub` is the only artifact this key pair puts in
the repo. The agent embeds it at compile time via `include_str!` (see
`crates/uplink-agent/src/updates/verify.rs`, items 12-3/12-4) and verifies
every downloaded update against it using the `minisign-verify` crate, which
supports minisign's prehashed signature format

## How CI signs a release

The release child pipeline (`.gitlab/ci/release-pipeline.yml`) signs in one
dedicated job, so the key never reaches a job that builds or runs repo code:

1. `build:windows` / `build:linux` build the installers into a flat `dist/`
   (asset names: `temp/todo/11-9-contracts.md` "Release asset names") and
   write the `.sha256` files. They are always **unsigned** - they run
   `build.rs` and npm lifecycle scripts, the Windows one on the persistent
   shell host MR jobs share
2. `release:sign` is the only job with
   `environment: { name: release-signing, action: prepare }`, so it is the
   only job GitLab hands the two variables to (`prepare` records no
   deployment). It runs on the `general` runner in a fresh container from a
   digest-pinned `node` image, with a fresh clone and no cache, and runs
   `scripts/ci/release-sign.sh`, which:
   - fails if either variable is missing, if a `.sha256` does not match, or
     if a build job already left a `.sig`
   - fetches `@tauri-apps/cli` `TAURI_CLI_VERSION` (must equal
     `ui/pnpm-lock.yaml`) with `npm pack`, refuses tarballs whose sha512
     differs from the lockfile and extracts them without installing - no
     cargo, no `pnpm install`, no lifecycle script
   - runs `tauri signer sign <file>` once per installer
   - verifies every `.sig` against `packaging/updater/updater.pub` (key id,
     prehashed Ed25519, `file:<asset name>` in the trusted comment), so a
     wrong key in the variables fails the release instead of shipping
     updates no client accepts
3. `release:manifest` runs `cargo xtask updater-manifest --version <V> --dir
   <dir> --base-url <url> --out latest.json` on the signed `dist/` and
   `release:publish` / `release:create` publish it

`python scripts/ci/check-gitlab-ci.py` fails if any other job references
`TAURI_SIGNING_PRIVATE_KEY` or declares the `release-signing` environment,
and `release:version` fails if the key is visible to it (scope still `*`)

`cargo xtask sign-artifacts <dir>` stays for local signing only (it runs
`pnpm --dir ui exec tauri signer sign` from the repo checkout, so CI no
longer uses it): it refuses to run if `TAURI_SIGNING_PRIVATE_KEY` is unset or
empty, if no installer is found, or if a signing call leaves no `.sig`

No `tauri-plugin-updater` dependency and no `createUpdaterArtifacts` bundler
step are used - signing and manifest generation drive the `tauri signer` CLI
and `xtask` directly

Residual risk: `release:sign` signs whatever the build jobs produced, so a
compromised build host can still get a tampered installer signed. Scoping
the key stops it from being stolen, not from being used on bad input

## One-time GitLab setup

1. **Scope the signing variables (done)** - Both `TAURI_SIGNING_PRIVATE_KEY`
   and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` have **Environment scope**
   `release-signing`, so the key reaches only the `release:sign` job. This
   prevents every `main` job (lint, tests, builds, glab) from receiving the
   key. After a future key rotation, repeat: Settings -> CI/CD -> Variables,
   edit both variables and set **Environment scope** to `release-signing`. The
   environment itself is created by the first `release:sign` run; the scope
   can be typed in before it exists
2. **Order queued releases (optional, not yet needed)** - The trigger job's
   `resource_group: release` starts in `unordered` mode, so merges landing
   close together might release newest first. However, `release:version`
   already skips a pipeline whose commit is already in a `v*` tag or whose
   next version is not above the highest `v*` tag, so the worst case is a
   SKIPPED release, never a wrong `latest.json`. Not needed for the first
   release, and not needed while merges to `main` are spaced apart. When
   desired, after the first release pipeline has created the group, to run
   releases in merge order, run once with a personal or project access token
   with `api` scope:

   ```
   curl --request PUT --header "PRIVATE-TOKEN: <token>" \
     --data "process_mode=oldest_first" \
     "https://gitlab.wobig.tech/api/v4/projects/104/resource_groups/release"
   ```

   Check with `GET .../resource_groups/release` (`"process_mode": "oldest_first"`)
3. **Optional - keep MR jobs off the signing runner** - `release:sign` runs
   on `general`, the same privileged docker runner that runs untrusted MR
   jobs (dind suites). Each job gets a fresh container and a fresh clone, but
   a privileged MR job can reach the host. To close that, register a
   separate runner (or set the `general` runner to **Protected** so it only
   takes jobs from protected branches) and give `release:sign` its tag. The
   trade-off with only two runners: a protected `general` runner stops every
   Linux MR job (checks, suites, builds) until a second, unprotected runner
   takes over their `general` tag

## How the agent verifies

`crates/uplink-agent/src/updates/verify.rs`'s `UpdateVerifier` decodes
`packaging/updater/updater.pub` (embedded via `include_str!`), then for each
candidate update checks, in order: the signature decodes as a valid
prehashed minisign signature, its trusted comment's `file:<name>` matches
the expected asset name, the downloaded bytes' sha256 matches the manifest's
`sha256`, and the signature verifies against the embedded public key. Any
failure refuses the update outright - a checksum match alone is never
sufficient without a valid signature

## Rotation

If the private key or its password is ever compromised or lost:

1. Generate a new keypair (see "Generating a key" above)
2. Ship one release still signed with the **old** key, but whose agent
   binary embeds **both** the old and the new public key (a short-lived
   dual-trust build - extend `UpdateVerifier`/`EMBEDDED_PUBLIC_KEY` to accept
   either key during this transition release only)
3. Once that dual-trust release is out and given time to reach installed
   clients, replace the two GitLab CI/CD variables with the new key's
   contents and password, and replace `packaging/updater/updater.pub` with
   the new public key
4. Ship the next release signed with the new key. Clients still on the
   dual-trust build accept it; clients that somehow skipped straight to the
   new-key-only build would not have been able to verify the previous
   release either, so this ordering is the only safe one
5. After enough time that no client is expected to still be on a
   pre-dual-trust build, drop the old public key from the embedded trust set
   in a later release

Losing the private key with no working dual-trust window (e.g. it was never
backed up) means step 2 is not possible - every already-installed client is
stuck on manual reinstall to pick up a new key. This is the scenario the
"Backup" section above exists to prevent
