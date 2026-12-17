//! Read-only Windows hardware sensor probes and `CompositeSensorBackend`.
//!
//! Tiered probe order:
//! 1. Tier 2 Shared Memory (`Global\HWiNFO_SENS_SM2`, `MAHMSharedMemory`) via read-only `OpenFileMappingW`.
//! 2. Tier 3 WMI (`root\LibreHardwareMonitor`, `root\OpenHardwareMonitor`, `root\WMI`) via Win32 COM (`IWbemLocator`).
//! 3. Tier 3 PawnIO availability check (read-only SCM / registry / directory probe).
//! 4. Graceful degradation to `BackendKind::Hybrid` (zero-crash on driverless hosts or CI).

use msi_contracts::{BackendKind, ContractError, FanReading, SensorBackend, SensorSample};
use std::time::{Duration, Instant};

/// Read-only status of the optional signed `PawnIO` driver on Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PawnIoStatus {
    pub service_present: bool,
    pub dir_present: bool,
    pub device_accessible: bool,
    pub note: String,
}

/// Probes whether `PawnIO` is installed/running on this system without modifying anything.
#[cfg(windows)]
pub fn probe_pawnio_availability() -> PawnIoStatus {
    use windows::core::w;
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
    };
    use windows::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT,
        SERVICE_QUERY_STATUS,
    };

    let dir_present = std::path::Path::new(r"C:\Program Files\PawnIO").exists();

    let mut service_present = false;
    // SAFETY: Read-only SCM query; handles are closed before return.
    unsafe {
        if let Ok(scm) = OpenSCManagerW(None, None, SC_MANAGER_CONNECT) {
            if let Ok(svc) = OpenServiceW(scm, w!("PawnIO"), SERVICE_QUERY_STATUS) {
                service_present = true;
                let _ = CloseServiceHandle(svc);
            }
            let _ = CloseServiceHandle(scm);
        }
        if !service_present {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                w!(r"SYSTEM\CurrentControlSet\Services\PawnIO"),
                Some(0),
                KEY_READ,
                &mut hkey,
            )
            .is_ok()
            {
                service_present = true;
                let _ = RegCloseKey(hkey);
            }
        }
    }

    let mut device_accessible = false;
    // SAFETY: Read-only CreateFileW probe on optional PawnIO device path; closed immediately.
    unsafe {
        if let Ok(handle) = CreateFileW(
            w!(r"\\.\PawnIO"),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) {
            device_accessible = true;
            let _ = CloseHandle(handle);
        }
    }

    let note = if device_accessible {
        "PawnIO device accessible (read-only probe)".to_string()
    } else if service_present || dir_present {
        "PawnIO installed but device inactive".to_string()
    } else {
        "PawnIO absent".to_string()
    };

    PawnIoStatus {
        service_present,
        dir_present,
        device_accessible,
        note,
    }
}

#[cfg(not(windows))]
pub fn probe_pawnio_availability() -> PawnIoStatus {
    PawnIoStatus {
        service_present: false,
        dir_present: false,
        device_accessible: false,
        note: "PawnIO probe unsupported on non-Windows".to_string(),
    }
}

#[cfg(windows)]
mod win_shm {
    use super::{FanReading, SensorSample};
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Memory::{
        MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, VirtualQuery, FILE_MAP_READ,
        MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS,
    };

    /// RAII wrapper around a read-only Win32 file mapping view.
    struct ReadOnlyShmMapping {
        handle: HANDLE,
        view: MEMORY_MAPPED_VIEW_ADDRESS,
        len: usize,
    }

