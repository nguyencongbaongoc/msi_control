<#
.SYNOPSIS
    Benchmarks release `msi_lite.exe --headless-bench` memory and CPU usage and writes `docs/BENCHMARK.md`.

.DESCRIPTION
    1. Verifies `.\target\release\msi_lite.exe` exists.
    2. Launches `msi_lite.exe --headless-bench`, waits 5 seconds warm-up, then samples
       WorkingSet64, PrivateMemorySize64, and CPU delta (normalized by ProcessorCount)
       over 30 seconds at 1-second intervals.
    3. Records binary size in MB, stops the process cleanly, and writes `docs/BENCHMARK.md`
       comparing `msi_lite` against the read-only baseline from `docs/RECON.md`.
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

    Write-Host "Starting benchmark: $resolvedExe --headless-bench (Logical CPUs: $logicalCpus)"
    $proc = Start-Process -FilePath $resolvedExe -ArgumentList '--headless-bench' -PassThru -WindowStyle Hidden

    try {
        Write-Host "Warming up for $WarmupSeconds seconds..."
        Start-Sleep -Seconds $WarmupSeconds

        $proc.Refresh()
        if ($proc.HasExited) {
            throw "msi_lite.exe exited prematurely during warm-up with code $($proc.ExitCode)."
        }

        $samples = [System.Collections.Generic.List[pscustomobject]]::new()
        $prevCpuTime = $proc.TotalProcessorTime
        $stopwatch = [System.Diagnostics.Stopwatch]::StartNew()

        Write-Host "Sampling for $SampleSeconds seconds (1-second intervals)..."
        for ($i = 1; $i -le $SampleSeconds; $i++) {
            Start-Sleep -Seconds 1
            $elapsedSecs = $stopwatch.Elapsed.TotalSeconds
            $stopwatch.Restart()

            $proc.Refresh()
            if ($proc.HasExited) {
                throw "msi_lite.exe exited prematurely at sample $i/$SampleSeconds with code $($proc.ExitCode)."
            }

            $curCpuTime = $proc.TotalProcessorTime
            $cpuDeltaSecs = ($curCpuTime - $prevCpuTime).TotalSeconds
            $prevCpuTime = $curCpuTime

            $cpuPct = if ($elapsedSecs -gt 0 -and $logicalCpus -gt 0) {
                ($cpuDeltaSecs / $elapsedSecs / $logicalCpus) * 100.0
            } else {
                0.0
            }

            $wsMb = $proc.WorkingSet64 / 1MB
            $privWsMb = $proc.PrivateMemorySize64 / 1MB

            $samples.Add([pscustomobject]@{
                Sample     = $i
                WsMb       = $wsMb
                PrivWsMb   = $privWsMb
                CpuPct     = $cpuPct
            })
        }
    }
    finally {
        if ($null -ne $proc -and -not $proc.HasExited) {
            Write-Host "Stopping benchmark process (PID $($proc.Id))..."
            try {
                $null = $proc.CloseMainWindow()
                if (-not $proc.WaitForExit(3000)) {
                    Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
                    $proc.WaitForExit(3000) | Out-Null
                }
            }
            catch {
                Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
            }
        }
    }

    if ($samples.Count -eq 0) {
        throw 'No benchmark samples were collected.'
    }

    $minWs = [Math]::Round((($samples | Measure-Object -Property WsMb -Minimum).Minimum), 2)
    $avgWs = [Math]::Round((($samples | Measure-Object -Property WsMb -Average).Average), 2)
    $maxWs = [Math]::Round((($samples | Measure-Object -Property WsMb -Maximum).Maximum), 2)
    $minPriv = [Math]::Round((($samples | Measure-Object -Property PrivWsMb -Minimum).Minimum), 2)
    $avgPriv = [Math]::Round((($samples | Measure-Object -Property PrivWsMb -Average).Average), 2)
    $maxPriv = [Math]::Round((($samples | Measure-Object -Property PrivWsMb -Maximum).Maximum), 2)
    $minCpu = [Math]::Round((($samples | Measure-Object -Property CpuPct -Minimum).Minimum), 3)
    $avgCpu = [Math]::Round((($samples | Measure-Object -Property CpuPct -Average).Average), 3)
    $maxCpu = [Math]::Round((($samples | Measure-Object -Property CpuPct -Maximum).Maximum), 3)

    # Baselines from docs/RECON.md Section 3
    $msiCenterWs = 281.18
    $msiCenterPriv = 127.86
    $msiCenterCpu = 0.670

    $totalBaselineWs = 358.01
    $totalBaselinePriv = 167.22
    $totalBaselineCpu = 1.465

    $wsReductionVsMsi = [Math]::Round((1.0 - ($avgWs / $msiCenterWs)) * 100.0, 1)
    $privReductionVsMsi = [Math]::Round((1.0 - ($avgPriv / $msiCenterPriv)) * 100.0, 1)
    $wsReductionVsTotal = [Math]::Round((1.0 - ($avgWs / $totalBaselineWs)) * 100.0, 1)
    $privReductionVsTotal = [Math]::Round((1.0 - ($avgPriv / $totalBaselinePriv)) * 100.0, 1)

    $timestampUtc = (Get-Date).ToUniversalTime().ToString('yyyy-MM-dd HH:mm:ss UTC')

    $markdown = @'
