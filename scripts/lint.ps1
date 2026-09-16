#!/usr/bin/env pwsh
# Thin wrapper around `cargo xtask lint` (fmt --check, clippy -D warnings,
# cargo-deny licences, eslint, prettier --check, JS licence check). See
# CONTRIBUTING.md "Scripts".
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
cargo xtask lint
exit $LASTEXITCODE
