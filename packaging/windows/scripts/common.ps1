# Shared constants/helpers for the Arcane Uplink NSIS installer hooks.
# Dot-sourced by the other scripts in this directory - not invoked directly.

$script:ServiceName = 'ArcaneUplinkAgent'
$script:ProgramDataDir = Join-Path $env:ProgramData 'ArcaneUplink'

# The installed agent binary, next to uplink-ui.exe in the install directory
# (`binaries` in the [package.metadata.packager] table of
# crates/uplink-app/Cargo.toml). The agent relaunches the UI from its own
# directory after an in-app update, so the two must stay side by side.
$script:AgentExeName = 'uplink-agent.exe'

# Full SDDL (owner + group + protected DACL) applied to ProgramData\ArcaneUplink
# by postinstall.ps1. The DACL portion must be identical to
# crates/uplink-agent/src/secure_dir.rs SECURE_DIRECTORY_SDDL (SYSTEM +
# Administrators full control only, inherited by children, protected from the
# parent's ACEs - no Built-in Users ACE, review finding M1/F5: a BU read ACE
# let any local user read the monitoring database and logs straight off disk,
# bypassing the IPC tier check) - keep the two in sync if either changes. The
# O:/G: prefix additionally forces the owner to BUILTIN\Administrators
# regardless of which elevated account runs the installer, so the agent's own
# directory-trust check (which only trusts SYSTEM or Administrators as owner)
# accepts this directory on first service start instead of quarantining it.
$script:SecureDirectorySddl = 'O:BAG:SYD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)'

# Full SDDL applied to the install directory by postinstall.ps1: owner
# Administrators, protected DACL (no inheritance from the parent, so a path
# like C:\Tools does not inherit Authenticated Users Modify), SYSTEM and
# Administrators full control, Users read and execute. Children inherit it.
$script:InstallDirectorySddl = 'O:BAG:SYD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FRFX;;;BU)'

# Inbound ICMP rules for the agent's TCP/UDP route traces (trippy needs echo
# reply, time exceeded and destination unreachable). Both rules share the
# group so install, upgrade and uninstall address them together.
$script:FirewallGroup = 'Arcane Uplink'
$script:FirewallRules = @(
    @{ Name = 'Arcane Uplink - route trace replies (ICMPv4)'; Protocol = 'ICMPv4'; IcmpType = @('0', '3', '11') },
    @{ Name = 'Arcane Uplink - route trace replies (ICMPv6)'; Protocol = 'ICMPv6'; IcmpType = @('1', '3', '129') }
)
# Rule names created by earlier installers, removed on upgrade and uninstall.
$script:LegacyFirewallRuleNames = @(
    'Arcane Uplink Agent - ICMPv4 Time Exceeded',
    'Arcane Uplink Agent - ICMPv4 Destination Unreachable',
    'Arcane Uplink Agent - ICMPv6 Time Exceeded',
    'Arcane Uplink Agent - ICMPv6 Destination Unreachable'
)

# Task Scheduler folder holding the per-user tasks that start uplink-ui.exe as
# administrator at sign-in ("Always run as administrator" in the app; folder
# name in crates/uplink-app/src/platform/autostart.rs SignInTask::FOLDER).
# Uninstall removes every task in it: left behind, a task would start whatever
# later appears at the removed install path, elevated, at that user's sign-in.
$script:SignInTaskFolder = '\Arcane Uplink'

# Deletes every task in $SignInTaskFolder, for all users, then the folder.
# $Scheduler defaults to a connected Schedule.Service COM object (no module
# import needed); tests pass a stand-in.
function Remove-UplinkSignInTask {
    [CmdletBinding()]
    param(
        [object] $Scheduler
    )
    if ($null -eq $Scheduler) {
        $Scheduler = New-Object -ComObject 'Schedule.Service'
        $Scheduler.Connect()
    }
    try {
        $folder = $Scheduler.GetFolder($SignInTaskFolder)
    } catch {
        Write-Output "Arcane Uplink: no sign-in tasks to remove."
        return
    }
    # 1 = TASK_ENUM_HIDDEN, so tasks marked hidden are included.
    foreach ($task in @($folder.GetTasks(1))) {
        Write-Output "Arcane Uplink: removing sign-in task '$($task.Name)'..."
        $folder.DeleteTask($task.Name, 0)
    }
    $Scheduler.GetFolder('\').DeleteFolder($SignInTaskFolder.TrimStart('\'), 0)
}

function Remove-UplinkTraceFirewallRule {
    [CmdletBinding()]
    param()
    $names = @($FirewallRules | ForEach-Object { $_.Name }) + $LegacyFirewallRuleNames
    Get-NetFirewallRule -Group $FirewallGroup -ErrorAction SilentlyContinue |
        Remove-NetFirewallRule -ErrorAction SilentlyContinue
    foreach ($name in $names) {
        Remove-NetFirewallRule -DisplayName $name -ErrorAction SilentlyContinue
    }
}

function Set-UplinkTraceFirewallRule {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)] [string] $AgentPath
    )
    Remove-UplinkTraceFirewallRule
    foreach ($rule in $FirewallRules) {
        New-NetFirewallRule -DisplayName $rule.Name -Group $FirewallGroup `
            -Direction Inbound -Action Allow -Profile Any `
            -Protocol $rule.Protocol -IcmpType $rule.IcmpType `
            -Program $AgentPath -Enabled True | Out-Null
    }
}

function Wait-ServiceState {
    param(
        [Parameter(Mandatory)] [string] $Name,
        [Parameter(Mandatory)] [System.ServiceProcess.ServiceControllerStatus] $Status,
        [int] $TimeoutSeconds = 30
    )
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        $svc = Get-Service -Name $Name -ErrorAction SilentlyContinue
        if ($null -eq $svc) { return $true }
        if ($svc.Status -eq $Status) { return $true }
        Start-Sleep -Milliseconds 500
    }
    return $false
}