# `msi_lite` Release Resource Benchmark

> **Measurement Protocol:** `scripts/bench.ps1` launched `.\target\release\msi_lite.exe --headless-bench`, waited **__WARMUP__ s** warm-up, then sampled **__SAMPLE__ s** at 1-second intervals (`WorkingSet64`, `PrivateMemorySize64`, and CPU % normalized across **__CPUS__** logical processors). Measured at **__TIMESTAMP__**.

---

## 1. Summary Comparison vs. Baseline (`docs/RECON.md`)

| Target | Processes | Working Set (MB) | Private WS (MB) | Normalized CPU (%) | Binary Size (MB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| **MSI Center Subtotal** *(baseline)* | 9 | 281.18 | 127.86 | 0.670% | — |
| **MSI Center + HWMonitor** *(total baseline)* | 10 | 358.01 | 167.22 | 1.465% | — |
| **`msi_lite --headless-bench`** *(min)* | 1 | __MIN_WS__ | __MIN_PRIV__ | __MIN_CPU__% | __EXE_MB__ |
| **`msi_lite --headless-bench`** *(mean)* | 1 | **__AVG_WS__** | **__AVG_PRIV__** | **__AVG_CPU__%** | **__EXE_MB__** |
| **`msi_lite --headless-bench`** *(peak)* | 1 | __MAX_WS__ | __MAX_PRIV__ | __MAX_CPU__% | __EXE_MB__ |

---

## 2. Footprint Reduction

- **vs. MSI Center (9 processes):**
  - Working Set reduction: **__WS_RED_MSI__%** (`__AVG_WS__ MB` vs `281.18 MB`)
  - Private WS reduction: **__PRIV_RED_MSI__%** (`__AVG_PRIV__ MB` vs `127.86 MB`)
  - CPU delta: **__AVG_CPU__%** vs `0.670%`
- **vs. MSI Center + HWMonitor (10 processes):**
  - Working Set reduction: **__WS_RED_TOTAL__%** (`__AVG_WS__ MB` vs `358.01 MB`)
  - Private WS reduction: **__PRIV_RED_TOTAL__%** (`__AVG_PRIV__ MB` vs `167.22 MB`)
  - CPU delta: **__AVG_CPU__%** vs `1.465%`
'@
    $replacements = @{
        '__WARMUP__'       = "$WarmupSeconds"
        '__SAMPLE__'       = "$SampleSeconds"
        '__CPUS__'         = "$logicalCpus"
        '__TIMESTAMP__'    = $timestampUtc
        '__MIN_WS__'       = "$minWs"
        '__MIN_PRIV__'     = "$minPriv"
        '__MIN_CPU__'      = "$minCpu"
        '__AVG_WS__'       = "$avgWs"
        '__AVG_PRIV__'     = "$avgPriv"
        '__AVG_CPU__'      = "$avgCpu"
        '__MAX_WS__'       = "$maxWs"
        '__MAX_PRIV__'     = "$maxPriv"
        '__MAX_CPU__'      = "$maxCpu"
        '__EXE_MB__'       = "$exeSizeMb"
        '__WS_RED_MSI__'   = "$wsReductionVsMsi"
        '__PRIV_RED_MSI__' = "$privReductionVsMsi"
        '__WS_RED_TOTAL__' = "$wsReductionVsTotal"
        '__PRIV_RED_TOTAL__' = "$privReductionVsTotal"
    }
    foreach ($key in $replacements.Keys) {
        $markdown = $markdown.Replace($key, $replacements[$key])
    }

    $outDir = Split-Path -Parent $resolvedOut
    if (-not (Test-Path -LiteralPath $outDir)) {
        New-Item -ItemType Directory -Path $outDir -Force | Out-Null
    }
    Set-Content -LiteralPath $resolvedOut -Value $markdown -Encoding utf8NoBOM
    Write-Host "Benchmark report written to $resolvedOut"
    Write-Host "Summary: WS=$avgWs MB (min $minWs / max $maxWs MB), PrivWS=$avgPriv MB (min $minPriv / max $maxPriv MB), CPU=$avgCpu% (min $minCpu / max $maxCpu%), Exe=$exeSizeMb MB"
}
finally {
    Pop-Location
}
