# Live container matrix for the installs pillar's Linux backends.
# See scripts/test-installs-linux.sh for the full explanation; this is the
# native PowerShell equivalent (both call the same `docker run` commands, so
# either can be used from Windows - see CONTRIBUTING.md "Scripts").
#
# Usage: scripts/test-installs-linux.ps1 [distro ...]
#   No arguments runs the full matrix. Distro names: debian ubuntu fedora
#   arch opensuse.
param(
    [string[]]$Distros = @()
)
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")

$repoRoot = (Get-Location).Path
$targetVolume = "uplink-installs-linux-target"
docker volume create $targetVolume | Out-Null

$images = @{
    debian   = "debian:12"
    ubuntu   = "ubuntu:24.04"
    fedora   = "fedora:latest"
    arch     = "archlinux:latest"
    opensuse = "opensuse/tumbleweed"
}
$bootstrap = @{
    debian   = "apt-get update -y && apt-get install -y --no-install-recommends ca-certificates curl build-essential"
    ubuntu   = "apt-get update -y && apt-get install -y --no-install-recommends ca-certificates curl build-essential"
    fedora   = "dnf install -y gcc make curl findutils"
    arch     = "pacman -Sy --noconfirm curl base-devel"
    opensuse = "zypper --non-interactive install curl gcc make tar gzip findutils"
}

$rustupInstall = 'curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none && . "$HOME/.cargo/env"'
$testCmd = 'cd /workspace && cargo test --locked -p uplink-collectors --features rusqlite && UPLINK_LIVE_INSTALL_TEST=1 cargo test --locked -p uplink-collectors --features rusqlite -- --ignored --test-threads=1'

function Invoke-Distro([string]$Name, [string]$Image, [string]$Bootstrap) {
    Write-Host "=== $Name ($Image) ==="
    $script = "set -euo pipefail; $Bootstrap; $rustupInstall; $testCmd"
    docker run --rm `
        -v "${repoRoot}:/workspace" `
        -v "${targetVolume}:/cargo-target" `
        -e CARGO_TARGET_DIR=/cargo-target `
        -e CARGO_INCREMENTAL=0 `
        -w /workspace `
        $Image `
        bash -lc $script
    if ($LASTEXITCODE -ne 0) { throw "$Name ($Image) failed" }
}

if ($Distros.Count -eq 0) {
    $Distros = @("debian", "ubuntu", "fedora", "arch", "opensuse")
}

foreach ($name in $Distros) {
    if (-not $images.ContainsKey($name)) {
        throw "unknown distro '$name' (expected one of: debian ubuntu fedora arch opensuse)"
    }
    Invoke-Distro -Name $name -Image $images[$name] -Bootstrap $bootstrap[$name]
}

Write-Host "All requested distros passed."
