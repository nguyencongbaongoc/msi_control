use msi_contracts::{ContractError, GpuBackend, GpuMetrics};
use nvml_wrapper::enum_wrappers::device::{Clock, TemperatureSensor};
use nvml_wrapper::error::NvmlError;
use nvml_wrapper::Nvml;

const BYTES_PER_MIB: u64 = 1024 * 1024;
const MILLIWATTS_PER_WATT: f32 = 1000.0;

/// NVIDIA GPU telemetry backend powered by `nvml-wrapper` (`nvml.dll`).
///
/// Initializes NVML once on construction (or on [`GpuBackend::reconnect`]) and
/// degrades gracefully to `None` when no NVIDIA GPU or `nvml.dll` is present.
#[derive(Debug)]
pub struct NvmlGpuBackend {
    nvml: Option<Nvml>,
    cached_name: Option<String>,
    ever_available: bool,
}

impl Default for NvmlGpuBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl NvmlGpuBackend {
    /// Initializes NVML and probes GPU index 0 once.
    ///
    /// Never panics or spawns external processes; if `nvml.dll` or an NVIDIA
    /// adapter is absent, GPU telemetry stays disabled until `reconnect()`.
    pub fn new() -> Self {
        let mut backend = Self {
            nvml: None,
            cached_name: None,
            ever_available: false,
        };
        if let Err(err) = backend.try_connect() {
            tracing::info!("NVML unavailable; GPU telemetry disabled: {err}");
        }
        backend
    }

    /// Returns `true` if NVML is initialized and device 0 was probed.
    pub fn is_available(&self) -> bool {
        self.nvml.is_some()
    }

    fn try_connect(&mut self) -> Result<(), NvmlError> {
        let nvml = Nvml::init()?;
        let device = nvml.device_by_index(0)?;
        let name = device.name().ok();
        self.cached_name = name;
        self.nvml = Some(nvml);
        self.ever_available = true;
        Ok(())
    }
}

impl GpuBackend for NvmlGpuBackend {
    fn read_gpu(&mut self) -> Option<GpuMetrics> {
        let nvml = self.nvml.as_ref()?;
        let device = match nvml.device_by_index(0) {
            Ok(dev) => dev,
            Err(err) => {
                tracing::warn!("NVML device 0 read failed: {err}");
                return None;
            }
        };

        let name = self
            .cached_name
            .clone()
            .or_else(|| device.name().ok())
            .unwrap_or_else(|| "NVIDIA GPU".to_string());

        let temp_c = device
            .temperature(TemperatureSensor::Gpu)
            .ok()
            .map(|t| t as f32);
        let utilization_pct = device.utilization_rates().ok().map(|u| u.gpu);
        let mem = device.memory_info().ok();
        let vram_used_mb = mem.as_ref().map(|m| m.used / BYTES_PER_MIB);
        let vram_total_mb = mem.as_ref().map(|m| m.total / BYTES_PER_MIB);
        let clock_mhz = device.clock_info(Clock::Graphics).ok();
        let power_w = device
            .power_usage()
            .ok()
            .map(|mw| mw as f32 / MILLIWATTS_PER_WATT);
        let fan_pct = device.fan_speed(0).ok();

        Some(GpuMetrics {
            name,
            temp_c,
            utilization_pct,
            vram_used_mb,
            vram_total_mb,
            clock_mhz,
            power_w,
            fan_pct,
            fan_rpm: None,
        })
    }

    fn reconnect(&mut self) -> Result<(), ContractError> {
        self.nvml = None;
        self.cached_name = None;

        match self.try_connect() {
            Ok(()) => {
                tracing::info!("NVML reconnected successfully");
                Ok(())
            }
            Err(NvmlError::LibloadingError(_)) if !self.ever_available => {
                tracing::debug!("NVML library absent on reconnect; keeping GPU telemetry disabled");
                Ok(())
            }
            Err(err) if !self.ever_available => {
                tracing::debug!("No NVIDIA GPU on reconnect: {err}");
                Ok(())
            }
            Err(err) => Err(ContractError::Backend(format!(
                "NVML reconnect failed: {err}"
            ))),
        }
    }
}