    impl ReadOnlyShmMapping {
        fn open(name: &str) -> Option<Self> {
            let wide: Vec<u16> = OsStr::new(name)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            // SAFETY: Read-only OpenFileMappingW + MapViewOfFile; VirtualQuery queries region size
            // of the successfully mapped view, and Drop unmaps & closes the handle.
            unsafe {
                let handle = OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(wide.as_ptr())).ok()?;
                let view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0);
                if view.Value.is_null() {
                    let _ = CloseHandle(handle);
                    return None;
                }
                let mut mbi = MEMORY_BASIC_INFORMATION::default();
                let queried = VirtualQuery(
                    Some(view.Value as *const core::ffi::c_void),
                    &mut mbi,
                    core::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
                );
                if queried == 0 || mbi.RegionSize == 0 {
                    let _ = UnmapViewOfFile(view);
                    let _ = CloseHandle(handle);
                    return None;
                }
                Some(Self {
                    handle,
                    view,
                    len: mbi.RegionSize,
                })
            }
        }

        fn as_bytes(&self) -> &[u8] {
            // SAFETY: `view.Value` is valid for `self.len` bytes (returned by VirtualQuery)
            // and mapped read-only for the lifetime of `&self`.
            unsafe { core::slice::from_raw_parts(self.view.Value as *const u8, self.len) }
        }
    }

    impl Drop for ReadOnlyShmMapping {
        fn drop(&mut self) {
            // SAFETY: Both view and handle were created by MapViewOfFile / OpenFileMappingW.
            unsafe {
                let _ = UnmapViewOfFile(self.view);
                let _ = CloseHandle(self.handle);
            }
        }
    }

    fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
        let bytes: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes))
    }

    fn read_f32_le(buf: &[u8], off: usize) -> Option<f32> {
        let bytes: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
        Some(f32::from_le_bytes(bytes))
    }

    fn read_f64_le(buf: &[u8], off: usize) -> Option<f64> {
        let bytes: [u8; 8] = buf.get(off..off + 8)?.try_into().ok()?;
        Some(f64::from_le_bytes(bytes))
    }

    fn read_cstr_lossy(buf: &[u8]) -> String {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).trim().to_string()
    }

    /// Probes HWiNFO64 Shared Memory v2 (`Global\HWiNFO_SENS_SM2` / `HWiNFO_SENS_SM2`).
    pub fn probe_hwinfo_shm() -> Option<SensorSample> {
        let mapping = ReadOnlyShmMapping::open(r"Global\HWiNFO_SENS_SM2")
            .or_else(|| ReadOnlyShmMapping::open("HWiNFO_SENS_SM2"))?;
        let data = mapping.as_bytes();
        if data.len() < 44 {
            return None;
        }

        let sig = read_u32_le(data, 0)?;
        // "HWiS" (0x53695748 LE) or "SiWH"
        if sig != 0x5369_5748 && sig != u32::from_le_bytes(*b"HWiS") {
            return None;
        }

        let reading_offset = read_u32_le(data, 32)? as usize;
        let reading_size = read_u32_le(data, 36)? as usize;
        let reading_count = read_u32_le(data, 40)? as usize;
        if reading_size < 0x124 || reading_count == 0 {
            return None;
        }

        let mut cpu_temp_c: Option<f32> = None;
        let mut mobo_temp_c: Option<f32> = None;
        let mut fan_rpm = Vec::new();
        let mut fan_idx: u8 = 1;

        let max_count = reading_count.min(2048);
        for i in 0..max_count {
            let start = reading_offset.checked_add(i.checked_mul(reading_size)?)?;
            let elem = data.get(start..start + reading_size)?;
            let reading_type = read_u32_le(elem, 0)?;
            let label_orig = read_cstr_lossy(elem.get(12..140)?);
            let label_user = read_cstr_lossy(elem.get(140..268)?);
            let label = if label_user.is_empty() {
                label_orig
            } else {
                label_user
            };
            let val = read_f64_le(elem, 0x11C)?;
            if !val.is_finite() {
                continue;
            }
            let lower = label.to_ascii_lowercase();

            match reading_type {
                // SENSOR_TYPE_TEMP = 1
                1 => {
                    let temp = val as f32;
                    if !(0.0..=130.0).contains(&temp) {
                        continue;
                    }
                    if cpu_temp_c.is_none()
                        && (lower.contains("cpu package")
                            || lower.contains("core max")
                            || lower == "cpu"
                            || lower.contains("cpu (tctl"))
                    {
                        cpu_temp_c = Some(temp);
                    } else if mobo_temp_c.is_none()
                        && (lower.contains("motherboard")
                            || lower.contains("system")
                            || lower.contains("pch"))
                    {
                        mobo_temp_c = Some(temp);
                    }
                }
                // SENSOR_TYPE_FAN = 3
                3 if (0.0..=15_000.0).contains(&val) => {
                    fan_rpm.push(FanReading {
                        channel: fan_idx,
                        label,
                        rpm: val.round() as u32,
                        duty_pct: None,
                    });
                    fan_idx = fan_idx.saturating_add(1);
                }
                _ => {}
            }
        }

        if cpu_temp_c.is_some() || mobo_temp_c.is_some() || !fan_rpm.is_empty() {
            Some(SensorSample {
                cpu_temp_c,
                mobo_temp_c,
                fan_rpm,
                status_note: Some("HWiNFO64 SharedMemory (read-only)".to_string()),
            })
        } else {
            None
        }
    }

    /// Probes MSI Afterburner Shared Memory (`MAHMSharedMemory` / `Global\MAHMSharedMemory`).
    pub fn probe_afterburner_shm() -> Option<SensorSample> {
        let mapping = ReadOnlyShmMapping::open("MAHMSharedMemory")
            .or_else(|| ReadOnlyShmMapping::open(r"Global\MAHMSharedMemory"))?;
        let data = mapping.as_bytes();
        if data.len() < 32 {
            return None;
        }

        let sig = read_u32_le(data, 0)?;
        if sig != 0x4D41_484D && sig != u32::from_le_bytes(*b"MAHM") {
            return None;
        }

        let header_size = read_u32_le(data, 8)? as usize;
        let num_entries = read_u32_le(data, 12)? as usize;
        let entry_size = read_u32_le(data, 16)? as usize;
        if header_size < 24 || entry_size < 0x518 || num_entries == 0 {
            return None;
        }

        let mut cpu_temp_c: Option<f32> = None;
        let mut fan_rpm = Vec::new();
        let mut fan_idx: u8 = 1;

        for i in 0..num_entries.min(512) {
            let start = header_size.checked_add(i.checked_mul(entry_size)?)?;
            let entry = data.get(start..start + entry_size)?;
            let name = read_cstr_lossy(entry.get(0..260)?);
            let units = read_cstr_lossy(entry.get(260..520)?);
            let val = read_f32_le(entry, 0x514)?;
            if !val.is_finite() || val.abs() > 1_000_000.0 {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            let unit_lower = units.to_ascii_lowercase();

            if cpu_temp_c.is_none() && lower.contains("cpu") && lower.contains("temp") {
                if (0.0..=130.0).contains(&val) {
                    cpu_temp_c = Some(val);
                }
            } else if (lower.contains("fan") || unit_lower.contains("rpm"))
                && unit_lower.contains("rpm")
                && (0.0..=15_000.0).contains(&val)
            {
                fan_rpm.push(FanReading {
                    channel: fan_idx,
                    label: name,
                    rpm: val.round() as u32,
                    duty_pct: None,
                });
                fan_idx = fan_idx.saturating_add(1);
            }
        }

        if cpu_temp_c.is_some() || !fan_rpm.is_empty() {
            Some(SensorSample {
                cpu_temp_c,
                mobo_temp_c: None,
                fan_rpm,
                status_note: Some("MSI Afterburner MAHMSharedMemory (read-only)".to_string()),
            })
        } else {
            None
        }
    }

    pub fn probe_shared_memory() -> Option<SensorSample> {
        probe_hwinfo_shm().or_else(probe_afterburner_shm)
    }
}

