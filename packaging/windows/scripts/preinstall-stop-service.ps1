# UPLINK_HOOK_PREINSTALL: stop a pre-existing ArcaneUplinkAgent service before
# the installer overwrites its binary, so the upgrade doesn't fail with a
# file-in-use error. No-op on a fresh install. Always exits 0 (a slow/failed
# stop should not abort the install - the file copy will simply retry/fail
# loudly on its own if the binary is still locked, which is more visible
# than a silent installer abort here).

$ErrorActionPreference = 'Continue'
. (Join-Path $PSScriptRoot 'common.ps1')

$svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($null -eq $svc) {
    Write-Output "Arcane Uplink: no existing '$ServiceName' service - fresh install."
    exit 0
}

if ($svc.Status -ne 'Stopped') {
    Write-Output "Arcane Uplink: stopping existing '$ServiceName' service for upgrade..."
    try {
        Stop-Service -Name $ServiceName -Force -ErrorAction Stop
    } catch {
        Write-Warning "Arcane Uplink: Stop-Service failed: $_"
    }
    if (-not (Wait-ServiceState -Name $ServiceName -Status ([System.ServiceProcess.ServiceControllerStatus]::Stopped) -TimeoutSeconds 30)) {
        Write-Warning "Arcane Uplink: '$ServiceName' did not reach Stopped state within 30s; continuing anyway."
    }
}

exit 0
