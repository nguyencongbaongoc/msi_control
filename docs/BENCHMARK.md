# `msi_lite` Release Resource Benchmark (3 Scenarios)

> **Measurement Protocol:** `scripts/bench.ps1` measured `.\target\release\msi_lite.exe` (`10.05 MB` single binary) after **5 s** warm-up and **30 s** sampling at 1-second intervals, with CPU % normalized across **12** logical processors. Active sensor backend during run: Standalone `PawnIO 2.2.0` (`Nct6687dDriver`, HWiNFO64 not required). Measured at **2026-12-18 00:13:26 UTC**.

---

## 1. Three-Scenario Comparison vs. Baseline (`docs/RECON.md`)

| Scenario / Target | Processes | Working Set (MB) *(min / mean / max)* | Private WS (MB) *(min / mean / max)* | Normalized CPU (%) *(min / mean / max)* | Binary Size (MB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| **Scenario 3a: MSI Center** *(baseline)* | 9 | 281.18 | 127.86 | 0.670% | — |
| **Scenario 3b: MSI Center + HWMonitor** *(total baseline)* | 10 | 358.01 | 167.22 | 1.465% | — |
| **Scenario 1: `msi_lite` Tray-idle** *(`--headless-bench`)* | 1 | 41.38 / **41.39** / 41.43 | 30.32 / **30.33** / 30.38 | 0% / **0.013%** / 0.129% | **10.05** |
| **Scenario 2: `msi_lite` UI Open** *(Tray + `--ui-window` combined)* | 2 | 154.36 / **155.1** / 155.63 | 157.28 / **158.45** / 159.85 | 0% / **0.314%** / 1.038% | **10.05** |

---

## 2. Footprint Reduction Summary

### Scenario 1 — Tray-Idle (`--headless-bench`, 1 process)
- **vs. MSI Center (9 processes):** Working Set **-85.3%** (`41.39 MB` vs `281.18 MB`), Private WS **-76.3%** (`30.33 MB` vs `127.86 MB`), CPU **0.013%** vs `0.670%`.
- **vs. MSI Center + HWMonitor (10 processes):** Working Set **-88.4%** (`41.39 MB` vs `358.01 MB`), Private WS **-81.9%** (`30.33 MB` vs `167.22 MB`), CPU **0.013%** vs `1.465%`.

### Scenario 2 — UI Open (Tray + Animated `--ui-window`, 2 processes combined)
- **vs. MSI Center (9 processes):** Working Set **-44.8%** (`155.1 MB` vs `281.18 MB`), Private WS **+23.9%** (`158.45 MB` vs `127.86 MB`; active OpenGL/WGL driver allocations in `--ui-window` while open, dropping back to `30.33 MB` on `X` close), CPU **0.314%** vs `0.670%`.
- **vs. MSI Center + HWMonitor (10 processes):** Working Set **-56.7%** (`155.1 MB` vs `358.01 MB`), Private WS **-5.2%** (`158.45 MB` vs `167.22 MB`), CPU **0.314%** vs `1.465%`.
- Closing `X` on `--ui-window` terminates the UI child process completely, returning memory and GPU render usage back to **Scenario 1 (Tray-idle)**.
