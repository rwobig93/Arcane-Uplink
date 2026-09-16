# NSIS_HOOK_POSTINSTALL: registers the ArcaneUplinkAgent Windows Service,
# secures ProgramData\ArcaneUplink, and opens the ICMP firewall rules needed
# for traceroute/reachability probing (item 2-6). Runs after file copy, so
# $InstallDir\<agent exe> already exists. Idempotent - safe to re-run on
# upgrade (hooks.nsh invokes this on every install, not just fresh ones).
#
# Exit code is surfaced to the user via a MessageBox in hooks.nsh, so this
# never throws past its own try/catch; it returns 1 on failure instead.

param(
    [Parameter(Mandatory)] [string] $InstallDir
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

$exitCode = 0

try {
    $agentExe = Join-Path $InstallDir $AgentExeName
    if (-not (Test-Path $agentExe)) {
        throw "agent executable not found at '$agentExe' - check the externalBin naming in ui/src-tauri/tauri.windows.conf.json matches `$AgentExeName in common.ps1"
    }

    # 1. ProgramData\ArcaneUplink, owned by Administrators with a protected
    #    DACL (see common.ps1 $SecureDirectorySddl). The agent re-validates
    #    this itself on first start (crates/uplink-agent/src/secure_dir.rs)
    #    and quarantines anything it doesn't trust, so this must produce a
    #    directory owned by SYSTEM or Administrators, not the installing user.
    if (-not (Test-Path $ProgramDataDir)) {
        Write-Output "Arcane Uplink: creating '$ProgramDataDir'..."
        New-Item -ItemType Directory -Path $ProgramDataDir -Force | Out-Null
    }
    $acl = New-Object System.Security.AccessControl.DirectorySecurity
    $acl.SetSecurityDescriptorSddlForm($SecureDirectorySddl)
    Set-Acl -Path $ProgramDataDir -AclObject $acl

    # 2. Register the service. `install` mirrors `cargo xtask agent-install` /
    #    service_windows.rs `install()`: creates an AutoStart LocalSystem
    #    service and sets its description. Skip re-creation on upgrade (the
    #    service already exists and Windows requires a delete first) - the
    #    delayed-auto-start and failure-recovery config below are re-applied
    #    unconditionally either way.
    $existing = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
    if ($null -eq $existing) {
        Write-Output "Arcane Uplink: registering '$ServiceName' service..."
        & $agentExe install
        if ($LASTEXITCODE -ne 0) {
            throw "'$agentExe install' exited with code $LASTEXITCODE"
        }
    } else {
        Write-Output "Arcane Uplink: '$ServiceName' already registered; reconfiguring for upgrade."
    }

    # windows-service 0.8 (used by service_windows.rs) does not expose
    # delayed-auto-start or SERVICE_CONFIG_FAILURE_ACTIONS, so layer both on
    # via sc.exe.
    & sc.exe config $ServiceName start= delayed-auto | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "'sc.exe config $ServiceName start= delayed-auto' exited with code $LASTEXITCODE"
    }
    & sc.exe failure $ServiceName reset= 86400 actions= restart/60000/restart/60000/restart/60000 | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "'sc.exe failure $ServiceName' exited with code $LASTEXITCODE"
    }

    Start-Service -Name $ServiceName
    if (-not (Wait-ServiceState -Name $ServiceName -Status ([System.ServiceProcess.ServiceControllerStatus]::Running) -TimeoutSeconds 30)) {
        Write-Warning "Arcane Uplink: '$ServiceName' did not reach Running state within 30s."
    }

    # 3. Firewall rules. Delete-then-add per rule so re-running on upgrade
    #    never leaves duplicates.
    foreach ($rule in $FirewallRules) {
        & netsh advfirewall firewall delete rule name="$($rule.Name)" | Out-Null
        & netsh advfirewall firewall add rule name="$($rule.Name)" dir=in action=allow protocol=$($rule.Protocol) program="$agentExe" enable=yes | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "adding firewall rule '$($rule.Name)' exited with code $LASTEXITCODE"
        }
    }

    Write-Output "Arcane Uplink: postinstall complete."
} catch {
    Write-Warning "Arcane Uplink: postinstall failed: $_"
    $exitCode = 1
}

exit $exitCode
