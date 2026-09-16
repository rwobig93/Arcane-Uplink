#Requires -Version 5.1
<#
.SYNOPSIS
  Runs the full validation for spike 0-3 (Windows ETW network collection)
  from an elevated (Administrator) terminal.

.DESCRIPTION
  This spike's binary (`spike.exe full-run`) can only exercise the
  `ArcaneUplink-Net` real-time ETW session when the process is elevated
  (Administrator, or a member of "Performance Log Users" - see the results
  doc for why full Admin was used here instead of just that group
  membership). Everything else the binary does (network table snapshot,
  service enumeration, process identity) works at any privilege level and
  was already exercised non-elevated - see temp/research/spike-0-3-results.md.

  This script:
    1. Verifies the current process is elevated (fails fast if not - it
       cannot self-elevate; the agent invoking this cannot trigger UAC).
    2. Builds the spike in release mode.
    3. Runs `spike.exe full-run`, which:
       - demonstrates the session-exists/restart-loop handling (2 consecutive
         session start/stops with no manual `logman stop`),
       - runs the ArcaneUplink-Net session for the requested duration while
         generating load (iperf3 if present on PATH, else a built-in TCP
         loopback generator + repeated curl.exe HTTPS downloads),
       - computes the PID-mismatch rate (send vs receive) against a
         concurrently-polled GetExtendedTcpTable/UdpTable snapshot,
       - queries EventsLost/RealTimeBuffersLost via a raw ControlTraceW call
         (ferrisetw 1.2.0 does not expose these - see rawstats.rs),
       - measures this process's own CPU overhead via GetProcessTimes deltas,
       - probes UDP/443 (QUIC/HTTP3 investigation - see the caveat about
         in-box curl.exe lacking HTTP/3 support),
       - samples svchost.exe service attribution via EnumServicesStatusExW.
    4. Writes JSON results to `elevated-results.json` in this directory.

.PARAMETER DurationSeconds
  Length of the main measurement run (session + load generation). Plan asks
  for >= 60s under load; default matches that.

.EXAMPLE
  # From an elevated PowerShell terminal, in this directory:
  .\run-elevated.ps1

.EXAMPLE
  .\run-elevated.ps1 -DurationSeconds 90
#>
[CmdletBinding()]
param(
    [int]$DurationSeconds = 60
)

$ErrorActionPreference = 'Stop'

$isElevated = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isElevated) {
    Write-Error "This script must be run from an elevated (Administrator) PowerShell terminal. It cannot self-elevate (no UAC trigger from here)."
    exit 1
}

Set-Location -Path $PSScriptRoot

Write-Host "== spike 0-3: building (release) ==" -ForegroundColor Cyan
cargo build --release
if ($LASTEXITCODE -ne 0) {
    Write-Error "cargo build failed."
    exit 1
}

$exe = Join-Path $PSScriptRoot 'target\release\spike.exe'
$outJson = Join-Path $PSScriptRoot 'elevated-results.json'

Write-Host "== spike 0-3: full-run (duration=${DurationSeconds}s) ==" -ForegroundColor Cyan
& $exe full-run --duration $DurationSeconds --out $outJson
$exitCode = $LASTEXITCODE

if (Test-Path $outJson) {
    Write-Host "`n== results written to $outJson ==" -ForegroundColor Green
    Get-Content $outJson | Write-Host
} else {
    Write-Warning "No results file was written; check the output above for errors."
}

Write-Host @"

-----------------------------------------------------------------------------
NOT automated by this script (documented as a manual/separate procedure,
see temp/research/spike-0-3-results.md "Unverified / manual" section):

  * Standard-user (non-elevated) session-creation failure was already
    captured non-elevated via `spike.exe etw-attempt` (see results doc) -
    no elevated action needed for that part.
  * "Performance Log Users" group membership (session creation succeeding
    for a non-Administrator member of that group) was NOT tested here: it
    requires creating/modifying a local user account and a fresh logon
    under that account, which this script deliberately does not do without
    explicit operator intent. To test manually:
      1. net localgroup "Performance Log Users" /add <test-user>
      2. Log on as <test-user> (no admin rights) and run:
         .\target\release\spike.exe etw-attempt
      3. Expect attempt "ok": true (session creation succeeds without full
         Administrator).
-----------------------------------------------------------------------------
"@ -ForegroundColor Yellow

exit $exitCode
