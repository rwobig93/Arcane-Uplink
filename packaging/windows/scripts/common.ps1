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

# Recovery actions of the service (`sc.exe failure ... actions=`). postinstall.ps1
# spells the same value out; a Pester test keeps the two equal.
$script:ServiceRecoveryActions = 'restart/5000/restart/60000/restart/60000'

# SYSTEM, Administrators and TrustedInstaller: owners a standard user can never
# give to a file, so anything they own was not planted.
$script:TrustedOwnerSids = @(
    'S-1-5-18',
    'S-1-5-32-544',
    'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464'
)

# Everything the installer writes below the install directory: saved before an
# upgrade and put back when the upgrade fails.
$script:InstalledFolders = @('resources', 'resources\scripts', 'pawnio')
$script:InstalledRootFiles = @(
    'uplink-ui.exe', $AgentExeName, 'uninstall.exe', 'LICENSE', 'THIRD_PARTY_NOTICES'
)

# Attributes of the entry itself (links are not followed), $null when missing.
function Get-UplinkPathAttribute {
    [CmdletBinding()]
    param([Parameter(Mandatory)] [string] $Path)
    try {
        return [System.IO.File]::GetAttributes($Path)
    } catch [System.IO.FileNotFoundException], [System.IO.DirectoryNotFoundException] {
        return $null
    }
}

function Test-UplinkLink {
    [CmdletBinding()]
    param([Parameter(Mandatory)] [string] $Path)
    $attributes = Get-UplinkPathAttribute -Path $Path
    return ($null -ne $attributes) -and [bool]($attributes -band [System.IO.FileAttributes]::ReparsePoint)
}

# Whether the owner is trusted. An owner that access rules hide from an
# administrator is not; any other read error is thrown, so a passing disk
# error never makes good data look planted.
function Test-UplinkTrustedOwner {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)] [string] $Path,
        [string[]] $TrustedOwner = $TrustedOwnerSids
    )
    try {
        $sections = [System.Security.AccessControl.AccessControlSections]::Owner
        $security = if ([System.IO.Directory]::Exists($Path)) {
            [System.IO.Directory]::GetAccessControl($Path, $sections)
        } else {
            [System.IO.File]::GetAccessControl($Path, $sections)
        }
    } catch [System.UnauthorizedAccessException] {
        return $false
    }
    $owner = $security.GetOwner([System.Security.Principal.SecurityIdentifier])
    return $TrustedOwner -contains $owner.Value
}

