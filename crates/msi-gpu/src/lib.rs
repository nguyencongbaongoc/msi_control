use msi_contracts::{GpuBackend, GpuMetrics};

#[derive(Debug, Default)]
pub struct StubGpuBackend;

impl GpuBackend for StubGpuBackend {
    fn read_gpu(&mut self) -> Option<GpuMetrics> {
        None
    }
}
