# UPLINK_HOOK_PREUNINSTALL: stops and removes the ArcaneUplinkAgent service,
# its firewall rules and every user's start-as-administrator-at-sign-in task
# before the uninstaller deletes files, the registry and shortcuts. Runs while
# $InstallDir\<agent exe> still exists.
# ProgramData removal is handled separately in installer.nsi (interactive
# prompt), not here.
#
# Best-effort: a failure here should not block the rest of the uninstall
# (the user is already uninstalling; leaving a stray service/rule behind is
# recoverable, an aborted uninstall is worse), so this always exits 0 and
# only warns on failure.

param(
    [Parameter(Mandatory)] [string] $InstallDir
)

$ErrorActionPreference = 'Continue'
. (Join-Path $PSScriptRoot 'common.ps1')

$agentExe = Join-Path $InstallDir $AgentExeName
$svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($null -eq $svc) {
    Write-Output "Arcane Uplink: no '$ServiceName' service to remove."
} elseif (-not (Test-Path $agentExe)) {
    Write-Warning "Arcane Uplink: agent executable not found at '$agentExe'; cannot run its 'uninstall' command. Removing the service directly instead."
    try {
        Stop-Service -Name $ServiceName -Force -ErrorAction Stop
    } catch {
        Write-Warning "Arcane Uplink: Stop-Service failed: $_"
    }
    & sc.exe delete $ServiceName | Out-Null
} else {
    Write-Output "Arcane Uplink: removing '$ServiceName' service..."
    & $agentExe uninstall
    if ($LASTEXITCODE -ne 0) {
        Write-Warning "Arcane Uplink: '$agentExe uninstall' exited with code $LASTEXITCODE"
    }
}

try {
    Remove-UplinkTraceFirewallRule
} catch {
    Write-Warning "Arcane Uplink: could not remove the route trace firewall rules: $_"
}

try {
    Remove-UplinkSignInTask
} catch {
    Write-Warning "Arcane Uplink: could not remove the sign-in tasks under Task Scheduler '$SignInTaskFolder': $_"
}
Write-Output "Arcane Uplink: preuninstall complete."

exit 0
