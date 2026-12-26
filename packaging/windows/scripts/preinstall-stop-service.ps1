# UPLINK_HOOK_PREINSTALL: restricts the install directory, then stops the
# agent so its files can be replaced. The installer runs it from its own
# temporary folder, never from the install directory, whose content cannot be
# trusted yet.
#
# Exit codes: 0 ready to copy, 4 the install directory is not safe to use
# (nothing was stopped or changed), 5 the agent is still running.
#
# Installers up to 1.4.0 run the installed copy without parameters when they
# are used to go back to an older version, so $InstallDir must stay optional.

param(
    [string] $InstallDir = (Split-Path -Parent (Split-Path -Parent $PSScriptRoot))
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

try {
    Protect-UplinkInstallDirectory -InstallDir $InstallDir
} catch {
    Write-Warning "Arcane Uplink: the install folder cannot be used: $_"
    exit 4
}

try {
    Stop-UplinkService
    Stop-UplinkAgentProcess -InstallDir $InstallDir
} catch {
    Write-Warning "Arcane Uplink: the agent could not be stopped: $_"
    exit 5
}

exit 0
