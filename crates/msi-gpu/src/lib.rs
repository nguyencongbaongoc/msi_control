pub mod nvml;
pub mod system;

pub use nvml::NvmlGpuBackend;
pub use system::SystemMonitor;

use msi_contracts::{GpuBackend, GpuMetrics};

/// No-op GPU backend for tests or headless environments without NVML.
#[derive(Debug, Default)]
pub struct StubGpuBackend;

impl GpuBackend for StubGpuBackend {
    fn read_gpu(&mut self) -> Option<GpuMetrics> {
        None
    }
}
