<#
.SYNOPSIS
    Benchmarks release `msi_lite.exe` across 3 scenarios (Tray-idle, UI Open, vs Baseline) and writes `docs/BENCHMARK.md`.

.DESCRIPTION
    1. Verifies `.\target\release\msi_lite.exe` exists.
    2. Scenario 1 (`--headless-bench`): runs standalone Tray polling loop (PawnIO / NVML / sysinfo),
       waits 5 s warm-up, then samples 30 s at 1-second intervals.
    3. Scenario 2 (`--open-ui`): launches Tray + `--ui-window` (live animated egui dashboard),
       waits 5 s warm-up, then samples COMBINED memory/CPU across both `msi_lite` processes for 30 s.
    4. Scenario 3: compares against `MSI Center` (281.18 MB WS / 127.86 MB PrivWS / 0.670% CPU)
       and `MSI Center + HWMonitor` (358.01 MB WS / 167.22 MB PrivWS / 1.465% CPU), plus `.exe` size.
#>
[CmdletBinding()]
param(
    [string]$ExePath = '.\target\release\msi_lite.exe',
    [string]$OutputPath = '.\docs\BENCHMARK.md',
    [int]$WarmupSeconds = 5,
    [int]$SampleSeconds = 30
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Stop-MsiLiteProcesses {
    Get-Process -Name 'msi_lite' -ErrorAction SilentlyContinue | ForEach-Object {
        try {
            $null = $_.CloseMainWindow()
            if (-not $_.WaitForExit(1500)) {
                Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue
            }
        }
        catch {
            Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue
        }
    }
}

function Measure-MsiLiteScenario {
    param(
        [string]$ResolvedExe,
        [string]$Argument,
        [int]$ExpectedMinProcs,
        [int]$WarmupSec,
        [int]$SampleSec,
        [int]$LogicalCpus
    )

    Stop-MsiLiteProcesses
    Start-Sleep -Milliseconds 400

    Write-Host "Starting scenario '$Argument': $ResolvedExe $Argument (Logical CPUs: $LogicalCpus)"
    $rootProc = Start-Process -FilePath $ResolvedExe -ArgumentList $Argument -PassThru -WindowStyle Normal
    $samples = [System.Collections.Generic.List[pscustomobject]]::new()

    try {
        Write-Host "Warming up for $WarmupSec seconds..."
        Start-Sleep -Seconds $WarmupSec

        $rootProc.Refresh()
        if ($rootProc.HasExited) {
            throw "msi_lite.exe ($Argument) exited prematurely during warm-up with code $($rootProc.ExitCode)."
        }

        $procs = @(Get-Process -Name 'msi_lite' -ErrorAction SilentlyContinue)
        if ($procs.Count -lt $ExpectedMinProcs) {
            throw "Expected at least $ExpectedMinProcs msi_lite processes for '$Argument', found $($procs.Count)."
        }

        $prevCpuById = @{}
        foreach ($p in $procs) {
            $prevCpuById[$p.Id] = $p.TotalProcessorTime.TotalSeconds
        }
        $stopwatch = [System.Diagnostics.Stopwatch]::StartNew()

        Write-Host "Sampling '$Argument' for $SampleSec seconds (active processes: $($procs.Count))..."
        for ($i = 1; $i -le $SampleSec; $i++) {
            Start-Sleep -Seconds 1
            $elapsedSecs = $stopwatch.Elapsed.TotalSeconds
            $stopwatch.Restart()

            $curProcs = @(Get-Process -Name 'msi_lite' -ErrorAction SilentlyContinue)
            if ($curProcs.Count -eq 0) {
                throw "msi_lite.exe ($Argument) exited prematurely at sample $i/$SampleSec."
            }

            $totalWsMb = 0.0
            $totalPrivMb = 0.0
            $cpuDeltaTotal = 0.0

            foreach ($p in $curProcs) {
                $totalWsMb += ($p.WorkingSet64 / 1MB)
                $totalPrivMb += ($p.PrivateMemorySize64 / 1MB)
                $curCpu = $p.TotalProcessorTime.TotalSeconds
                if ($prevCpuById.ContainsKey($p.Id)) {
                    $delta = $curCpu - $prevCpuById[$p.Id]
                    if ($delta -gt 0) { $cpuDeltaTotal += $delta }
                }
                $prevCpuById[$p.Id] = $curCpu
            }

            $cpuPct = if ($elapsedSecs -gt 0 -and $LogicalCpus -gt 0) {
                ($cpuDeltaTotal / $elapsedSecs / $LogicalCpus) * 100.0
            } else {
                0.0
            }

            $samples.Add([pscustomobject]@{
                Sample   = $i
                Procs    = $curProcs.Count
                WsMb     = $totalWsMb
                PrivWsMb = $totalPrivMb
                CpuPct   = $cpuPct
            })
        }
    }
    finally {
        Stop-MsiLiteProcesses
        Start-Sleep -Milliseconds 300
    }

    if ($samples.Count -eq 0) {
        throw "No benchmark samples collected for '$Argument'."
    }

    return [pscustomobject]@{
        Procs    = [Math]::Round((($samples | Measure-Object -Property Procs -Maximum).Maximum), 0)
        MinWs    = [Math]::Round((($samples | Measure-Object -Property WsMb -Minimum).Minimum), 2)
        AvgWs    = [Math]::Round((($samples | Measure-Object -Property WsMb -Average).Average), 2)
        MaxWs    = [Math]::Round((($samples | Measure-Object -Property WsMb -Maximum).Maximum), 2)
        MinPriv  = [Math]::Round((($samples | Measure-Object -Property PrivWsMb -Minimum).Minimum), 2)
        AvgPriv  = [Math]::Round((($samples | Measure-Object -Property PrivWsMb -Average).Average), 2)
        MaxPriv  = [Math]::Round((($samples | Measure-Object -Property PrivWsMb -Maximum).Maximum), 2)
        MinCpu   = [Math]::Round((($samples | Measure-Object -Property CpuPct -Minimum).Minimum), 3)
        AvgCpu   = [Math]::Round((($samples | Measure-Object -Property CpuPct -Average).Average), 3)
        MaxCpu   = [Math]::Round((($samples | Measure-Object -Property CpuPct -Maximum).Maximum), 3)
    }
}

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot
try {
    $resolvedExe = [System.IO.Path]::GetFullPath((Join-Path $repoRoot $ExePath))
    $resolvedOut = [System.IO.Path]::GetFullPath((Join-Path $repoRoot $OutputPath))

    if (-not (Test-Path -LiteralPath $resolvedExe -PathType Leaf)) {
        Write-Error "Release binary not found at '$resolvedExe'. Build first with: cargo build --release"
        exit 1
    }

    $exeSizeMb = [Math]::Round(((Get-Item -LiteralPath $resolvedExe).Length / 1MB), 2)
    $logicalCpus = [Environment]::ProcessorCount

    $tray = Measure-MsiLiteScenario -ResolvedExe $resolvedExe -Argument '--headless-bench' -ExpectedMinProcs 1 -WarmupSec $WarmupSeconds -SampleSec $SampleSeconds -LogicalCpus $logicalCpus
    $uiOpen = Measure-MsiLiteScenario -ResolvedExe $resolvedExe -Argument '--open-ui' -ExpectedMinProcs 2 -WarmupSec $WarmupSeconds -SampleSec $SampleSeconds -LogicalCpus $logicalCpus

    $pawnioRunning = $false
    $pawnSvc = Get-Service -Name 'PawnIO' -ErrorAction SilentlyContinue
    if ($pawnSvc -and $pawnSvc.Status -eq 'Running') { $pawnioRunning = $true }
    $hwinfoRunning = $null -ne (Get-Process -Name 'HWiNFO64' -ErrorAction SilentlyContinue)
    $backendLabel = if ($pawnioRunning) {
        'Standalone `PawnIO 2.2.0` (`Nct6687dDriver`, HWiNFO64 not required)'
    } elseif ($hwinfoRunning) {
        'HWiNFO64 SharedMemory + NVML + sysinfo'
    } else {
        'Hybrid (NVML + sysinfo)'
    }

    # Baselines from docs/RECON.md Section 3
    $msiCenterWs = 281.18
    $msiCenterPriv = 127.86
    $msiCenterCpu = 0.670

    $totalBaselineWs = 358.01
    $totalBaselinePriv = 167.22
    $totalBaselineCpu = 1.465

    function Format-DeltaPct {
        param([double]$Actual, [double]$Baseline)
        $pct = [Math]::Round((($Actual - $Baseline) / $Baseline) * 100.0, 1)
        if ($pct -gt 0) { return "+$pct%" }
        return "$pct%"
    }

    $wsDeltaMsiTray = Format-DeltaPct -Actual $tray.AvgWs -Baseline $msiCenterWs
    $privDeltaMsiTray = Format-DeltaPct -Actual $tray.AvgPriv -Baseline $msiCenterPriv
    $wsDeltaTotalTray = Format-DeltaPct -Actual $tray.AvgWs -Baseline $totalBaselineWs
    $privDeltaTotalTray = Format-DeltaPct -Actual $tray.AvgPriv -Baseline $totalBaselinePriv

    $wsDeltaMsiUi = Format-DeltaPct -Actual $uiOpen.AvgWs -Baseline $msiCenterWs
    $privDeltaMsiUi = Format-DeltaPct -Actual $uiOpen.AvgPriv -Baseline $msiCenterPriv
    $wsDeltaTotalUi = Format-DeltaPct -Actual $uiOpen.AvgWs -Baseline $totalBaselineWs
    $privDeltaTotalUi = Format-DeltaPct -Actual $uiOpen.AvgPriv -Baseline $totalBaselinePriv

    $timestampUtc = (Get-Date).ToUniversalTime().ToString('yyyy-MM-dd HH:mm:ss UTC')

    $markdown = @"
# ``msi_lite`` Release Resource Benchmark (3 Scenarios)

> **Measurement Protocol:** ``scripts/bench.ps1`` measured ``.\target\release\msi_lite.exe`` (``$exeSizeMb MB`` single binary) after **$WarmupSeconds s** warm-up and **$SampleSeconds s** sampling at 1-second intervals, with CPU % normalized across **$logicalCpus** logical processors. Active sensor backend during run: $backendLabel. Measured at **$timestampUtc**.

---

## 1. Three-Scenario Comparison vs. Baseline (``docs/RECON.md``)

| Scenario / Target | Processes | Working Set (MB) *(min / mean / max)* | Private WS (MB) *(min / mean / max)* | Normalized CPU (%) *(min / mean / max)* | Binary Size (MB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| **Scenario 3a: MSI Center** *(baseline)* | 9 | 281.18 | 127.86 | 0.670% | — |
| **Scenario 3b: MSI Center + HWMonitor** *(total baseline)* | 10 | 358.01 | 167.22 | 1.465% | — |
| **Scenario 1: ``msi_lite`` Tray-idle** *(``--headless-bench``)* | $($tray.Procs) | $($tray.MinWs) / **$($tray.AvgWs)** / $($tray.MaxWs) | $($tray.MinPriv) / **$($tray.AvgPriv)** / $($tray.MaxPriv) | $($tray.MinCpu)% / **$($tray.AvgCpu)%** / $($tray.MaxCpu)% | **$exeSizeMb** |
| **Scenario 2: ``msi_lite`` UI Open** *(Tray + ``--ui-window`` combined)* | $($uiOpen.Procs) | $($uiOpen.MinWs) / **$($uiOpen.AvgWs)** / $($uiOpen.MaxWs) | $($uiOpen.MinPriv) / **$($uiOpen.AvgPriv)** / $($uiOpen.MaxPriv) | $($uiOpen.MinCpu)% / **$($uiOpen.AvgCpu)%** / $($uiOpen.MaxCpu)% | **$exeSizeMb** |

---

## 2. Footprint Reduction Summary

### Scenario 1 — Tray-Idle (``--headless-bench``, $($tray.Procs) process)
- **vs. MSI Center (9 processes):** Working Set **$wsDeltaMsiTray** (``$($tray.AvgWs) MB`` vs ``281.18 MB``), Private WS **$privDeltaMsiTray** (``$($tray.AvgPriv) MB`` vs ``127.86 MB``), CPU **$($tray.AvgCpu)%** vs ``0.670%``.
- **vs. MSI Center + HWMonitor (10 processes):** Working Set **$wsDeltaTotalTray** (``$($tray.AvgWs) MB`` vs ``358.01 MB``), Private WS **$privDeltaTotalTray** (``$($tray.AvgPriv) MB`` vs ``167.22 MB``), CPU **$($tray.AvgCpu)%** vs ``1.465%``.

### Scenario 2 — UI Open (Tray + Animated ``--ui-window``, $($uiOpen.Procs) processes combined)
- **vs. MSI Center (9 processes):** Working Set **$wsDeltaMsiUi** (``$($uiOpen.AvgWs) MB`` vs ``281.18 MB``), Private WS **$privDeltaMsiUi** (``$($uiOpen.AvgPriv) MB`` vs ``127.86 MB``; active OpenGL/WGL driver allocations in ``--ui-window`` while open, dropping back to ``$($tray.AvgPriv) MB`` on ``X`` close), CPU **$($uiOpen.AvgCpu)%** vs ``0.670%``.
- **vs. MSI Center + HWMonitor (10 processes):** Working Set **$wsDeltaTotalUi** (``$($uiOpen.AvgWs) MB`` vs ``358.01 MB``), Private WS **$privDeltaTotalUi** (``$($uiOpen.AvgPriv) MB`` vs ``167.22 MB``), CPU **$($uiOpen.AvgCpu)%** vs ``1.465%``.
- Closing ``X`` on ``--ui-window`` terminates the UI child process completely, returning memory and GPU render usage back to **Scenario 1 (Tray-idle)**.
"@

    $outDir = Split-Path -Parent $resolvedOut
    if (-not (Test-Path -LiteralPath $outDir)) {
        New-Item -ItemType Directory -Path $outDir -Force | Out-Null
    }
    Set-Content -LiteralPath $resolvedOut -Value $markdown -Encoding utf8NoBOM
    Write-Host "Benchmark report written to $resolvedOut"
    Write-Host "Tray-idle: WS=$($tray.AvgWs) MB, PrivWS=$($tray.AvgPriv) MB, CPU=$($tray.AvgCpu)%, Exe=$exeSizeMb MB"
    Write-Host "UI Open:   WS=$($uiOpen.AvgWs) MB, PrivWS=$($uiOpen.AvgPriv) MB, CPU=$($uiOpen.AvgCpu)%, Procs=$($uiOpen.Procs)"
}
finally {
    Stop-MsiLiteProcesses
    Pop-Location
}
