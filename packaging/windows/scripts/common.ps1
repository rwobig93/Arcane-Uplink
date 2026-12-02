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

# Firewall rule names must match exactly between postinstall.ps1 (create)
# and preuninstall.ps1 (delete) - see packaging/windows/README.md "Firewall
# rules" for why each of the four is scoped to one ICMP type/version.
$script:FirewallRules = @(
    @{ Name = 'Arcane Uplink Agent - ICMPv4 Time Exceeded';        Protocol = 'icmpv4:11,any' },
    @{ Name = 'Arcane Uplink Agent - ICMPv4 Destination Unreachable'; Protocol = 'icmpv4:3,any' },
    @{ Name = 'Arcane Uplink Agent - ICMPv6 Time Exceeded';        Protocol = 'icmpv6:3,any' },
    @{ Name = 'Arcane Uplink Agent - ICMPv6 Destination Unreachable'; Protocol = 'icmpv6:1,any' }
)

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