# Renames an entry (a link itself, not its target) out of the way and returns
# the new path. Nothing is deleted.
function Move-UplinkUntrustedItem {
    [CmdletBinding()]
    param([Parameter(Mandatory)] [string] $Path)
    $seconds = [System.DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    # The random part stops a user from blocking the rename by taking the name.
    $aside = '{0}.untrusted-{1}-{2}' -f $Path, $seconds, [guid]::NewGuid().ToString('N').Substring(0, 8)
    [System.IO.Directory]::Move($Path, $aside)
    return $aside
}

# For [System.IO.Directory]::SetAccessControl, which writes only these parts.
# Set-Acl also asks for the right to change auditing, which a security policy
# can take away from administrators.
function New-UplinkDirectorySecurity {
    [CmdletBinding()]
    param([Parameter(Mandatory)] [string] $Sddl)
    $security = New-Object System.Security.AccessControl.DirectorySecurity
    $security.SetSecurityDescriptorSddlForm($Sddl,
        [System.Security.AccessControl.AccessControlSections]'Owner, Group, Access')
    return $security
}

# Leaves $Path as a real directory with $Sddl. A link, a file or a folder with
# an untrusted owner is moved aside first: taking it over would make files a
# standard user planted look like the agent's own.
function Protect-UplinkDataDirectory {
    [CmdletBinding()]
    param(
        [string] $Path = $ProgramDataDir,
        [string] $Sddl = $SecureDirectorySddl,
        [string[]] $TrustedOwner = $TrustedOwnerSids
    )
    $acl = New-UplinkDirectorySecurity -Sddl $Sddl
    if ($null -ne (Get-UplinkPathAttribute -Path $Path)) {
        if ((Test-UplinkLink -Path $Path) -or
            -not [System.IO.Directory]::Exists($Path) -or
            -not (Test-UplinkTrustedOwner -Path $Path -TrustedOwner $TrustedOwner)) {
            $aside = Move-UplinkUntrustedItem -Path $Path
            Write-Warning "Arcane Uplink: '$Path' was not created by Arcane Uplink, so it was moved to '$aside'."
        }
    }
    if ($null -eq (Get-UplinkPathAttribute -Path $Path)) {
        Write-Output "Arcane Uplink: creating '$Path'..."
        # Created with its permissions in one step, so there is no moment in
        # which another user can write to it.
        [void][System.IO.Directory]::CreateDirectory($Path, $acl)
    }
    # CreateDirectory accepts a directory that somebody else created meanwhile.
    if ((Test-UplinkLink -Path $Path) -or -not (Test-UplinkTrustedOwner -Path $Path -TrustedOwner $TrustedOwner)) {
        throw "'$Path' was replaced by another user while it was being secured"
    }
    [System.IO.Directory]::SetAccessControl($Path, $acl)
}

# Path of the registered service's executable, $null without a service.
function Get-UplinkServicePath {
    [CmdletBinding()]
    param()
    $key = "HKLM:\SYSTEM\CurrentControlSet\Services\$ServiceName"
    $imagePath = [string](Get-ItemProperty -LiteralPath $key -ErrorAction SilentlyContinue).ImagePath
    if ($imagePath -match '^\s*"([^"]+)"' -or $imagePath -match '^\s*(.+?\.exe)') {
        return $Matches[1]
    }
    return $null
}

function Test-UplinkPathInside {
    [CmdletBinding()]
    param(
        [AllowNull()] [AllowEmptyString()] [string] $Path,
        [Parameter(Mandatory)] [string] $Directory
    )
    if ([string]::IsNullOrEmpty($Path)) { return $false }
    $root = [System.IO.Path]::GetFullPath($Directory).TrimEnd('\') + '\'
    return [System.IO.Path]::GetFullPath($Path).StartsWith($root, [System.StringComparison]::OrdinalIgnoreCase)
}

# Gives every entry below $Directory the owner in $Owner (SDDL) and only the
# permissions it inherits. Links are skipped and never followed, which
# `icacls /T` does: a link could point at Windows itself.
function Reset-UplinkChildAcl {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)] [string] $Directory,
        [string] $Owner = 'O:BA'
    )
    $sections = [System.Security.AccessControl.AccessControlSections]'Owner, Access'
    $pending = New-Object 'System.Collections.Generic.Stack[string]'
    $pending.Push($Directory)
    while ($pending.Count -gt 0) {
        foreach ($entry in [System.IO.Directory]::GetFileSystemEntries($pending.Pop())) {
            $attributes = Get-UplinkPathAttribute -Path $entry
            if ($null -eq $attributes -or ($attributes -band [System.IO.FileAttributes]::ReparsePoint)) { continue }
            if ($attributes -band [System.IO.FileAttributes]::Directory) {
                $security = New-Object System.Security.AccessControl.DirectorySecurity
                $security.SetSecurityDescriptorSddlForm("${Owner}D:", $sections)
                [System.IO.Directory]::SetAccessControl($entry, $security)
                $pending.Push($entry)
            } else {
                $security = New-Object System.Security.AccessControl.FileSecurity
                $security.SetSecurityDescriptorSddlForm("${Owner}D:", $sections)
                [System.IO.File]::SetAccessControl($entry, $security)
            }
        }
    }
}

