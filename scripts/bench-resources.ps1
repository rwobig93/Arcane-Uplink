# Measures the resources pillar sampler's CPU overhead at a 1s sampling
# cadence for 60s (item 2-1 success criterion: <1% on an 8-core box).
#
# Unlike `scripts/*.ps1`'s thin `cargo xtask` wrappers (see
# CONTRIBUTING.md), this is a standalone, one-off measurement script: it
# runs the `--ignored` `bench_resources_cpu` integration test as its own
# process and samples that process's CPU time via `Get-Process`, so the
# result reflects only `ResourceSampler::sample`, not the test harness.
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")

Write-Host "Building bench_resources_cpu (release)..."
cargo test --release -p uplink-collectors --test bench_resources_cpu --no-run
if ($LASTEXITCODE -ne 0) { throw "build failed" }

$testExe = Get-ChildItem -Path "target/release/deps" -Filter "bench_resources_cpu-*.exe" |
    Sort-Object LastWriteTime -Descending |
    Select-Object -First 1
if (-not $testExe) { throw "bench_resources_cpu test binary not found under target/release/deps" }

$logicalCores = (Get-CimInstance Win32_ComputerSystem).NumberOfLogicalProcessors
Write-Host "Running $($testExe.Name) for ~60s on a $logicalCores-logical-core machine..."

$proc = Start-Process -FilePath $testExe.FullName -ArgumentList "--ignored", "--nocapture" -PassThru -NoNewWindow
Start-Sleep -Seconds 2
$cpuStart = (Get-Process -Id $proc.Id).CPU
$wallStart = Get-Date

Start-Sleep -Seconds 55

$cpuEnd = (Get-Process -Id $proc.Id).CPU
$wallEnd = Get-Date
$proc.WaitForExit(15000) | Out-Null

$deltaCpuSeconds = $cpuEnd - $cpuStart
$deltaWallSeconds = ($wallEnd - $wallStart).TotalSeconds
$pctOfOneCore = ($deltaCpuSeconds / $deltaWallSeconds) * 100
$pctOfMachine = $pctOfOneCore / $logicalCores

Write-Host ""
Write-Host "CPU time used: $([math]::Round($deltaCpuSeconds, 3))s over $([math]::Round($deltaWallSeconds, 1))s wall time"
Write-Host "Sampler CPU usage: $([math]::Round($pctOfOneCore, 3))% of one core, $([math]::Round($pctOfMachine, 4))% of $logicalCores logical cores"
Write-Host "Budget: <1% of the machine's total CPU at 1s sampling interval"
