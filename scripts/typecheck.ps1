#!/usr/bin/env pwsh
# Thin wrapper around `cargo xtask typecheck` (pnpm --dir ui typecheck).
# See CONTRIBUTING.md "Scripts".
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
cargo xtask typecheck
exit $LASTEXITCODE
