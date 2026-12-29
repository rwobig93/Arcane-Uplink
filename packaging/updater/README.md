# Updater signing

Every release installer is signed with a minisign keypair so the agent can
verify a downloaded update before installing it. This is entirely separate
from Windows code signing (Authenticode) - see
`packaging/windows/README.md` "Unsigned builds" for that decision. Minisign
signing does **not** remove the SmartScreen "unknown publisher" warning

## Algorithm

Ed25519, prehashed (BLAKE2b-512 over the file, then Ed25519 over the hash -
minisign's `RU` signature prefix, produced by `cargo xtask sign-artifacts`). The key
id is `6C71D6EBF0FF83D3` - it appears in the public key file's comment and in
every signature's trusted comment, so a signature can be matched to the
correct key without parsing the raw bytes

## Generating a key

Generate once, on a trusted machine, outside the repo (never inside a repo
checkout, so it can never be accidentally committed):

```bash
npx @tauri-apps/cli signer generate -w "$HOME/.arcane-uplink/updater.key"
```

The repository no longer contains any Node tooling or Tauri code. The Tauri
CLI is only a one-off key generator here: the key format it writes (a
base64-wrapped, password-encrypted minisign key) is what `cargo xtask
sign-artifacts` reads, and the old `TAURI_SIGNING_*` variable names are
legacy fallbacks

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
| `UPDATER_SIGNING_KEY` | contents of `updater.key` |
| `UPDATER_SIGNING_KEY_PASSWORD` | the password chosen above |

The variables were named `TAURI_SIGNING_PRIVATE_KEY` and
`TAURI_SIGNING_PRIVATE_KEY_PASSWORD` before; `release-sign.sh` still falls
back to them (so does `xtask`). Create the two new variables (Protected, masked and hidden,
scope `release-signing`), run one release, then delete the old two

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
`crates/uplink-agent/src/updates/verify.rs`) and verifies
every downloaded update against it using the `minisign-verify` crate, which
supports minisign's prehashed signature format

## How CI signs a release

The release child pipeline (`.gitlab/ci/release-pipeline.yml`) signs in one
dedicated job, so the key never reaches a job that builds or runs repo code:

1. `build:windows` / `build:linux` build the installers, the Flatpak bundle
   and the standalone agent tarball into a flat `dist/` (asset names: `ci_release_signed` in
   `scripts/ci/lib.sh`) and write the `.sha256` files. They are always
   **unsigned** - they run `build.rs` and cargo-packager, the Windows one on
   the persistent shell host MR jobs share
2. `build:xtask` compiles the `xtask` binary the signing job runs. It does
   not use the registry-built CI image or any cache: a fresh clone, a
   digest-pinned upstream `rust:<channel>-slim-trixie` image, a `CARGO_HOME`
   inside the clone and `cargo build --release --locked -p xtask` (crates
   checked against `Cargo.lock`). It publishes the binary plus its sha256 as
   the dotenv variable `XTASK_SHA256`
3. `release:sign` is the only job with
   `environment: { name: release-signing, action: prepare }`, so it is the
   only job GitLab hands the two variables to (`prepare` records no
   deployment). It runs on the `general` runner in a fresh container from a
   digest-pinned `debian:trixie-slim` image without a cache and never compiles
   repo code. GitLab unpacks the build artifacts over the job's checkout and
   they can replace any file in it, so nothing in that directory is run. The
   job's script is written out in the pipeline file and:
   - keeps the keys out of the environment of every command before signing
   - installs `git` and `ca-certificates` from the signed Debian archive and
     fetches a second checkout of `$CI_COMMIT_SHA` from GitLab with the job
     token, outside the artifact directory
   - copies only the expected files (`ci_release_signed`, each with its
     `.sha256`) and the `xtask` binary into it, and refuses links, missing
     files and a `.sig` from a build job
   - compares the copied `xtask` with `XTASK_SHA256`
   - signs in the second checkout, the rpm GPG signature first
   - replaces `dist/` with the files it signed, so nothing else the build
     jobs left there is passed on

   `scripts/ci/release-sign.sh`, run from the second checkout:
   - refuses to run `XTASK_BIN` unless its sha256 equals `XTASK_SHA256`, and
     in CI refuses to fall back to `cargo xtask`
   - fails if either variable is missing, if a `.sha256` does not match, or
     if a build job already left a `.sig`
   - runs `xtask sign-artifacts` once over the installers and the agent
     tarball (in-process minisign signing, no Node and no Tauri CLI)
   - verifies every `.sig` against `packaging/updater/updater.pub` (key id,
     prehashed Ed25519, `file:<asset name>` in the trusted comment), so a
     wrong key in the variables fails the release instead of shipping
     updates no client accepts
