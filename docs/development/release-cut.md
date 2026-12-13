# Release cut runbook: 1.0.0

Audience: maintainers who stamp and publish `v1.0.0` through the normal release pipeline. The same sequence applies to later releases, minus the `Release-As` footer.

Releases are tag-only: CI stamps the version into the job workspace and creates `v<version>` on the merge commit. Nothing is committed back and nobody pushes a tag by hand. Background: [CONTRIBUTING](../../CONTRIBUTING.md) (Releases), [updater and signing](../../packaging/updater/README.md), [Windows packaging](../../packaging/windows/README.md).

## Before you start

All of these must hold before the cutting merge:

- All release work is merged and the final verification is green
- User docs are final ([user docs](../user/README.md)) and the `main` pipeline passes
- The signing variables exist (see [Signing variables](#signing-variables))
- The live checks are done or consciously accepted (see [Live checks](#live-checks-before-the-cut))
- You have a go decision from the release owner

## Rehearse

Rehearse without publishing. Neither of these touches GitLab:

```bash
scripts/ci/tests/release-version.sh
```

```bash
cargo xtask version next
```

`version next` prints the version the next merge would release, or `<current> (no release)` and exits 3 when nothing is release-worthy. On a branch carrying the `Release-As` commit it must print `1.0.0`.

For a full dry run of the pipeline, merge a throwaway change on a scratch GitLab project that mirrors the repository, with its own `release-signing` variables.

## Cut the release

1. On a branch from a clean, up-to-date `main`, make the last change. Add the footer to the body of one commit:

   ```text
   chore(release): prepare 1.0.0

   Release-As: 1.0.0
   ```

   The value must be a plain `X.Y.Z` strictly above the latest tag (`v0.5.0`). `commits:conventional` rejects a malformed footer and `version next` ignores one that is not above the tag. If a `feat` or `!` commit already landed, the footer still wins over the table.
2. Open the merge request. The title is linted as a Conventional Commit, and merges keep every commit (no squash), so each subject becomes release-note text.
3. Confirm `version:check` and `scan:secrets` pass on the MR (see [First secret scan](#first-secret-scan)).
4. Merge. The `release:plan` job on `main` selects the release child pipeline.

## Watch the release pipeline

The child pipeline in [`release-pipeline.yml`](../../.gitlab/ci/release-pipeline.yml) runs under a `release` resource group:

| Job | What to check |
|---|---|
| `release:version` | Log prints `RELEASE_VERSION=1.0.0`. A skip means the commit is already in a tag or the version is not above the highest `v*` tag |
| `build:windows` | Slowest job (timeout 45 minutes) |
| `build:linux` | deb, rpm and AppImage packages (`build-packages.sh`) |
| `release:sbom` | CycloneDX archives for both OS targets |
| `release:sign` | rpm GPG signature, then a minisign `.sig` for every artifact and SBOM archive. Not retried on failure |
| `release:manifest` | `latest.json` with the generated summary |
| `release:publish` | Release guard, checksums, upload to the package registry |
| `release:create` | Creates tag `v1.0.0` on the merge commit and the release page; fails loudly if the release exists |

## Check the result

1. Tag `v1.0.0` exists and points at the merge commit.
2. The release page lists the installers, `latest.json`, SBOM archives, PawnIO source archives, `.sha256` files and `.sig` files.
3. Verify each downloaded asset against the committed public key:

   ```powershell
   cargo xtask verify-signature <file> --public-key packaging/updater/updater.pub
   ```

   This includes an SBOM archive, which confirms its `.sig` verifies.
4. Install `v0.5.0`, open Updates and confirm it offers 1.0.0 with the generated summary, then let it install. Record the result in the Results table of [Windows packaging](../../packaging/windows/README.md) and repeat on Linux through the privileged update helper.
5. Run the Defender submission for the published setup installer (see [Windows installers](#windows-installers)).

## If the pipeline fails

Roll forward. Never republish different bytes under `1.0.0`.

- A failure before `release:create`: retry the failed job. `release:publish` skips uploads when the registry already holds identical bytes and fails otherwise.
- `release:sign` does not retry automatically; check the log before retrying it.
- A bad release: fix with a `fix:` commit on `main`, which releases `1.0.1`. Do not delete or move the tag.

## After the release

1. The declared version in `Cargo.toml` stays `0.5.0` by design. So local builds report 1.0.0, resync it in a `chore:` commit (no release is planned for `chore`):

   ```powershell
   cargo xtask version write 1.0.0
   cargo xtask version check
   ```

   This edits the workspace `Cargo.toml`, `crates/uplink-ebpf/Cargo.toml`, `Cargo.lock` and `crates/uplink-ebpf/Cargo.lock`.
2. In GitLab, delete the legacy `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` variables once the new ones signed a green release, then drop the legacy fallbacks in `xtask/src/sign_artifacts.rs`, `scripts/ci/release-sign.sh`, `scripts/ci/lib.sh` and `scripts/ci/check-gitlab-ci.py` in a follow-up commit.
3. Clear build disks: `target/` and the `arcane-uplink-linux-target` docker volume.

## Signing variables

`release:sign` reads these two GitLab CI variables, each Protected, masked and hidden, with environment scope `release-signing`:

| Variable | Value |
|---|---|
| `UPDATER_SIGNING_KEY` | contents of the minisign `updater.key` |
| `UPDATER_SIGNING_KEY_PASSWORD` | its password |

The old names `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` are still read as a fallback. The rpm signature additionally needs `RPM_GPG_PRIVATE_KEY` and `RPM_GPG_PASSPHRASE`. Full setup and the platform audit table are in [updater and signing](../../packaging/updater/README.md).

## Windows installers

Windows builds are unsigned (decision re-affirmed for 1.0). Users see SmartScreen's "unknown publisher" prompt; the integrity check is the published SHA-256 and the minisign `.sig`. After publishing, submit the setup installer to the [Microsoft Defender file-submission portal](https://www.microsoft.com/en-us/wdsi/filesubmission) and record the outcome in the Defender table under Known follow-ups in [Windows packaging](../../packaging/windows/README.md). Scan the candidate first with `MpCmdRun.exe -Scan -ScanType 3 -File <setup.exe>`.

## First secret scan

The `scan:secrets` baseline in `scripts/ci/gitleaks-baseline.json` starts empty. If the first MR run reports findings, review each one. For true leaks, rotate the secret. For false positives, regenerate the baseline (needs docker) and commit it:

```bash
sh scripts/ci/scan-secrets.sh --baseline
```

## Live checks before the cut

These need hardware, an elevated console or a clean VM and cannot run in CI.

| Check | Where and what passes |
|---|---|
| Rounded corners and glass backdrop | Machine with a real GPU (the VM's basic render driver only offers an opaque surface). Enable rounded corners with `renderer: gpu`: the corners are see-through, the Mica/Acrylic backdrop is correct in the corners (skip the backdrop while rounded if it shows), and 150% DPI and snapped state look right. Record whether `DWMWCP_DONOTROUND` is still needed |
| Linux process I/O | On Linux run `cargo test -p uplink-collectors --lib resources::linux`. Under the packaged systemd unit (docker or a host) run `dd` of 100 MB: the process I/O rate shows within one tick |
| Disk-scan measurements | Idle machine, no concurrent cargo/rustc. Run `Measure-DiskScan.ps1` for the walker rows, then `-Source Mft -Volume C` from an elevated console for the MFT rows (time, reader peak, parity). On Linux run `measure-disk-scan.sh`, warm and `--cold` as root. Replace the NOT MEASURED rows in [budget verification](../performance/budget-verification.md). See [perf scripts](../../scripts/perf/README.md#measure-the-disk-scanner) |
| NTFS MFT fixtures and live parity | Elevated console: run `scripts/fixtures/New-NtfsMftFixtures.ps1` to capture `tests/fixtures/mft/`, then `cargo test -p uplink-osops --test ntfs_mft` so `captured_fixtures_match_the_walker` runs against them. Run `diskscan_bench --source mft --volume C --parity`: parity with the walker holds |
| Demo-data screenshots | Run `Capture-DocScreenshots.ps1 -Demo -Only settings-appearance,settings-time` and check the images visually. The demo agent is `uplink-agent console --demo --data-dir <dir> --endpoint <pipe>` built with `--features demo-data`; adjust `DemoAgent` in the script if the flag, feature or exe path differs. Re-derive the remaining pixel clicks against demo data (alerts rule editor, event detail, network map, degraded shots, the `settings-time` scroll) and add the Storage and other new-tab shots. Check the image reference in [settings](../user/settings.md) |
| Upgrade from published releases | Candidate `dist/` from CI required. Linux: `FROM_RELEASE="v0.1.0 v0.5.0" packaging/linux/cross-version-upgrade.sh release` on a Docker host with privileged containers ([Linux packaging](../../packaging/linux/README.md)). Windows: on a clean VM run `Test-UpgradeFromRelease.ps1` for v0.1.0 and v0.5.0, with and without `-AsUpdate`. Run the in-app update leg from 0.5.0 on Windows, including how the running 0.5.0 UI behaves against the upgraded agent, and the same on Linux via the privileged update helper. Fill the Results table in [Windows packaging](../../packaging/windows/README.md#upgrade-from-published-releases) |
| Defender scan of the candidate installer | On a live Windows host scan the 1.0 candidate installer and replace the `pending` row in the Defender table under Known follow-ups in [Windows packaging](../../packaging/windows/README.md#known-follow-ups) |
| User-guide leftovers | Add the remaining images for Alerts, Events, Widgets and Settings and the Storage content. Refresh the 0.x section of [updates](../user/updates.md) once the upgrade results exist |
| First-release supply-chain checks | `cargo-cyclonedx` writes the SBOMs with the expected naming and location, and the SBOM archive `.sig` verifies (see [Check the result](#check-the-result)). Triage of the first secret scan is under [First secret scan](#first-secret-scan) |
