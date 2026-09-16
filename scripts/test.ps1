#!/usr/bin/env pwsh
# Thin wrapper around `cargo xtask test`. See CONTRIBUTING.md "Scripts".
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
cargo xtask test
exit $LASTEXITCODE