4. `release:manifest` runs `cargo xtask updater-manifest --version <V> --dir
   <dir> --base-url <url> --out latest.json` on the signed `dist/` and
   `release:publish` / `release:create` publish it with every `.sig`. It runs
   twice: `dist/latest.json` carries GitLab download URLs (polled by older
   clients, the fallback source for newer ones) and `dist/github/latest.json`
   carries `https://github.com/rwobig93/Arcane-Uplink/releases/download/v<V>/<file>`
   URLs and the GitHub release page link; both are produced on every release
   `latest.json`'s `notes` (shown as plain text in the app's Updates view)
   and the release page notes are generated by git-cliff from the Conventional
   Commits since the previous `v*` tag (`cargo xtask version notes`, config
   `cliff.toml`), so commit descriptions should be written for someone using
   the app: the page gets the full sections followed by Install and Verify
   blocks, `latest.json` a short plain-text summary (`--summary`: up to five
   changes, else counts per group, plus the release page link). Both jobs clone with full history and tags (`GIT_DEPTH: "0"`)
   for that range

`python scripts/ci/check-gitlab-ci.py` fails if any other job references
`UPDATER_SIGNING_KEY` (or the legacy `TAURI_SIGNING_PRIVATE_KEY`) or declares the `release-signing` environment, if
`release:sign` stops depending on `build:xtask`'s verified binary, skips one
of the inline steps above or names a script outside the second checkout, if
`release:github` loses its `release-github` environment, if
`build:xtask` gains a cache, a non-upstream or unpinned image or drops
`--locked`, if any release job uses a cache, or if an image or service other
than the registry-built CI image is not pinned by digest.
`release:version` fails if the key is visible to it (scope still `*`)

`cargo xtask sign-artifacts <dir>` is the same command CI runs and also works
for local signing (set `UPDATER_SIGNING_KEY` and optionally
`UPDATER_SIGNING_KEY_PASSWORD`; the legacy `TAURI_*` names are still read): it refuses to run if the key is unset
or empty, if no release artifact is found, or if a signing call leaves no
`.sig`. `cargo xtask verify-signature <file> [--public-key <path>]` checks a
result. Set `UPDATER_PUBLIC_KEY` to a throwaway public key for dry runs of
`release-sign.sh`

Signing and manifest generation are entirely `xtask` (`sign_artifacts.rs`,
`minisign_sign.rs`, `updater_manifest.rs`); there is no updater plugin and no
bundler-generated updater artifact

rpm packages carry both signatures: the detached `.sig` from this updater key,
which the in-app updater verifies, and an embedded rpm GPG signature from the
release GPG key, which `rpm -K` and `dnf install --setopt=localpkg_gpgcheck=1`
check. The release notes show how to import and verify that key (see
`packaging/linux/README.md`, "Verifying the rpm")

### What the key isolation protects, and what it does not

Scoping the key to `release-signing` keeps it out of every job log and every
other job. It does not stop code that runs inside `release:sign` from reading
it, so the isolation is only as strong as the inputs of that job:

- **The signer binary** comes from `build:xtask`, which shares nothing with
  MR pipelines: no CI image built by an MR, no cache, no leftover build
  directory. Its inputs are the `main` commit, the digest-pinned upstream
  image and the crates `Cargo.lock` pins
- **The CI image** (`ui-build`) is pushed by hand with
  `scripts/publish-ui-build-image`; no pipeline builds or pushes an image,
  and every job pulls it by tag and digest. A modified MR job still holds a
  job token that can push to the project registry, so the container registry
  protection rule on `ui-build` (see "One-time GitLab setup") is what keeps
  the pinned repository writable by Maintainers only
- **The artifacts it signs** come from the build jobs. A compromised build
  host still gets a tampered installer signed. The Windows shell runner is
  the weakest point: MR jobs run there as LocalSystem and can change
  anything on the host, including the Rust toolchain and the cargo registry
  cache. `Build-Windows.ps1` verifies the NSIS toolset file by file
  (`scripts/ci/nsis-3.13.sha256`) before and after packaging, which closes
  the cheapest persistent vector, but only a release-only runner closes the
  rest
- **Job variables** can come from the build jobs too. GitLab accepts a dotenv
  report from a runner even when the job does not declare one, and passes its
  variables to every job that takes that job's artifacts. A build host under an
  attacker's control could use this to set variables such as `BASH_ENV` or
  `XTASK_SHA256` in `release:sign` and run code next to the keys. No check
  inside the job can rule that out. Release-only runners remove the MR jobs'
  path to it

## Verifying a download by hand

Every installer, the Flatpak bundle and the agent tarball
(`arcane-uplink-agent-<V>-linux-x86_64.tar.gz`, whose `install.sh` runs as
root) has a `.sha256` and a `.sig`. The `.sig` and `updater.pub` are
base64-wrapped minisign files, so decode them first:

```bash
sha256sum -c <file>.sha256
base64 -d updater.pub > updater.minisign.pub
base64 -d <file>.sig > <file>.minisig
minisign -Vm <file> -x <file>.minisig -p updater.minisign.pub
```

The trusted comment printed on success names the file it was made for
(`file:<asset name>`); it must match the file you downloaded

## One-time GitLab setup

