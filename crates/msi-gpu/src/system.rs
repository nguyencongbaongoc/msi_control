use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};

const BYTES_PER_MIB: u64 = 1024 * 1024;

/// Lightweight host CPU and RAM monitor built on `sysinfo`.
///
/// Reuses a single `System` instance and refreshes only CPU usage and RAM
/// (never scanning processes, disks, or networks).
pub struct SystemMonitor {
    system: Option<System>,
    cpu_refresh: CpuRefreshKind,
    mem_refresh: MemoryRefreshKind,
}

impl std::fmt::Debug for SystemMonitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SystemMonitor")
            .field("initialized", &self.system.is_some())
            .finish()
    }
}

impl Default for SystemMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemMonitor {
    /// Initializes a minimal `sysinfo::System` tracking only CPU usage and RAM.
    pub fn new() -> Self {
        let cpu_refresh = CpuRefreshKind::nothing().with_usage();
        let mem_refresh = MemoryRefreshKind::nothing().with_ram();
        let refresh = RefreshKind::nothing()
            .with_cpu(cpu_refresh)
            .with_memory(mem_refresh);

        let system = match System::new_with_specifics(refresh) {
            Ok(sys) => Some(sys),
            Err(err) => {
                tracing::warn!("sysinfo initialization failed: {err}");
                None
            }
        };

        Self {
            system,
            cpu_refresh,
            mem_refresh,
        }
    }

    /// Refreshes CPU usage and RAM and returns `(cpu_usage_pct, ram_used_mb, ram_total_mb)`.
    pub fn sample(&mut self) -> (f32, u64, u64) {
        let Some(system) = self.system.as_mut() else {
            return (0.0, 0, 0);
        };

        system.refresh_cpu_specifics(self.cpu_refresh);
        system.refresh_memory_specifics(self.mem_refresh);

        let cpu_usage = system.global_cpu_usage();
        let cpu_usage_pct = if cpu_usage.is_finite() {
            cpu_usage.clamp(0.0, 100.0)
        } else {
            0.0
        };
        let ram_used_mb = system.used_memory() / BYTES_PER_MIB;
        let ram_total_mb = system.total_memory() / BYTES_PER_MIB;

        (cpu_usage_pct, ram_used_mb, ram_total_mb)
    }
}