# Checks and restricts the install directory before anything is copied to it.
# Throws when files that a standard user may have planted are already there.
function Protect-UplinkInstallDirectory {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)] [string] $InstallDir,
        [string] $Sddl = $InstallDirectorySddl,
        [string[]] $TrustedOwner = $TrustedOwnerSids,
        [string] $ChildOwner = 'O:BA',
        [AllowNull()] [AllowEmptyString()] [string] $ServicePath = (Get-UplinkServicePath)
    )
    $directory = [System.IO.Path]::GetFullPath($InstallDir).TrimEnd('\')
    $parent = [System.IO.Path]::GetDirectoryName($directory)
    if ([string]::IsNullOrEmpty($parent)) {
        throw "'$InstallDir' is the root of a drive; choose a folder"
    }
    $acl = New-UplinkDirectorySecurity -Sddl $Sddl

    if ($null -eq (Get-UplinkPathAttribute -Path $directory)) {
        [void][System.IO.Directory]::CreateDirectory($parent)
        [void][System.IO.Directory]::CreateDirectory($directory, $acl)
    }
    if (-not [System.IO.Directory]::Exists($directory)) {
        throw "'$directory' is not a folder"
    }
    # An administrator may have linked the folder of an existing install to
    # another drive; the service already runs from it.
    if ((Test-UplinkLink -Path $directory) -and -not (Test-UplinkPathInside -Path $ServicePath -Directory $directory)) {
        throw "'$directory' is a link to another folder"
    }
    $trusted = Test-UplinkTrustedOwner -Path $directory -TrustedOwner $TrustedOwner
    if (-not $trusted -and [System.IO.Directory]::GetFileSystemEntries($directory).Count -gt 0) {
        throw "'$directory' is not empty and was not created by an administrator"
    }
    [System.IO.Directory]::SetAccessControl($directory, $acl)
    # Only now can its former owner no longer add files.
    if (-not $trusted -and [System.IO.Directory]::GetFileSystemEntries($directory).Count -gt 0) {
        throw "files were added to '$directory' while it was being secured"
    }
    foreach ($name in $InstalledFolders + $InstalledRootFiles) {
        if (Test-UplinkLink -Path (Join-Path $directory $name)) {
            throw "'$name' in '$directory' is a link to another place"
        }
    }
    Reset-UplinkChildAcl -Directory $directory -Owner $ChildOwner
}

