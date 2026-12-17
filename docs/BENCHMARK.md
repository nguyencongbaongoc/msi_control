# `msi_lite` Release Resource Benchmark

> **Measurement Protocol:** `scripts/bench.ps1` launched `.\target\release\msi_lite.exe --headless-bench`, waited **5 s** warm-up, then sampled **30 s** at 1-second intervals (`WorkingSet64`, `PrivateMemorySize64`, and CPU % normalized across **12** logical processors). Measured at **2026-12-17 18:51:40 UTC**.

---

## 1. Summary Comparison vs. Baseline (`docs/RECON.md`)

| Target | Processes | Working Set (MB) | Private WS (MB) | Normalized CPU (%) | Binary Size (MB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| **MSI Center Subtotal** *(baseline)* | 9 | 281.18 | 127.86 | 0.670% | — |
| **MSI Center + HWMonitor** *(total baseline)* | 10 | 358.01 | 167.22 | 1.465% | — |
| **`msi_lite --headless-bench`** *(min)* | 1 | 43.46 | 30.52 | 0% | 9.56 |
| **`msi_lite --headless-bench`** *(mean)* | 1 | **43.58** | **31.09** | **0.026%** | **9.56** |
| **`msi_lite --headless-bench`** *(peak)* | 1 | 43.64 | 31.21 | 0.26% | 9.56 |

---

## 2. Footprint Reduction

- **vs. MSI Center (9 processes):**
  - Working Set reduction: **84.5%** (`43.58 MB` vs `281.18 MB`)
  - Private WS reduction: **75.7%** (`31.09 MB` vs `127.86 MB`)
  - CPU delta: **0.026%** vs `0.670%`
- **vs. MSI Center + HWMonitor (10 processes):**
  - Working Set reduction: **87.8%** (`43.58 MB` vs `358.01 MB`)
  - Private WS reduction: **81.4%** (`31.09 MB` vs `167.22 MB`)
  - CPU delta: **0.026%** vs `1.465%`
