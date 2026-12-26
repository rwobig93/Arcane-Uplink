# UPLINK_HOOK_BACKUP: runs once the agent and the app are closed. Checks that
# every installed file can be replaced and copies them to $BackupDir, so a
# failed upgrade can be undone. Changes nothing in the install directory.
#
# Exit codes: 0 saved, 5 a file is in use or could not be copied.

param(
    [Parameter(Mandatory)] [string] $InstallDir,
    [Parameter(Mandatory)] [string] $BackupDir
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

try {
    Save-UplinkInstall -InstallDir $InstallDir -BackupDir $BackupDir
} catch {
    Write-Warning "Arcane Uplink: the installed files cannot be replaced: $_"
    exit 5
}

exit 0
