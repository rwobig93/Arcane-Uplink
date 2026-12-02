#!/usr/bin/env pwsh
# Thin wrapper around `cargo xtask dev` (cargo run -p uplink-app).
# See CONTRIBUTING.md "Scripts".
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
cargo xtask dev
exit $LASTEXITCODE
