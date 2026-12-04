# UPLINK_HOOK_POSTINSTALL: registers the ArcaneUplinkAgent Windows Service,
# secures ProgramData\ArcaneUplink, and opens the ICMP firewall rules needed
# for route-trace replies. Runs after file copy, so
# $InstallDir\<agent exe> already exists. Idempotent - safe to re-run on
# upgrade (installer.nsi invokes this on every install, not just fresh ones).
#
# Exit code is surfaced to the user via a MessageBox in installer.nsi, so this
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
        throw "agent executable not found at '$agentExe' - check the packager binaries in crates/uplink-app/Cargo.toml match `$AgentExeName in common.ps1"
    }

    # 0. Lock down the install directory. The service binary, the UI the agent
    #    relaunches into user sessions and resources\scripts (run as SYSTEM by
    #    the in-app update) live here, so a standard user must not be able to
    #    modify them. A non-default directory such as C:\Tools inherits
    #    Authenticated Users Modify from the drive root; the protected DACL
    #    below drops that. Applied on every install, including under
    #    %ProgramFiles%, and propagated to existing children. A failure aborts
    #    before the service is registered or started (exit code 2).
    try {
        $installAcl = New-Object System.Security.AccessControl.DirectorySecurity
        $installAcl.SetSecurityDescriptorSddlForm($InstallDirectorySddl)
        Set-Acl -Path $InstallDir -AclObject $installAcl
        # Children only: /reset on the directory itself would re-enable
        # inheritance and undo the protected DACL.
        & icacls.exe "$InstallDir\*" /reset /T /C /Q | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "icacls /reset exited with code $LASTEXITCODE"
        }
    } catch {
        Write-Warning "Arcane Uplink: could not restrict permissions on '$InstallDir': $_"
        $exitCode = 2
        throw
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
    & sc.exe failure $ServiceName reset= 86400 actions= restart/5000/restart/60000/restart/60000 | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "'sc.exe failure $ServiceName' exited with code $LASTEXITCODE"
    }
    # Without the failure flag the SCM only applies recovery actions on a crash,
    # not when the service stops itself with a non-zero exit code (the agent's
    # restart request reports ServiceSpecific(75)).
    & sc.exe failureflag $ServiceName 1 | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "'sc.exe failureflag $ServiceName' exited with code $LASTEXITCODE"
    }

    Start-Service -Name $ServiceName
    if (-not (Wait-ServiceState -Name $ServiceName -Status ([System.ServiceProcess.ServiceControllerStatus]::Running) -TimeoutSeconds 30)) {
        Write-Warning "Arcane Uplink: '$ServiceName' did not reach Running state within 30s."
    }

    # 3. Inbound ICMP rules for TCP/UDP route traces. Best-effort: without
    #    them traces lose transit hops but nothing else breaks.
    try {
        Set-UplinkTraceFirewallRule -AgentPath $agentExe
    } catch {
        Write-Warning "Arcane Uplink: could not add the route trace firewall rules: $_"
    }

    Write-Output "Arcane Uplink: postinstall complete."
} catch {
    Write-Warning "Arcane Uplink: postinstall failed: $_"
    if ($exitCode -eq 0) { $exitCode = 1 }
}

exit $exitCode
