#!/usr/bin/env pwsh
# Thin wrapper around `cargo xtask verify` (every repository check in order,
# one PASS/FAIL/SKIPPED summary). Arguments pass through: --quick (default),
# --full, --only a,b, --skip a,b, --allow-skip. See CONTRIBUTING.md "Checks".
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
cargo xtask verify @args
exit $LASTEXITCODE