# Running agent processes (the service, elevated helpers) started from
# $InstallDir. Asks WMI for the path: the installer is a 32-bit program, so
# this runs in 32-bit PowerShell, where Get-Process shows no path for a 64-bit
# process.
function Get-UplinkAgentProcess {
    [CmdletBinding()]
    param([Parameter(Mandatory)] [string] $InstallDir)
    try {
        $running = @(Get-CimInstance -ClassName Win32_Process -Filter "Name='$AgentExeName'" `
                -OperationTimeoutSec 20 -ErrorAction Stop)
    } catch {
        Write-Warning "Arcane Uplink: could not list running agents: $_"
        return
    }
    $running | Where-Object { Test-UplinkPathInside -Path $_.ExecutablePath -Directory $InstallDir }
}

# Waits for the agents of $InstallDir to end and stops the ones that do not.
function Stop-UplinkAgentProcess {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)] [string] $InstallDir,
        [int] $GraceSeconds = 10,
        [int] $TimeoutSeconds = 15
    )
    $graceEnd = (Get-Date).AddSeconds($GraceSeconds)
    while (@(Get-UplinkAgentProcess -InstallDir $InstallDir).Count -gt 0 -and (Get-Date) -lt $graceEnd) {
        Start-Sleep -Milliseconds 500
    }
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ($true) {
        $left = @(Get-UplinkAgentProcess -InstallDir $InstallDir)
        if ($left.Count -eq 0) { return }
        if ((Get-Date) -ge $deadline) {
            throw "agent process $($left.ProcessId -join ', ') is still running from '$InstallDir'"
        }
        foreach ($process in $left) {
            Write-Output "Arcane Uplink: stopping agent process $($process.ProcessId)..."
            Stop-Process -Id $process.ProcessId -Force -ErrorAction SilentlyContinue
        }
        Start-Sleep -Milliseconds 500
    }
}

function Stop-UplinkService {
    [CmdletBinding()]
    param([int] $TimeoutSeconds = 60)
    $status = [System.ServiceProcess.ServiceControllerStatus]
    $svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
    if ($null -eq $svc) {
        Write-Output "Arcane Uplink: no existing '$ServiceName' service - fresh install."
        return
    }
    if ($svc.Status -eq $status::Stopped) { return }
    # A starting service cannot be stopped, and it may be repairing its database.
    if ($svc.Status -eq $status::StartPending -and
        -not (Wait-ServiceState -Name $ServiceName -Status $status::Running -TimeoutSeconds $TimeoutSeconds)) {
        throw "the '$ServiceName' service is still starting"
    }
    Write-Output "Arcane Uplink: stopping existing '$ServiceName' service for upgrade..."
    try {
        Stop-Service -Name $ServiceName -Force -NoWait -ErrorAction Stop
    } catch {
        Write-Warning "Arcane Uplink: Stop-Service failed: $_"
    }
    if (-not (Wait-ServiceState -Name $ServiceName -Status $status::Stopped -TimeoutSeconds $TimeoutSeconds)) {
        Write-Warning "Arcane Uplink: '$ServiceName' did not stop within $TimeoutSeconds s; ending its process."
        # Otherwise Windows starts the ended service again while files are
        # being replaced. postinstall.ps1 and rollback.ps1 set them again.
        & sc.exe failure $ServiceName reset= 0 actions= '""' | Out-Null
    }
}

function Get-UplinkInstalledFile {
    [CmdletBinding()]
    param([Parameter(Mandatory)] [string] $Root)
    foreach ($name in $InstalledRootFiles) {
        if ([System.IO.File]::Exists((Join-Path $Root $name))) { $name }
    }
    foreach ($folder in $InstalledFolders) {
        $path = Join-Path $Root $folder
        if (-not [System.IO.Directory]::Exists($path)) { continue }
        foreach ($file in [System.IO.Directory]::GetFiles($path)) {
            Join-Path $folder ([System.IO.Path]::GetFileName($file))
        }
    }
}

# Opens a file the way the installer does to overwrite it. Retries, because a
# program that was just ended or a virus scanner can hold it for a moment.
function Wait-UplinkFileWritable {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)] [string] $Path,
        [int] $TimeoutSeconds = 15
    )
    $attributes = [System.IO.File]::GetAttributes($Path)
    if ($attributes -band [System.IO.FileAttributes]::ReadOnly) {
        [System.IO.File]::SetAttributes($Path, ($attributes -bxor [System.IO.FileAttributes]::ReadOnly))
    }
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ($true) {
        try {
            $stream = New-Object System.IO.FileStream($Path, [System.IO.FileMode]::Open,
                [System.IO.FileAccess]::Write, [System.IO.FileShare]::Read)
            $stream.Dispose()
            return
        } catch {
            if ((Get-Date) -ge $deadline) { throw "'$Path' is in use: $($_.Exception.GetBaseException().Message)" }
            Start-Sleep -Milliseconds 500
        }
    }
}

# Copies the installed files to $BackupDir once every one of them can be
# replaced. Changes nothing in $InstallDir.
function Save-UplinkInstall {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)] [string] $InstallDir,
        [Parameter(Mandatory)] [string] $BackupDir,
        [int] $TimeoutSeconds = 15
    )
    $files = @(Get-UplinkInstalledFile -Root $InstallDir)
    foreach ($file in $files) {
        Wait-UplinkFileWritable -Path (Join-Path $InstallDir $file) -TimeoutSeconds $TimeoutSeconds
    }
    [void][System.IO.Directory]::CreateDirectory($BackupDir)
    foreach ($file in $files) {
        $target = Join-Path $BackupDir $file
        [void][System.IO.Directory]::CreateDirectory([System.IO.Path]::GetDirectoryName($target))
        [System.IO.File]::Copy((Join-Path $InstallDir $file), $target, $true)
    }
}

# Puts the files of Save-UplinkInstall back.
function Restore-UplinkInstall {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)] [string] $InstallDir,
        [Parameter(Mandatory)] [string] $BackupDir,
        [int] $TimeoutSeconds = 15
    )
    $failed = @()
    foreach ($file in @(Get-UplinkInstalledFile -Root $BackupDir)) {
        $target = Join-Path $InstallDir $file
        try {
            [void][System.IO.Directory]::CreateDirectory([System.IO.Path]::GetDirectoryName($target))
            if ([System.IO.File]::Exists($target)) {
                Wait-UplinkFileWritable -Path $target -TimeoutSeconds $TimeoutSeconds
            }
            [System.IO.File]::Copy((Join-Path $BackupDir $file), $target, $true)
        } catch {
            $failed += $file
            Write-Warning "Arcane Uplink: could not put back '$file': $_"
        }
    }
    if ($failed.Count -gt 0) { throw "could not put back: $($failed -join ', ')" }
}

# Throws unless the installed agent runs and reports $ExpectedVersion.
function Assert-UplinkAgentVersion {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)] [string] $AgentPath,
        [Parameter(Mandatory)] [string] $ExpectedVersion
    )
    $reported = "$(& $AgentPath version | Select-Object -Last 1)".Trim()
    if ($LASTEXITCODE -ne 0) {
        throw "'$AgentPath version' exited with code $LASTEXITCODE"
    }
    if ($reported -cne $ExpectedVersion) {
        throw "'$AgentPath' is version '$reported', expected '$ExpectedVersion'"
    }
}
