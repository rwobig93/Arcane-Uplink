<#
.SYNOPSIS
Samples idle CPU of the probe binary for each renderer selection.
#>
[CmdletBinding()]
param(
    [int]$WarmupSeconds = 6,
    [int]$SampleSeconds = 15,
    [switch]$Animate,
    [string]$Exe = ''
)

if (-not $Exe) { $Exe = Join-Path (Split-Path -Parent $PSCommandPath) "target/release/probe.exe" }

$cases = @(
    @{ Name = 'default'; Env = @{} },
    @{ Name = 'WGPU_BACKEND=vulkan'; Env = @{ WGPU_BACKEND = 'vulkan' } },
    @{ Name = 'WGPU_BACKEND=dx12'; Env = @{ WGPU_BACKEND = 'dx12' } },
    @{ Name = 'ICED_BACKEND=tiny-skia'; Env = @{ ICED_BACKEND = 'tiny-skia' } }
)

foreach ($case in $cases) {
    $saved = @{}
    foreach ($key in 'WGPU_BACKEND', 'ICED_BACKEND', 'PROBE_STAY', 'PROBE_ANIMATE') { $saved[$key] = [Environment]::GetEnvironmentVariable($key) }
    foreach ($key in $saved.Keys) { [Environment]::SetEnvironmentVariable($key, $null) }
    $env:PROBE_STAY = '1'
    if ($Animate) { $env:PROBE_ANIMATE = '1' }
    foreach ($key in $case.Env.Keys) { [Environment]::SetEnvironmentVariable($key, $case.Env[$key]) }

    $proc = Start-Process -FilePath $Exe -PassThru -WindowStyle Normal -RedirectStandardOutput "$env:TEMP\probe-out.txt" -RedirectStandardError "$env:TEMP\probe-err.txt"
    Start-Sleep -Seconds $WarmupSeconds
    $proc.Refresh()
    if ($proc.HasExited) { "{0,-26} exited early (code {1})" -f $case.Name, $proc.ExitCode; continue }
    $cpu0 = $proc.TotalProcessorTime
    $t0 = Get-Date
    Start-Sleep -Seconds $SampleSeconds
    $proc.Refresh()
    $cores = ($proc.TotalProcessorTime - $cpu0).TotalSeconds / ((Get-Date) - $t0).TotalSeconds
    $ws = [math]::Round($proc.WorkingSet64 / 1MB)
    "{0,-26} idle {1:N3} cores, working set {2} MB" -f $case.Name, $cores, $ws
    $proc.Kill()
    $proc.WaitForExit()

    foreach ($key in $saved.Keys) { [Environment]::SetEnvironmentVariable($key, $saved[$key]) }
}
