# `msi_lite` Release Resource Benchmark (3 Scenarios)

> **Measurement Protocol:** `scripts/bench.ps1` measured `.\target\release\msi_lite.exe` (`10.22 MB` single binary) after **5 s** warm-up and **30 s** sampling at 1-second intervals, with CPU % normalized across **12** logical processors. Active sensor backend during run: Standalone `PawnIO 2.2.0` (`Nct6687dDriver`, HWiNFO64 not required). Measured at **2026-12-18 15:50:06 UTC**.

---

## 1. Three-Scenario Comparison vs. Baseline (`docs/RECON.md`)

| Scenario / Target | Processes | Working Set (MB) *(min / mean / max)* | Private WS (MB) *(min / mean / max)* | Normalized CPU (%) *(min / mean / max)* | Binary Size (MB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| **Scenario 3a: MSI Center** *(baseline)* | 9 | 281.18 | 127.86 | 0.670% | — |
| **Scenario 3b: MSI Center + HWMonitor** *(total baseline)* | 10 | 358.01 | 167.22 | 1.465% | — |
| **Scenario 1: `msi_lite` Tray-idle** *(`--headless-bench`)* | 1 | 43.93 / **43.95** / 44.03 | 31.11 / **31.11** / 31.11 | 0% / **0.03%** / 0.258% | **10.22** |
| **Scenario 2: `msi_lite` UI Open** *(Tray + `--ui-window` combined)* | 2 | 157.3 / **158.41** / 158.95 | 156.55 / **158.24** / 160.42 | 0.128% / **0.494%** / 1.685% | **10.22** |

---

## 2. Footprint Reduction Summary

### Scenario 1 — Tray-Idle (`--headless-bench`, 1 process)
- **vs. MSI Center (9 processes):** Working Set **-84.4%** (`43.95 MB` vs `281.18 MB`), Private WS **-75.7%** (`31.11 MB` vs `127.86 MB`), CPU **0.03%** vs `0.670%`.
- **vs. MSI Center + HWMonitor (10 processes):** Working Set **-87.7%** (`43.95 MB` vs `358.01 MB`), Private WS **-81.4%** (`31.11 MB` vs `167.22 MB`), CPU **0.03%** vs `1.465%`.

### Scenario 2 — UI Open (Tray + Animated `--ui-window`, 2 processes combined)
- **vs. MSI Center (9 processes):** Working Set **-43.7%** (`158.41 MB` vs `281.18 MB`), Private WS **+23.8%** (`158.24 MB` vs `127.86 MB`; active OpenGL/WGL driver allocations in `--ui-window` while open, dropping back to `31.11 MB` on `X` close), CPU **0.494%** vs `0.670%`.
- **vs. MSI Center + HWMonitor (10 processes):** Working Set **-55.8%** (`158.41 MB` vs `358.01 MB`), Private WS **-5.4%** (`158.24 MB` vs `167.22 MB`), CPU **0.494%** vs `1.465%`.
- Closing `X` on `--ui-window` terminates the UI child process completely, returning memory and GPU render usage back to **Scenario 1 (Tray-idle)**.
