<#
.SYNOPSIS
  Runs one Windows/WebView2 measurement pass of the spike app: launches the
  built exe, samples CPU%/RSS for the host process and its msedgewebview2.exe
  subprocesses once per second for the whole run, waits for the app to
  self-exit (see src-tauri/src/lib.rs `finalize_run`), and prints a summary
  plus writes samples to results/cpu-ram-<timestamp>.csv.

.PARAMETER ExePath
  Path to the built spike exe. Defaults to the debug build produced by
  `pnpm tauri build --debug --no-bundle`.

.PARAMETER TimeoutSec
  Hard cap in case the app doesn't self-exit (safety net only).

.EXAMPLE
  pwsh -File scripts/measure.ps1
#>
param(
  [string]$ExePath = (Join-Path $PSScriptRoot "..\src-tauri\target\debug\webview-render-spike.exe"),
  [int]$TimeoutSec = 120
)

$ErrorActionPreference = "Stop"
$exeFull = (Resolve-Path $ExePath).Path
$resultsDir = Join-Path $PSScriptRoot "..\results"
New-Item -ItemType Directory -Force -Path $resultsDir | Out-Null

Write-Output "Launching $exeFull ..."
$proc = Start-Process -FilePath $exeFull -PassThru
$identifierFilter = "dev.arcaneuplink.spike.webview-render"

$samples = New-Object System.Collections.Generic.List[object]
$sw = [System.Diagnostics.Stopwatch]::StartNew()

# Warm CPU counters need one throwaway read before percentages are meaningful.
Get-Process -Id $proc.Id -ErrorAction SilentlyContinue | Out-Null

while ($sw.Elapsed.TotalSeconds -lt $TimeoutSec) {
  $hostProc = Get-Process -Id $proc.Id -ErrorAction SilentlyContinue
  if (-not $hostProc) {
    Write-Output "Host process exited at t=$([math]::Round($sw.Elapsed.TotalSeconds,1))s (app self-closed)."
    break
  }

  $wvProcs = Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" |
    Where-Object { $_.CommandLine -like "*$identifierFilter*" }

  $wvIds = $wvProcs | ForEach-Object { $_.ProcessId }
  $wvPsProcs = if ($wvIds) { Get-Process -Id $wvIds -ErrorAction SilentlyContinue } else { @() }

  $totalCpuSec = ($hostProc.CPU) + (($wvPsProcs | Measure-Object -Property CPU -Sum).Sum)
  $totalRssMb = [math]::Round((($hostProc.WorkingSet64) + (($wvPsProcs | Measure-Object -Property WorkingSet64 -Sum).Sum)) / 1MB, 1)

  $samples.Add([pscustomobject]@{
    tSec           = [math]::Round($sw.Elapsed.TotalSeconds, 1)
    hostRssMb      = [math]::Round($hostProc.WorkingSet64 / 1MB, 1)
    webviewProcCount = $wvPsProcs.Count
    totalRssMb     = $totalRssMb
    cumulativeCpuSec = [math]::Round($totalCpuSec, 2)
  })

  Start-Sleep -Seconds 1
}

$sw.Stop()

if (Get-Process -Id $proc.Id -ErrorAction SilentlyContinue) {
  Write-Output "Timeout reached without self-exit - force killing."
  Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
}

$stamp = Get-Date -Format "yyyy-MM-ddTHH-mm-ssZ"
$csvPath = Join-Path $resultsDir "cpu-ram-$stamp.csv"
$samples | Export-Csv -Path $csvPath -NoTypeInformation
Write-Output "CPU/RAM samples written to $csvPath"

# Approximate steady-state "% of one core" from the delta in cumulative CPU
# seconds across the sampling window (Get-Process's CPU property is total
# processor time across all cores in seconds, matching Task Manager's
# per-process CPU time base).
if ($samples.Count -gt 2) {
  $first = $samples[1]
  $last = $samples[$samples.Count - 1]
  $dtSec = $last.tSec - $first.tSec
  $dCpuSec = $last.cumulativeCpuSec - $first.cumulativeCpuSec
  if ($dtSec -gt 0) {
    $pctOfOneCore = [math]::Round(($dCpuSec / $dtSec) * 100, 1)
    Write-Output "Approx CPU over sampling window: $pctOfOneCore% of one core (total across host + webview2 subprocesses)"
  }
  $peakRss = ($samples | Measure-Object -Property totalRssMb -Maximum).Maximum
  Write-Output "Peak total RSS (host + webview2 subprocesses): $peakRss MB"
}

Write-Output "Done. See results/run-*.json for FPS-by-phase medians written by the app itself."