1. **Scope the signing variables (done)** - Both `UPDATER_SIGNING_KEY`
   and `UPDATER_SIGNING_KEY_PASSWORD` (and the legacy pair until deleted) have **Environment scope**
   `release-signing`, so the key reaches only the `release:sign` job. This
   prevents every `main` job (lint, tests, builds, glab) from receiving the
   key. After a future key rotation, repeat: Settings -> CI/CD -> Variables,
   edit both variables and set **Environment scope** to `release-signing`. The
   environment itself is created by the first `release:sign` run; the scope
   can be typed in before it exists
2. **Protect the CI image repository** - Settings -> Packages and
   registries -> Container registry -> Protected container repositories ->
   Add protection rule: repository path pattern
   `applications/arcane-uplink/ui-build`, minimum access level for push
   **Maintainer**. Only a Maintainer can then push the image, which is
   done by hand (`docs/development/building.md`)
3. **Order queued releases (optional)** - The trigger job's
   `resource_group: release` starts in `unordered` mode, so merges landing
   close together might release newest first. However, `release:version`
   already skips a pipeline whose commit is already in a `v*` tag or whose
   next version is not above the highest `v*` tag, so the worst case is a
   SKIPPED release, never a wrong `latest.json`. Not needed while
   merges to `main` are spaced apart. When
   desired, after a release pipeline has created the group, to run
   releases in merge order, run once with a personal or project access token
   with `api` scope:

   ```bash
   curl --request PUT --header "PRIVATE-TOKEN: <token>" \
     --data "process_mode=oldest_first" \
     "https://gitlab.wobig.tech/api/v4/projects/104/resource_groups/release"
   ```

   Check with `GET .../resource_groups/release` (`"process_mode": "oldest_first"`)
4. **Recommended - release-only runners** - `general` is an unprivileged
   Docker runner, so an MR job cannot reach the host, but `build:windows`
   shares the `windows` shell runner with MR jobs (see "What the key
   isolation protects"). To close that, register a second Windows runner
   that is **Protected** (takes jobs from protected branches only) with its
   own tag, point the release pipeline's `build:windows` at that tag, and
   keep the existing runner for MR jobs. The same applies to `general` if
   it is ever made privileged again

5. **Generic package duplicates (audit)** - Settings -> Packages and
   registries -> Package registry -> Duplicate packages -> Generic: "Allow
   duplicates" must be **off** ("do not allow duplicates"). `release:publish`
   compares every file with the registry before its first upload, whether or
   not the tag exists: identical files are skipped, a different one stops the
   job and only missing ones are uploaded. A half-finished upload can
   therefore be retried, and a rejected duplicate can never mask a different
   build. It also stops when tag `v<V>` exists at another commit.
   `release:create` exits 0 on a retry when the release exists with the same
   asset links and fails when they differ
6. **GitHub release token** - CI/CD variable `WT_GITHUB_MIRROR_TOKEN`:
   Masked, Protected, **Environment scope** `release-github`, holding a GitHub
   token with Contents read and write on `rwobig93/Arcane-Uplink`. Only
   `release:github` declares that environment and uses the token
   (checker-enforced): it pushes tag `v<V>` and publishes the GitHub
   release (`scripts/ci/release-github.sh`). Protected means only
   default-branch pipelines receive it. With the scope `*` the release still
   works, but every `main` job receives the token and `release:sign` prints a
   warning. Narrow it only once the `release-github` environment is in the
   pipeline on `main`, otherwise `release:github` loses the token. The scope can
   be typed in before the environment exists. After rotating the token, update the
   variable before the next release; an expired token fails `release:github`
   and with it the release pipeline. Releases published before this job
   existed have no GitHub release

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

## CI platform settings audit

Settings the YAML cannot enforce. Check each with the command; `<id>` is the
GitLab project id. Status is what was last confirmed by a human.

| Setting | Verify | Expected | Status |
|---|---|---|---|
| `main` protected, push/merge Maintainers, no force push | `glab api projects/<id>/protected_branches` | `main`, `allow_force_push: false` | confirm |
| `v*` tags protected | `glab api projects/<id>/protected_tags` | pattern `v*`, create Maintainers | confirm |
| Merge method fast-forward | `glab api projects/<id>` (`merge_method`) | `ff` | confirm |
| `UPDATER_SIGNING_KEY`, `_PASSWORD`, `RPM_GPG_*` flags | `glab api projects/<id>/variables` | `protected: true`, `masked`/`hidden: true`, `environment_scope: release-signing` | confirm |
| `WT_GITHUB_MIRROR_TOKEN` scope | same | `protected: true`, `masked: true`, `environment_scope: release-github` | pending |
| Legacy `TAURI_SIGNING_PRIVATE_KEY*` removed after one green release | same | absent | pending |
| Nightly advisory schedule (`advisories:schedule`) | `glab api projects/<id>/pipeline_schedules` | active cron on `main`, owner a Maintainer | confirm |
| Runner tags | `glab api projects/<id>/runners` | `general` (Docker, not privileged), `windows` | confirm |
| Registry protection for `ui-build` | `glab api projects/<id>/registry/protection/repository/rules` | push level Maintainer | confirm |
| Job token allowlist | `glab api projects/<id>/job_token_scope` | only needed projects | confirm |

Protected environments are Premium-only on this instance; the signing variables
and the GitHub token rely on Protected + their environment scope instead.
