#!/usr/bin/env pwsh
# Thin wrapper around `cargo xtask build`. See CONTRIBUTING.md "Scripts".
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
cargo xtask build
exit $LASTEXITCODE
