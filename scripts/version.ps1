#!/usr/bin/env pwsh
# Thin wrapper around `cargo xtask version`. See CONTRIBUTING.md "Scripts".
# Usage: scripts/version.ps1 <current|next|write <X.Y.Z>|check|lint <range> [--title "<subject>"]>
# `next` honours a `Release-As: X.Y.Z` commit footer; `lint` rejects a malformed one.
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
cargo xtask version @args
exit $LASTEXITCODE
