//! Read-only Windows hardware sensor probes and `CompositeSensorBackend`.
//!
//! Tiered probe order:
//! 1. Tier 1 PawnIO (`\\.\PawnIO` + signed `LpcIO.bin` -> Nuvoton NCT6687D EC Space, if accessible & DMI/ChipID verified).
//! 2. Tier 2 Shared Memory (`Global\HWiNFO_SENS_SM2`, `MAHMSharedMemory`) via read-only `OpenFileMappingW`.
//! 3. Tier 3 WMI (`root\LibreHardwareMonitor`, `root\OpenHardwareMonitor`, `root\WMI`) via Win32 COM (`IWbemLocator`).
//! 4. Graceful degradation to `BackendKind::Hybrid` (zero-crash on non-admin, driverless hosts, or CI).

use crate::pawnio::Nct6687dDriver;
use msi_contracts::{BackendKind, ContractError, FanReading, FanSource, SensorBackend, SensorSample};
use std::sync::{Arc, Mutex};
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
    use super::{FanReading, FanSource, SensorSample};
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

    fn read_cstr_lossy(buf: &[u8]) -> String {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).trim().to_string()
    }

    pub(super) fn read_hwinfo_shm_bytes() -> Option<Vec<u8>> {
        let mapping = ReadOnlyShmMapping::open(r"Global\HWiNFO_SENS_SM2")
            .or_else(|| ReadOnlyShmMapping::open("HWiNFO_SENS_SM2"))?;
        Some(mapping.as_bytes().to_vec())
    }

    /// Probes HWiNFO64 Shared Memory v2 (`Global\HWiNFO_SENS_SM2` / `HWiNFO_SENS_SM2`).
    pub fn probe_hwinfo_shm() -> Option<SensorSample> {
        let data = read_hwinfo_shm_bytes()?;
        super::hwinfo_sm2::parse_hwinfo_sm2(&data).map(|parsed| parsed.sample)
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

            if cpu_temp_c.is_none()
                && lower.contains("cpu")
                && lower.contains("temp")
                && (0.0..=130.0).contains(&val)
            {
                cpu_temp_c = Some(val);
            } else if (lower.contains("fan") || unit_lower.contains("rpm"))
                && unit_lower.contains("rpm")
                && (0.0..=15_000.0).contains(&val)
            {
                fan_rpm.push(FanReading {
                    channel: fan_idx,
                    label: name,
                    rpm: val.round() as u32,
                    duty_pct: None,
                    source: FanSource::Motherboard,
                    verified_pwm: false,
                });
                fan_idx = fan_idx.saturating_add(1);
            }
        }

        if cpu_temp_c.is_some() || !fan_rpm.is_empty() {
            Some(SensorSample {
                cpu_temp_c,
                mobo_temp_c: None,
                fan_rpm,
                gpu_fan_rpm: None,
                super_io_chip: None,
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

mod hwinfo_sm2 {
    use super::{FanReading, FanSource, SensorSample};
    use std::fmt::Write as _;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum SensorGroupKind {
        Motherboard,
        Cpu,
        Gpu,
        Drive,
        Network,
        Other,
    }

    impl SensorGroupKind {
        pub(super) fn as_str(self) -> &'static str {
            match self {
                Self::Motherboard => "Motherboard/SuperIO",
                Self::Cpu => "CPU",
                Self::Gpu => "GPU",
                Self::Drive => "Drive",
                Self::Network => "Network",
                Self::Other => "Other",
            }
        }
    }

    #[derive(Debug, Clone)]
    pub(super) struct SensorGroup {
        pub(super) index: usize,
        pub(super) sensor_id: u32,
        pub(super) sensor_instance: u32,
        pub(super) name_orig: String,
        pub(super) name_user: String,
        pub(super) kind: SensorGroupKind,
    }

    #[derive(Debug, Clone)]
    pub(super) struct SensorReadingEntry {
        pub(super) reading_index: usize,
        pub(super) reading_type: u32,
        pub(super) sensor_index: u32,
        pub(super) reading_id: u32,
        pub(super) label_orig: String,
        pub(super) label_user: String,
        pub(super) unit: String,
        pub(super) value: f64,
    }

    impl SensorReadingEntry {
        fn display_label(&self) -> &str {
            if self.label_user.is_empty() {
                &self.label_orig
            } else {
                &self.label_user
            }
        }
    }

    #[derive(Debug, Clone)]
    pub(super) struct MappedSummary {
        pub(super) cpu_temp_label: Option<String>,
        pub(super) mobo_temp_label: Option<String>,
        pub(super) gpu_fan_label: Option<String>,
        pub(super) mobo_fan_labels: Vec<String>,
    }

    #[derive(Debug, Clone)]
    pub(super) struct ParsedHwinfoSm2 {
        pub(super) groups: Vec<SensorGroup>,
        pub(super) readings: Vec<SensorReadingEntry>,
        pub(super) sample: SensorSample,
        pub(super) mapped: MappedSummary,
    }

    fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
        let bytes: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes))
    }

    fn read_f64_le(buf: &[u8], off: usize) -> Option<f64> {
        let bytes: [u8; 8] = buf.get(off..off + 8)?.try_into().ok()?;
        Some(f64::from_le_bytes(bytes))
    }

    fn read_cstr_lossy(buf: &[u8]) -> String {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).trim().to_string()
    }

    pub(super) fn classify_group(name_orig: &str, name_user: &str) -> SensorGroupKind {
        let combined = format!("{name_orig} {name_user}").to_ascii_lowercase();
        if combined.contains("gpu [#")
            || combined.contains("nvidia")
            || combined.contains("geforce")
            || combined.contains("radeon")
            || combined.contains("gtx")
            || combined.contains("rtx")
            || combined.contains("arc ")
        {
            return SensorGroupKind::Gpu;
        }
        if combined.contains("cpu [#")
            || combined.contains("intel core")
            || combined.contains("intel(r)")
            || combined.contains("amd ryzen")
            || combined.contains("dts")
            || combined.contains("enhanced")
        {
            return SensorGroupKind::Cpu;
        }
        if combined.contains("s.m.a.r.t")
            || combined.contains("nvme")
            || combined.contains("drive:")
            || combined.contains("ssd")
            || combined.contains("hdd")
        {
            return SensorGroupKind::Drive;
        }
        if combined.contains("network:")
            || combined.contains("ethernet")
            || combined.contains("wi-fi")
            || combined.contains("wireless")
        {
            return SensorGroupKind::Network;
        }
        if combined.contains("ms-7d20")
            || combined.contains("b560m")
            || combined.contains("msi")
            || combined.contains("nuvoton")
            || combined.contains("nct")
            || combined.contains("ite")
            || combined.contains("fintek")
        {
            return SensorGroupKind::Motherboard;
        }
        SensorGroupKind::Other
    }

    fn extract_super_io_chip(name_orig: &str, name_user: &str) -> Option<String> {
        let primary = if name_orig.is_empty() {
            name_user
        } else {
            name_orig
        };
        if primary.is_empty() {
            return None;
        }

        // Prefer a parenthesized Super I/O token like `(Nuvoton NCT6687D)` or `(ITE IT8688E)`.
        let mut rest = primary;
        while let Some(open) = rest.find('(') {
            let after_open = &rest[open + 1..];
            if let Some(close) = after_open.find(')') {
                let inner = after_open[..close].trim();
                let inner_lower = inner.to_ascii_lowercase();
                if inner_lower.contains("nuvoton")
                    || inner_lower.contains("nct")
                    || inner_lower.contains("ite")
                    || inner_lower.contains("fintek")
                {
                    return Some(inner.to_string());
                }
                rest = &after_open[close + 1..];
            } else {
                break;
            }
        }

        let lower = primary.to_ascii_lowercase();
        for marker in ["nuvoton", "nct", "ite", "fintek"] {
            if let Some(idx) = lower.find(marker) {
                let slice = primary[idx..].trim();
                return Some(slice.trim_end_matches(')').trim().to_string());
            }
        }

        Some(primary.to_string())
    }

    fn normalize_fan_key(label: &str) -> String {
        let mut out = String::new();
        for token in label
            .to_ascii_lowercase()
            .replace(['#', '_', '-', '(', ')', '%'], " ")
            .split_whitespace()
        {
            if matches!(token, "pwm" | "duty" | "fan" | "control" | "speed") {
                continue;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(token);
        }
        out
    }

    fn match_pwm_duty(
        fan_label: &str,
        sensor_index: u32,
        pwm_readings: &[(u32, String, u8)],
    ) -> Option<u8> {
        let fan_lower = fan_label.to_ascii_lowercase();
        let fan_key = normalize_fan_key(fan_label);

        let mut best: Option<(u8, u8)> = None;
        for (idx, pwm_label, pct) in pwm_readings {
            if *idx != sensor_index {
                continue;
            }
            let pwm_lower = pwm_label.to_ascii_lowercase();
            let pwm_key = normalize_fan_key(pwm_label);

            let score = if !fan_key.is_empty() && pwm_key == fan_key {
                3
            } else if pwm_lower.contains(&fan_lower) || fan_lower.contains(&pwm_lower) {
                2
            } else if !fan_key.is_empty()
                && !pwm_key.is_empty()
                && (pwm_key.contains(&fan_key) || fan_key.contains(&pwm_key))
            {
                1
            } else {
                0
            };

            if score > 0 && best.is_none_or(|(best_score, _)| score > best_score) {
                best = Some((score, *pct));
            }
        }
        best.map(|(_, pct)| pct)
    }

    fn cpu_temp_priority(label: &str) -> Option<u8> {
        let lower = label.to_ascii_lowercase();
        if lower == "cpu package" {
            Some(5)
        } else if lower.contains("cpu package") {
            Some(4)
        } else if lower.contains("core max") {
            Some(3)
        } else if lower.contains("cpu (tctl") {
            Some(2)
        } else if lower == "cpu" {
            Some(1)
        } else {
            None
        }
    }

    fn mobo_temp_priority(label: &str) -> Option<u8> {
        let lower = label.to_ascii_lowercase();
        if lower == "motherboard" {
            Some(5)
        } else if lower.contains("motherboard") {
            Some(4)
        } else if lower == "system" || lower.starts_with("system ") {
            Some(3)
        } else if lower.contains("temperature #1") {
            Some(2)
        } else if lower == "temp1" || lower.contains("pch") {
            Some(1)
        } else {
            None
        }
    }

    pub(super) fn parse_hwinfo_sm2(data: &[u8]) -> Option<ParsedHwinfoSm2> {
        if data.len() < 44 {
            return None;
        }

        let sig = read_u32_le(data, 0)?;
        // "HWiS" (0x53695748 LE) or "SiWH"
        if sig != 0x5369_5748 && sig != u32::from_le_bytes(*b"HWiS") {
            return None;
        }

        let sensor_offset = read_u32_le(data, 20)? as usize;
        let sensor_size = read_u32_le(data, 24)? as usize;
        let sensor_count = read_u32_le(data, 28)? as usize;

        let reading_offset = read_u32_le(data, 32)? as usize;
        let reading_size = read_u32_le(data, 36)? as usize;
        let reading_count = read_u32_le(data, 40)? as usize;

        if sensor_size < 264 || reading_size < 0x124 || reading_count == 0 {
            return None;
        }

        let mut groups = Vec::with_capacity(sensor_count.min(256));
        for i in 0..sensor_count.min(512) {
            let start = sensor_offset.checked_add(i.checked_mul(sensor_size)?)?;
            let elem = data.get(start..start + sensor_size)?;
            let sensor_id = read_u32_le(elem, 0)?;
            let sensor_instance = read_u32_le(elem, 4)?;
            let name_orig = read_cstr_lossy(elem.get(8..136)?);
            let name_user = read_cstr_lossy(elem.get(136..264)?);
            let kind = classify_group(&name_orig, &name_user);
            groups.push(SensorGroup {
                index: i,
                sensor_id,
                sensor_instance,
                name_orig,
                name_user,
                kind,
            });
        }

        let mut super_io_chip: Option<String> = None;
        for group in &groups {
            if group.kind == SensorGroupKind::Motherboard {
                let chip = extract_super_io_chip(&group.name_orig, &group.name_user);
                let is_better = match (&super_io_chip, &chip) {
                    (None, Some(_)) => true,
                    (Some(cur), Some(cand)) => {
                        let cur_has_sio = {
                            let l = cur.to_ascii_lowercase();
                            l.contains("nuvoton")
                                || l.contains("nct")
                                || l.contains("ite")
                                || l.contains("fintek")
                        };
                        let cand_has_sio = {
                            let l = cand.to_ascii_lowercase();
                            l.contains("nuvoton")
                                || l.contains("nct")
                                || l.contains("ite")
                                || l.contains("fintek")
                        };
                        !cur_has_sio && cand_has_sio
                    }
                    _ => false,
                };
                if is_better {
                    super_io_chip = chip;
                }
            }
        }

        let mut readings = Vec::with_capacity(reading_count.min(4096));
        let mut pwm_readings: Vec<(u32, String, u8)> = Vec::new();
        for i in 0..reading_count.min(4096) {
            let start = reading_offset.checked_add(i.checked_mul(reading_size)?)?;
            let elem = data.get(start..start + reading_size)?;
            let reading_type = read_u32_le(elem, 0)?;
            let sensor_index = read_u32_le(elem, 4)?;
            let reading_id = read_u32_le(elem, 8)?;
            let label_orig = read_cstr_lossy(elem.get(12..140)?);
            let label_user = read_cstr_lossy(elem.get(140..268)?);
            let unit = read_cstr_lossy(elem.get(268..284)?);
            let value = read_f64_le(elem, 0x11C)?;
            if !value.is_finite() {
                continue;
            }

            let entry = SensorReadingEntry {
                reading_index: i,
                reading_type,
                sensor_index,
                reading_id,
                label_orig,
                label_user,
                unit,
                value,
            };

            let group_kind = groups
                .get(sensor_index as usize)
                .map(|g| g.kind)
                .unwrap_or(SensorGroupKind::Other);
            if group_kind == SensorGroupKind::Motherboard
                && entry.unit == "%"
                && (0.0..=100.0).contains(&entry.value)
            {
                let lower = entry.display_label().to_ascii_lowercase();
                if lower.contains("pwm") || lower.contains("fan") || lower.contains("duty") {
                    pwm_readings.push((
                        sensor_index,
                        entry.display_label().to_string(),
                        entry.value.round() as u8,
                    ));
                }
            }

            readings.push(entry);
        }

        let mut cpu_best: Option<(u8, f32, String)> = None;
        let mut mobo_best: Option<(u8, f32, String)> = None;
        let mut gpu_fan: Option<(u32, String)> = None;
        let mut fan_rpm = Vec::new();
        let mut mobo_fan_labels = Vec::new();
        let mut fan_idx: u8 = 1;

        for entry in &readings {
            let group_kind = groups
                .get(entry.sensor_index as usize)
                .map(|g| g.kind)
                .unwrap_or(SensorGroupKind::Other);
            let label = entry.display_label();

            match entry.reading_type {
                // SENSOR_TYPE_TEMP = 1
                1 => {
                    let temp = entry.value as f32;
                    if !(0.0..=130.0).contains(&temp) {
                        continue;
                    }
                    match group_kind {
                        SensorGroupKind::Cpu => {
                            if let Some(prio) = cpu_temp_priority(label) {
                                if cpu_best.as_ref().is_none_or(|(p, _, _)| prio > *p) {
                                    cpu_best = Some((prio, temp, label.to_string()));
                                }
                            }
                        }
                        SensorGroupKind::Motherboard => {
                            if let Some(prio) = mobo_temp_priority(label) {
                                if mobo_best.as_ref().is_none_or(|(p, _, _)| prio > *p) {
                                    mobo_best = Some((prio, temp, label.to_string()));
                                }
                            }
                        }
                        _ => {}
                    }
                }
                // SENSOR_TYPE_FAN = 3
                3 if (0.0..=15_000.0).contains(&entry.value) => {
                    let rpm = entry.value.round() as u32;
                    match group_kind {
                        SensorGroupKind::Gpu => {
                            if gpu_fan.is_none()
                                || (gpu_fan.as_ref().is_some_and(|(cur, _)| *cur == 0) && rpm > 0)
                            {
                                gpu_fan = Some((rpm, label.to_string()));
                            }
                        }
                        SensorGroupKind::Motherboard => {
                            let duty_pct =
                                match_pwm_duty(label, entry.sensor_index, &pwm_readings);
                            mobo_fan_labels.push(format!("{label} ({rpm} RPM)"));
                            fan_rpm.push(FanReading {
                                channel: fan_idx,
                                label: label.to_string(),
                                rpm,
                                duty_pct,
                                source: FanSource::Motherboard,
                                verified_pwm: false,
                            });
                            fan_idx = fan_idx.saturating_add(1);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        let cpu_temp_c = cpu_best.as_ref().map(|(_, t, _)| *t);
        let mobo_temp_c = mobo_best.as_ref().map(|(_, t, _)| *t);
        let gpu_fan_rpm = gpu_fan.as_ref().map(|(r, _)| *r);

        if cpu_temp_c.is_none()
            && mobo_temp_c.is_none()
            && fan_rpm.is_empty()
            && gpu_fan_rpm.is_none()
            && super_io_chip.is_none()
        {
            return None;
        }

        let sample = SensorSample {
            cpu_temp_c,
            mobo_temp_c,
            fan_rpm,
            gpu_fan_rpm,
            super_io_chip,
            status_note: Some("HWiNFO64 SharedMemory (read-only)".to_string()),
        };

        let mapped = MappedSummary {
            cpu_temp_label: cpu_best.map(|(_, t, l)| format!("{l} = {t:.1} C")),
            mobo_temp_label: mobo_best.map(|(_, t, l)| format!("{l} = {t:.1} C")),
            gpu_fan_label: gpu_fan.map(|(r, l)| format!("{l} = {r} RPM")),
            mobo_fan_labels,
        };

        Some(ParsedHwinfoSm2 {
            groups,
            readings,
            sample,
            mapped,
        })
    }

    pub(super) fn format_raw_report(parsed: &ParsedHwinfoSm2) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "=== HWiNFO_SENS_SM2 RAW REPORT ===");
        let _ = writeln!(out, "\n--- (a) Sensor Groups ({}) ---", parsed.groups.len());
        for g in &parsed.groups {
            let _ = writeln!(
                out,
                "group[{}] sensor_id={} instance={} kind={} name_orig={:?} name_user={:?}",
                g.index,
                g.sensor_id,
                g.sensor_instance,
                g.kind.as_str(),
                g.name_orig,
                g.name_user
            );
        }

        let _ = writeln!(
            out,
            "\n--- (b) Readings (Temp=1, Fan=3, Power=5, Clock=6, PWM/%) ---"
        );
        for r in &parsed.readings {
            let include = matches!(r.reading_type, 1 | 3 | 5 | 6)
                || r.unit == "%"
                || r.label_orig.to_ascii_lowercase().contains("pwm")
                || r.label_user.to_ascii_lowercase().contains("pwm");
            if !include {
                continue;
            }
            let _ = writeln!(
                out,
                "reading[{}] sensor_index={} type={} id={} label_orig={:?} label_user={:?} unit={:?} value={}",
                r.reading_index,
                r.sensor_index,
                r.reading_type,
                r.reading_id,
                r.label_orig,
                r.label_user,
                r.unit,
                r.value
            );
        }

        let _ = writeln!(out, "\n--- (c) Mapped SensorSample Fields ---");
        let _ = writeln!(
            out,
            "super_io_chip: {:?}",
            parsed.sample.super_io_chip
        );
        let _ = writeln!(out, "cpu_temp_c: {:?}", parsed.mapped.cpu_temp_label);
        let _ = writeln!(out, "mobo_temp_c: {:?}", parsed.mapped.mobo_temp_label);
        let _ = writeln!(out, "gpu_fan_rpm: {:?}", parsed.mapped.gpu_fan_label);
        let _ = writeln!(
            out,
            "motherboard fan_rpm ({}): {:?}",
            parsed.sample.fan_rpm.len(),
            parsed.mapped.mobo_fan_labels
        );
        for f in &parsed.sample.fan_rpm {
            let _ = writeln!(
                out,
                "  fan[ch={}] label={:?} rpm={} duty_pct={:?} source={:?} verified_pwm={}",
                f.channel, f.label, f.rpm, f.duty_pct, f.source, f.verified_pwm
            );
        }
        out
    }
}

#[cfg(windows)]
mod win_wmi {
    use super::{FanReading, FanSource, SensorSample};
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
                            source: FanSource::Motherboard,
                            verified_pwm: false,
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
                    gpu_fan_rpm: None,
                    super_io_chip: None,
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
                    gpu_fan_rpm: None,
                    super_io_chip: None,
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

fn resolve_path_for_repo_check(path: &std::path::Path) -> Result<std::path::PathBuf, ContractError> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };

    let mut existing = abs.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        let Some(parent) = existing.parent() else {
            break;
        };
        existing = parent;
    }

    let mut resolved = if existing.exists() {
        std::fs::canonicalize(existing)?
    } else {
        abs
    };
    for comp in tail.into_iter().rev() {
        resolved.push(comp);
    }
    Ok(resolved)
}

fn find_git_repo_root(start: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        if dir.join(".git").exists() {
            return std::fs::canonicalize(dir).ok().or_else(|| Some(dir.to_path_buf()));
        }
        cur = dir.parent();
    }
    None
}

