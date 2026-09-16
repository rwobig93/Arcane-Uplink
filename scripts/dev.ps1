#!/usr/bin/env pwsh
# Thin wrapper around `cargo xtask dev` (pnpm --dir ui tauri dev).
# See CONTRIBUTING.md "Scripts".
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
cargo xtask dev
exit $LASTEXITCODE