#[cfg(windows)]
mod win_wmi {
    use super::{FanReading, SensorSample};
    use windows::core::BSTR;
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
    };
    use windows::Win32::System::Variant::{
        VariantClear, VARIANT, VT_BSTR, VT_I4, VT_R4, VT_R8, VT_UI4,
    };
    use windows::Win32::System::Wmi::{
        IWbemClassObject, IWbemLocator, WbemLocator, WBEM_FLAG_FORWARD_ONLY,
        WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE,
    };

    struct ComGuard {
        should_uninit: bool,
    }

    impl ComGuard {
        fn init() -> Option<Self> {
            // SAFETY: Initializes COM on current thread; balances with CoUninitialize only if S_OK/S_FALSE.
            unsafe {
                let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
                if hr.is_ok() {
                    Some(Self {
                        should_uninit: true,
                    })
                } else if hr == RPC_E_CHANGED_MODE {
                    Some(Self {
                        should_uninit: false,
                    })
                } else {
                    None
                }
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                // SAFETY: Paired with successful CoInitializeEx in ComGuard::init.
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    struct VariantGuard(VARIANT);

    impl VariantGuard {
        fn new() -> Self {
            Self(VARIANT::default())
        }
    }

    impl Drop for VariantGuard {
        fn drop(&mut self) {
            // SAFETY: VariantClear releases any BSTR/interface owned by the VARIANT.
            unsafe {
                let _ = VariantClear(&mut self.0);
            }
        }
    }

    fn get_string_prop(obj: &IWbemClassObject, prop: &str) -> Option<String> {
        let mut var = VariantGuard::new();
        let name = BSTR::from(prop);
        // SAFETY: IWbemClassObject::Get writes into our VARIANT, which VariantGuard clears on drop.
        unsafe {
            obj.Get(&name, 0, &mut var.0, None, None).ok()?;
            let raw = &*var.0.Anonymous.Anonymous;
            if raw.vt != VT_BSTR {
                return None;
            }
            Some((*raw.Anonymous.bstrVal).to_string())
        }
    }

    fn get_f32_prop(obj: &IWbemClassObject, prop: &str) -> Option<f32> {
        let mut var = VariantGuard::new();
        let name = BSTR::from(prop);
        // SAFETY: Reads numeric VARIANT fields matching the vt discriminant.
        unsafe {
            obj.Get(&name, 0, &mut var.0, None, None).ok()?;
            let raw = &*var.0.Anonymous.Anonymous;
            let vt = raw.vt;
            if vt == VT_R4 {
                Some(raw.Anonymous.fltVal)
            } else if vt == VT_R8 {
                Some(raw.Anonymous.dblVal as f32)
            } else if vt == VT_I4 {
                Some(raw.Anonymous.lVal as f32)
            } else if vt == VT_UI4 {
                Some(raw.Anonymous.ulVal as f32)
            } else if vt == VT_BSTR {
                (*raw.Anonymous.bstrVal)
                    .to_string()
                    .trim()
                    .parse::<f32>()
                    .ok()
            } else {
                None
            }
        }
    }

    fn query_lhm_namespace(namespace: &str, label: &str) -> Option<SensorSample> {
        let _com = ComGuard::init()?;
        // SAFETY: Read-only WMI COM query via IWbemLocator + ExecQuery.
        unsafe {
            let locator: IWbemLocator =
                CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
            let ns = BSTR::from(namespace);
            let services = locator
                .ConnectServer(&ns, &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None)
                .ok()?;

            let _ = CoSetProxyBlanket(
                &services,
                10, // RPC_C_AUTHN_WINNT
                0,  // RPC_C_AUTHZ_NONE
                None,
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            );

            let enumerator = services
                .ExecQuery(
                    &BSTR::from("WQL"),
                    &BSTR::from("SELECT Name, SensorType, Value FROM Sensor"),
                    WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                    None,
                )
                .ok()?;

            let mut cpu_temp_c: Option<f32> = None;
            let mut mobo_temp_c: Option<f32> = None;
            let mut fan_rpm = Vec::new();
            let mut fan_idx: u8 = 1;

            loop {
                let mut objs: [Option<IWbemClassObject>; 1] = [None];
                let mut returned = 0u32;
                let hr = enumerator.Next(WBEM_INFINITE, &mut objs, &mut returned);
                if hr.is_err() || returned == 0 {
                    break;
                }
                let Some(obj) = objs[0].take() else {
                    break;
                };
                let sensor_type = get_string_prop(&obj, "SensorType").unwrap_or_default();
                let name = get_string_prop(&obj, "Name").unwrap_or_default();
                let Some(value) = get_f32_prop(&obj, "Value") else {
                    continue;
                };
                if !value.is_finite() {
                    continue;
                }
                let lower = name.to_ascii_lowercase();
                match sensor_type.as_str() {
                    "Temperature" if (0.0..=130.0).contains(&value) => {
                        if cpu_temp_c.is_none()
                            && (lower.contains("cpu package")
                                || lower.contains("core max")
                                || lower == "cpu")
                        {
                            cpu_temp_c = Some(value);
                        } else if mobo_temp_c.is_none()
                            && (lower.contains("motherboard")
                                || lower.contains("system")
                                || lower.contains("temperature #1"))
                        {
                            mobo_temp_c = Some(value);
                        }
                    }
                    "Fan" if (0.0..=15_000.0).contains(&value) => {
                        fan_rpm.push(FanReading {
                            channel: fan_idx,
                            label: name,
                            rpm: value.round() as u32,
                            duty_pct: None,
                        });
                        fan_idx = fan_idx.saturating_add(1);
                    }
                    _ => {}
                }
            }

            if cpu_temp_c.is_some() || mobo_temp_c.is_some() || !fan_rpm.is_empty() {
                Some(SensorSample {
                    cpu_temp_c,
                    mobo_temp_c,
                    fan_rpm,
                    status_note: Some(format!("WMI {label} (read-only)")),
                })
            } else {
                None
            }
        }
    }

    fn query_acpi_thermal_zone() -> Option<SensorSample> {
        let _com = ComGuard::init()?;
        // SAFETY: Read-only WMI COM query on root\WMI MSAcpi_ThermalZoneTemperature.
        unsafe {
            let locator: IWbemLocator =
                CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
            let services = locator
                .ConnectServer(
                    &BSTR::from(r"root\WMI"),
                    &BSTR::new(),
                    &BSTR::new(),
                    &BSTR::new(),
                    0,
                    &BSTR::new(),
                    None,
                )
                .ok()?;

            let _ = CoSetProxyBlanket(
                &services,
                10,
                0,
                None,
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            );

            let enumerator = services
                .ExecQuery(
                    &BSTR::from("WQL"),
                    &BSTR::from("SELECT CurrentTemperature FROM MSAcpi_ThermalZoneTemperature"),
                    WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                    None,
                )
                .ok()?;

            let mut objs: [Option<IWbemClassObject>; 1] = [None];
            let mut returned = 0u32;
            let hr = enumerator.Next(WBEM_INFINITE, &mut objs, &mut returned);
            if hr.is_err() || returned == 0 {
                return None;
            }
            let obj = objs[0].take()?;
            let tenths_k = get_f32_prop(&obj, "CurrentTemperature")?;
            let temp_c = (tenths_k / 10.0) - 273.15;
            if (0.0..=130.0).contains(&temp_c) {
                Some(SensorSample {
                    cpu_temp_c: Some(temp_c),
                    mobo_temp_c: None,
                    fan_rpm: Vec::new(),
                    status_note: Some("WMI root\\WMI MSAcpi_ThermalZoneTemperature".to_string()),
                })
            } else {
                None
            }
        }
    }

    pub fn probe_wmi_sensors() -> Option<SensorSample> {
        query_lhm_namespace(r"root\LibreHardwareMonitor", "LibreHardwareMonitor")
            .or_else(|| query_lhm_namespace(r"root\OpenHardwareMonitor", "OpenHardwareMonitor"))
            .or_else(query_acpi_thermal_zone)
    }
}

/// Probes Tier 2 Shared Memory (`Global\HWiNFO_SENS_SM2` / `MAHMSharedMemory`).
pub fn probe_shared_memory() -> Option<SensorSample> {
    #[cfg(windows)]
    {
        win_shm::probe_shared_memory()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Probes Tier 3 WMI (`root\LibreHardwareMonitor`, `root\OpenHardwareMonitor`, `root\WMI`).
pub fn probe_wmi_sensors() -> Option<SensorSample> {
    #[cfg(windows)]
    {
        win_wmi::probe_wmi_sensors()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Tiered sensor backend: Shared Memory -> WMI -> PawnIO availability -> `BackendKind::Hybrid`.
#[derive(Debug)]
pub struct CompositeSensorBackend {
    active_kind: BackendKind,
    last_probe_attempt: Option<Instant>,
    probe_cooldown: Duration,
    pawnio_status: PawnIoStatus,
}

impl Default for CompositeSensorBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CompositeSensorBackend {
    pub fn new() -> Self {
        let pawnio_status = probe_pawnio_availability();
        Self {
            active_kind: BackendKind::Hybrid,
            last_probe_attempt: None,
            probe_cooldown: Duration::from_secs(10),
            pawnio_status,
        }
    }

    pub fn pawnio_status(&self) -> &PawnIoStatus {
        &self.pawnio_status
    }
}

impl SensorBackend for CompositeSensorBackend {
    fn backend_kind(&self) -> BackendKind {
        self.active_kind
    }

    fn read_sensors(&mut self) -> Result<SensorSample, ContractError> {
        let should_probe = match self.last_probe_attempt {
            None => true,
            Some(prev) => {
                self.active_kind != BackendKind::Hybrid
                    || prev.elapsed() >= self.probe_cooldown
            }
        };

        if should_probe {
            self.last_probe_attempt = Some(Instant::now());

            if let Some(shm_sample) = probe_shared_memory() {
                self.active_kind = BackendKind::SharedMemory;
                return Ok(shm_sample);
            }

            if let Some(wmi_sample) = probe_wmi_sensors() {
                self.active_kind = BackendKind::WmiLhm;
                return Ok(wmi_sample);
            }

            self.pawnio_status = probe_pawnio_availability();
            self.active_kind = BackendKind::Hybrid;
        }

        let note = if self.pawnio_status.device_accessible {
            "Hybrid mode active (PawnIO device detected; no user sensor module loaded)"
        } else {
            "Hybrid user-mode telemetry active (no SHM/LHM/PawnIO sensor bridge)"
        };

        Ok(SensorSample {
            cpu_temp_c: None,
            mobo_temp_c: None,
            fan_rpm: Vec::new(),
            status_note: Some(note.to_string()),
        })
    }

    fn reconnect(&mut self) -> Result<(), ContractError> {
        self.last_probe_attempt = None;
        self.pawnio_status = probe_pawnio_availability();
        Ok(())
    }
}