fn ensure_outside_git_repo(out_path: &std::path::Path) -> Result<std::path::PathBuf, ContractError> {
    let resolved = resolve_path_for_repo_check(out_path)?;

    if find_git_repo_root(&resolved).is_some() {
        return Err(ContractError::InvalidConfig(
            "refusing to write raw HWiNFO dump inside a git repository".to_string(),
        ));
    }

    if let Ok(cwd) = std::env::current_dir() {
        if let Some(repo_root) = find_git_repo_root(&cwd) {
            if resolved.starts_with(&repo_root) {
                return Err(ContractError::InvalidConfig(
                    "refusing to write raw HWiNFO dump inside the repository directory".to_string(),
                ));
            }
        }
    }

    if let Some(manifest_root) = find_git_repo_root(std::path::Path::new(env!("CARGO_MANIFEST_DIR")))
    {
        if resolved.starts_with(&manifest_root) {
            return Err(ContractError::InvalidConfig(
                "refusing to write raw HWiNFO dump inside the workspace repository".to_string(),
            ));
        }
    }

    Ok(resolved)
}

/// Dumps raw HWiNFO Shared Memory groups and elements to an external file (outside git repo).
pub fn dump_raw_hwinfo(out_path: &std::path::Path) -> Result<String, ContractError> {
    let safe_path = ensure_outside_git_repo(out_path)?;

    #[cfg(windows)]
    {
        let data = win_shm::read_hwinfo_shm_bytes().ok_or_else(|| {
            ContractError::SensorUnavailable(
                "HWiNFO64 Shared Memory (Global\\HWiNFO_SENS_SM2) is not active".to_string(),
            )
        })?;
        let parsed = hwinfo_sm2::parse_hwinfo_sm2(&data).ok_or_else(|| {
            ContractError::SensorUnavailable(
                "Failed to parse HWiNFO_SENS_SM2 header or entries".to_string(),
            )
        })?;
        let report = hwinfo_sm2::format_raw_report(&parsed);
        if let Some(parent) = safe_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&safe_path, &report)?;
        Ok(format!(
            "Wrote raw HWiNFO64 SM2 report ({} groups, {} readings, {} motherboard fans) to {}",
            parsed.groups.len(),
            parsed.readings.len(),
            parsed.sample.fan_rpm.len(),
            safe_path.display()
        ))
    }

    #[cfg(not(windows))]
    {
        let _ = safe_path;
        Err(ContractError::SensorUnavailable(
            "HWiNFO Shared Memory is only available on Windows".to_string(),
        ))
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

/// Tiered sensor backend: PawnIO -> Shared Memory -> WMI -> `BackendKind::Hybrid`.
#[derive(Debug)]
pub struct CompositeSensorBackend {
    active_kind: BackendKind,
    last_probe_attempt: Option<Instant>,
    probe_cooldown: Duration,
    pawnio_status: PawnIoStatus,
    pawnio_driver: Option<Arc<Mutex<Nct6687dDriver>>>,
    pawnio_init_note: Option<String>,
}

impl Default for CompositeSensorBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CompositeSensorBackend {
    pub fn new() -> Self {
        let pawnio_status = probe_pawnio_availability();
        let (pawnio_driver, pawnio_init_note, active_kind) = if pawnio_status.device_accessible {
            match Nct6687dDriver::open() {
                Ok(drv) if drv.is_verified() => (
                    Some(Arc::new(Mutex::new(drv))),
                    None,
                    BackendKind::PawnIo,
                ),
                Ok(drv) => (
                    None,
                    Some(format!(
                        "PawnIO chip 0x{:04X} / board '{}' unverified; falling back",
                        drv.chip_id(),
                        drv.dmi().product
                    )),
                    BackendKind::Hybrid,
                ),
                Err(err) => (None, Some(err.to_string()), BackendKind::Hybrid),
            }
        } else {
            (None, None, BackendKind::Hybrid)
        };

        Self {
            active_kind,
            last_probe_attempt: None,
            probe_cooldown: Duration::from_secs(10),
            pawnio_status,
            pawnio_driver,
            pawnio_init_note,
        }
    }

    /// Creates a `CompositeSensorBackend` sharing an already-opened `Nct6687dDriver`.
    pub fn with_shared_pawnio(driver: Arc<Mutex<Nct6687dDriver>>) -> Self {
        let pawnio_status = probe_pawnio_availability();
        let verified = driver.lock().map(|d| d.is_verified()).unwrap_or(false);
        Self {
            active_kind: if verified {
                BackendKind::PawnIo
            } else {
                BackendKind::Hybrid
            },
            last_probe_attempt: None,
            probe_cooldown: Duration::from_secs(10),
            pawnio_status,
            pawnio_driver: Some(driver),
            pawnio_init_note: if verified {
                None
            } else {
                Some("Shared PawnIO driver is not board/chip verified; falling back".to_string())
            },
        }
    }

    pub fn pawnio_status(&self) -> &PawnIoStatus {
        &self.pawnio_status
    }

    pub fn pawnio_driver(&self) -> Option<&Arc<Mutex<Nct6687dDriver>>> {
        self.pawnio_driver.as_ref()
    }

    pub fn pawnio_init_note(&self) -> Option<&str> {
        self.pawnio_init_note.as_deref()
    }
}

impl SensorBackend for CompositeSensorBackend {
    fn backend_kind(&self) -> BackendKind {
        self.active_kind
    }

    fn read_sensors(&mut self) -> Result<SensorSample, ContractError> {
        // Tier 1: Signed PawnIO LpcIO + verified NCT6687D EC Space.
        if let Some(ref drv_arc) = self.pawnio_driver {
            match drv_arc.lock() {
                Ok(mut drv) if drv.is_verified() => match drv.read_sensors() {
                    Ok(mut sample) => {
                        self.active_kind = BackendKind::PawnIo;
                        if sample.cpu_temp_c.is_none() {
                            if let Some(shm) = probe_shared_memory() {
                                sample.cpu_temp_c = shm.cpu_temp_c;
                            }
                        }
                        return Ok(sample);
                    }
                    Err(err) => {
                        tracing::warn!(%err, "PawnIO Tier-1 sensor read failed; falling back");
                        self.pawnio_init_note = Some(format!("PawnIO read error: {err}"));
                    }
                },
                Ok(_) => {
                    self.pawnio_init_note =
                        Some("PawnIO NCT6687D verification check failed; falling back".to_string());
                }
                Err(_) => {
                    self.pawnio_init_note =
                        Some("PawnIO driver mutex poisoned; falling back".to_string());
                }
            }
        }

        let should_probe = match self.last_probe_attempt {
            None => true,
            Some(prev) => {
                self.active_kind != BackendKind::Hybrid
                    || prev.elapsed() >= self.probe_cooldown
            }
        };

        if should_probe {
            self.last_probe_attempt = Some(Instant::now());

            // Tier 2: Read-only Shared Memory (HWiNFO64 SM2 / Afterburner MAHM).
            if let Some(mut shm_sample) = probe_shared_memory() {
                if let Some(ref pawnio_note) = self.pawnio_init_note {
                    let base = shm_sample.status_note.take().unwrap_or_default();
                    shm_sample.status_note = Some(if base.is_empty() {
                        pawnio_note.clone()
                    } else {
                        format!("{base} | {pawnio_note}")
                    });
                }
                self.active_kind = BackendKind::SharedMemory;
                return Ok(shm_sample);
            }

            // Tier 3: Read-only WMI (LibreHardwareMonitor / OpenHardwareMonitor / ACPI).
            if let Some(mut wmi_sample) = probe_wmi_sensors() {
                if let Some(ref pawnio_note) = self.pawnio_init_note {
                    let base = wmi_sample.status_note.take().unwrap_or_default();
                    wmi_sample.status_note = Some(if base.is_empty() {
                        pawnio_note.clone()
                    } else {
                        format!("{base} | {pawnio_note}")
                    });
                }
                self.active_kind = BackendKind::WmiLhm;
                return Ok(wmi_sample);
            }

            self.pawnio_status = probe_pawnio_availability();
            self.active_kind = BackendKind::Hybrid;
        }

        let note = if let Some(ref pawnio_note) = self.pawnio_init_note {
            format!("Hybrid user-mode telemetry active ({pawnio_note})")
        } else if self.pawnio_status.device_accessible {
            "Hybrid mode active (PawnIO device detected; module/verification unavailable)".to_string()
        } else {
            "Hybrid user-mode telemetry active (no PawnIO/SHM/LHM sensor bridge)".to_string()
        };

        Ok(SensorSample {
            cpu_temp_c: None,
            mobo_temp_c: None,
            fan_rpm: Vec::new(),
            gpu_fan_rpm: None,
            super_io_chip: None,
            status_note: Some(note),
        })
    }

    fn reconnect(&mut self) -> Result<(), ContractError> {
        self.last_probe_attempt = None;
        self.pawnio_status = probe_pawnio_availability();
        if let Some(ref drv_arc) = self.pawnio_driver {
            if let Ok(mut drv) = drv_arc.lock() {
                if let Err(err) = drv.reconnect() {
                    self.pawnio_init_note = Some(format!("PawnIO reconnect failed: {err}"));
                } else {
                    self.pawnio_init_note = None;
                    self.active_kind = BackendKind::PawnIo;
                }
            }
        } else if self.pawnio_status.device_accessible {
            match Nct6687dDriver::open() {
                Ok(drv) if drv.is_verified() => {
                    self.pawnio_driver = Some(Arc::new(Mutex::new(drv)));
                    self.pawnio_init_note = None;
                    self.active_kind = BackendKind::PawnIo;
                }
                Ok(drv) => {
                    self.pawnio_init_note = Some(format!(
                        "PawnIO chip 0x{:04X} / board '{}' unverified",
                        drv.chip_id(),
                        drv.dmi().product
                    ));
                }
                Err(err) => {
                    self.pawnio_init_note = Some(err.to_string());
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::hwinfo_sm2::parse_hwinfo_sm2;
    use super::*;

    fn write_cstr(dst: &mut [u8], s: &str) {
        let bytes = s.as_bytes();
        let n = bytes.len().min(dst.len().saturating_sub(1));
        dst[..n].copy_from_slice(&bytes[..n]);
    }

    fn make_group(sensor_id: u32, instance: u32, name_orig: &str, name_user: &str) -> Vec<u8> {
        let mut buf = vec![0u8; 264];
        buf[0..4].copy_from_slice(&sensor_id.to_le_bytes());
        buf[4..8].copy_from_slice(&instance.to_le_bytes());
        write_cstr(&mut buf[8..136], name_orig);
        write_cstr(&mut buf[136..264], name_user);
        buf
    }

    fn make_reading(
        reading_type: u32,
        sensor_index: u32,
        reading_id: u32,
        label_orig: &str,
        label_user: &str,
        unit: &str,
        value: f64,
    ) -> Vec<u8> {
        let mut buf = vec![0u8; 0x124];
        buf[0..4].copy_from_slice(&reading_type.to_le_bytes());
        buf[4..8].copy_from_slice(&sensor_index.to_le_bytes());
        buf[8..12].copy_from_slice(&reading_id.to_le_bytes());
        write_cstr(&mut buf[12..140], label_orig);
        write_cstr(&mut buf[140..268], label_user);
        write_cstr(&mut buf[268..284], unit);
        buf[0x11C..0x124].copy_from_slice(&value.to_le_bytes());
        buf
    }

    fn build_sm2_blob(groups: &[Vec<u8>], readings: &[Vec<u8>]) -> Vec<u8> {
        let header_size = 44usize;
        let sensor_size = 264usize;
        let reading_size = 0x124usize;
        let sensor_offset = header_size;
        let reading_offset = sensor_offset + groups.len() * sensor_size;
        let total = reading_offset + readings.len() * reading_size;

        let mut buf = vec![0u8; total];
        buf[0..4].copy_from_slice(&0x5369_5748u32.to_le_bytes());
        buf[20..24].copy_from_slice(&(sensor_offset as u32).to_le_bytes());
        buf[24..28].copy_from_slice(&(sensor_size as u32).to_le_bytes());
        buf[28..32].copy_from_slice(&(groups.len() as u32).to_le_bytes());
        buf[32..36].copy_from_slice(&(reading_offset as u32).to_le_bytes());
        buf[36..40].copy_from_slice(&(reading_size as u32).to_le_bytes());
        buf[40..44].copy_from_slice(&(readings.len() as u32).to_le_bytes());

        for (i, g) in groups.iter().enumerate() {
            let off = sensor_offset + i * sensor_size;
            buf[off..off + sensor_size].copy_from_slice(g);
        }
        for (i, r) in readings.iter().enumerate() {
            let off = reading_offset + i * reading_size;
            buf[off..off + reading_size].copy_from_slice(r);
        }
        buf
    }

    #[test]
    fn sm2_parser_separates_mobo_and_gpu_fans_and_extracts_super_io() {
        let groups = vec![
            make_group(1, 0, "CPU [#0]: Intel Core i5-11400F: DTS", ""),
            make_group(2, 0, "MSI B560M-A PRO (MS-7D20) (Nuvoton NCT6687D)", ""),
            make_group(3, 0, "MSI B560M-A PRO (MS-7D20) (Intel PCH)", ""),
            make_group(
                4,
                0,
                "dGPU [#0]: NVIDIA GeForce GTX 1660 Ti: MSI GTX 1660 Ti Ventus XS OC",
                "",
            ),
        ];
        let readings = vec![
            make_reading(1, 0, 1, "Core Max", "", "C", 61.0),
            make_reading(1, 0, 2, "CPU Package", "", "C", 63.5),
            make_reading(1, 1, 3, "PCH", "", "C", 55.0),
            make_reading(1, 1, 4, "System", "", "C", 48.5),
            make_reading(3, 1, 5, "CPU", "", "RPM", 2450.0),
            make_reading(8, 1, 6, "CPU PWM", "", "%", 52.0),
            make_reading(3, 3, 7, "GPU Fan1", "", "RPM", 1320.0),
        ];
        let blob = build_sm2_blob(&groups, &readings);
        let parsed = parse_hwinfo_sm2(&blob).expect("valid SM2 blob");

        assert_eq!(parsed.sample.super_io_chip.as_deref(), Some("Nuvoton NCT6687D"));
        assert_eq!(parsed.sample.cpu_temp_c, Some(63.5));
        assert_eq!(parsed.sample.mobo_temp_c, Some(48.5));
        assert_eq!(parsed.sample.gpu_fan_rpm, Some(1320));
        assert_eq!(parsed.sample.fan_rpm.len(), 1);
        let fan = &parsed.sample.fan_rpm[0];
        assert_eq!(fan.label, "CPU");
        assert_eq!(fan.rpm, 2450);
        assert_eq!(fan.duty_pct, Some(52));
        assert_eq!(fan.source, FanSource::Motherboard);
        assert!(!fan.verified_pwm);
    }

    #[test]
    fn dump_raw_hwinfo_refuses_paths_inside_git_repo() {
        let inside = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("hwinfo_raw.txt");
        let err = dump_raw_hwinfo(&inside).expect_err("must reject inside-repo dump path");
        assert!(matches!(err, ContractError::InvalidConfig(_)));
    }
}
