# Undoes a failed install: puts the files saved by preinstall-backup.ps1 back
# (without $BackupDir none were replaced) and starts the previous agent again.
# Only used before the new agent was started, because that may already have
# upgraded the database, which an older agent then refuses to open.
#
# Exit codes: 0 the previous version is back (or there was none), 1 it is not.

param(
    [Parameter(Mandatory)] [string] $InstallDir,
    [string] $BackupDir
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

$exitCode = 0
if ($BackupDir) {
    try {
        Restore-UplinkInstall -InstallDir $InstallDir -BackupDir $BackupDir
        Write-Output 'Arcane Uplink: the previous files are back in place.'
    } catch {
        Write-Warning "Arcane Uplink: $_"
        $exitCode = 1
    }
}

if ($null -ne (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue)) {
    & sc.exe failure $ServiceName reset= 86400 actions= $ServiceRecoveryActions | Out-Null
    try {
        Start-Service -Name $ServiceName
        Write-Output "Arcane Uplink: '$ServiceName' is running again."
    } catch {
        Write-Warning "Arcane Uplink: could not start '$ServiceName': $_"
        $exitCode = 1
    }
}

exit $exitCode
