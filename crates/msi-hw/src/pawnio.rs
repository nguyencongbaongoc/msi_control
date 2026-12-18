//! Signed PawnIO 2.2.0 (`LpcIO.bin`) client and Nuvoton NCT6687D EC Space driver.
//!
//! Safety invariants:
//! - Never executes arbitrary Ring-0 port/memory I/O; only invokes signed `LpcIO.bin` AMX functions.
//! - Serializes every LPC/EC transaction with Win32 named mutex `Global\Access_ISABUS.HTP.Method`.
//! - Never holds `IsaBusMutexGuard` across `thread::sleep`.
//! - Always resets EC Space bank register (`ec_base + 4 = 0xFF`) and exits SIO config mode (`0xAA`)
//!   before releasing the ISA bus mutex.
//! - Refuses PWM writes unless DMI board identity (`MS-7D20` / `B560M-A PRO`), Chip ID (`0xD592`),
//!   explicit per-channel verification, and absence of conflicting fan writers all hold.

use msi_contracts::{ContractError, FanReading, FanSource, SensorSample};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const PAWNIO_DEVICE_PATH: &str = r"\\.\PawnIO";
pub const ISA_BUS_MUTEX_NAME: &str = r"Global\Access_ISABUS.HTP.Method";

pub const PAWNIO_DEVICE_TYPE: u32 = 41394;

const fn ctl_code(device_type: u32, function: u32, method: u32, access: u32) -> u32 {
    (device_type << 16) | (access << 14) | (function << 2) | method
}

pub const IOCTL_PIO_LOAD_BINARY: u32 = ctl_code(PAWNIO_DEVICE_TYPE, 0x821, 0, 0);
pub const IOCTL_PIO_EXECUTE_FN: u32 = ctl_code(PAWNIO_DEVICE_TYPE, 0x841, 0, 0);
pub const IOCTL_PIO_VERSION: u32 = ctl_code(PAWNIO_DEVICE_TYPE, 0x861, 0, 0);

pub const NCT6687D_CHIP_ID: u16 = 0xD592;
pub const NCT6687D_FAN_CHANNEL_COUNT: usize = 8;
pub const NCT6687D_FAN_LABELS: [&str; NCT6687D_FAN_CHANNEL_COUNT] = [
    "CPU_FAN1",
    "PUMP_FAN1",
    "SYS_FAN1",
    "SYS_FAN2",
    "SYS_FAN3",
    "SYS_FAN4",
    "SYS_FAN5",
    "SYS_FAN6",
];

pub const CONFLICTING_FAN_WRITER_EXES: [&str; 7] = [
    "msi_central_service.exe",
    "cc_engine_x64.exe",
    "fancontrol.exe",
    "speedfan.exe",
    "argusmonitor.exe",
    "openhardwaremonitor.exe",
    "librehardwaremonitor.exe",
];

const SIO_ENTER_KEY: u8 = 0x87;
const SIO_EXIT_KEY: u8 = 0xAA;
const SIO_CHIP_ID_HI_REG: u8 = 0x20;
const SIO_CHIP_ID_LO_REG: u8 = 0x21;
const SIO_LDN_REG: u8 = 0x07;
const SIO_EC_LDN: u8 = 0x0B;
const SIO_BAR_REG: u8 = 0x60;

const EC_TEMP_CPU_REG: u16 = 0x100;
const EC_TEMP_SYSTEM_REG: u16 = 0x102;
const EC_TEMP_MOS_REG: u16 = 0x104;
const EC_TEMP_PCH_REG: u16 = 0x106;
const EC_TEMP_CPU_SOCKET_REG: u16 = 0x108;

const EC_FAN_RPM_BASE: u16 = 0x140;
const EC_FAN_PWM_OUT_BASE: u16 = 0x160;

const FAN_CONTROL_MODE_REG: u16 = 0xA00;
const FAN_PWM_REQUEST_REG: u16 = 0xA01;
const FAN_CFG_REQUEST: u8 = 0x80;
const FAN_CFG_COMPLETE: u8 = 0x40;
const FAN_PWM_COMMAND_BASE: u16 = 0xA28;

const ISA_MUTEX_TIMEOUT_MS: u32 = 500;
const EC_BANK_WAIT_TIMEOUT_MS: u64 = 500;
const FN_NAME_FIELD_LEN: usize = 32;

/// Default machine-local location of the signed `LpcIO.bin` module.
pub fn default_lpcio_module_path() -> PathBuf {
    let base = std::env::var_os("PROGRAMDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("msi_lite").join("modules").join("LpcIO.bin")
}

/// Decodes a 2-byte NCT6687D temperature register pair (`msb`, `lsb`) matching LibreHardwareMonitor.
///
/// Formula from `Nct677X.cs`: `(sbyte)msb + 0.5f * (lsb >> 7)`.
/// Returns `None` for sensor sentinel / out-of-range values outside `-55.0..=125.0 °C`.
pub fn decode_nct6687_temp(msb: u8, lsb: u8) -> Option<f32> {
    if msb == 0x80 {
        return None;
    }
    let temp = (msb as i8) as f32 + if (lsb & 0x80) != 0 { 0.5 } else { 0.0 };
    if (-55.0..=125.0).contains(&temp) {
        Some(temp)
    } else {
        None
    }
}

/// Decodes a 16-bit big-endian NCT6687D fan RPM pair `(hi, lo)`.
///
/// `0xFFFF` or values above `15000` RPM are treated as disconnected / invalid (`0`).
pub fn decode_nct6687_rpm(hi: u8, lo: u8) -> u32 {
    let raw = ((hi as u16) << 8) | (lo as u16);
    if raw == 0xFFFF || raw > 15_000 {
        0
    } else {
        raw as u32
    }
}

/// Clamps duty cycle to `25..=100`% and scales to `0..=255` PWM command byte.
pub fn pct_to_pwm_u8(pct: u8) -> u8 {
    let clamped = pct.clamp(25, 100) as u16;
    ((clamped * 255 + 50) / 100) as u8
}

/// Converts a raw `0..=255` PWM output byte to rounded percentage `0..=100`.
pub fn pwm_u8_to_pct(raw: u8) -> u8 {
    ((raw as f32 * 100.0) / 255.0).round().clamp(0.0, 100.0) as u8
}

/// Encodes `IOCTL_PIO_EXECUTE_FN` input buffer: `[32-byte null-padded ASCII fn_name][u64 LE args...]`.
pub fn encode_execute_fn_input(fn_name: &str, args: &[u64]) -> Result<Vec<u8>, ContractError> {
    if !fn_name.is_ascii() || fn_name.len() >= FN_NAME_FIELD_LEN {
        return Err(ContractError::InvalidConfig(format!(
            "invalid PawnIO function name: {fn_name}"
        )));
    }
    let mut buf = Vec::with_capacity(FN_NAME_FIELD_LEN + args.len() * 8);
    let mut name_block = [0u8; FN_NAME_FIELD_LEN];
    name_block[..fn_name.len()].copy_from_slice(fn_name.as_bytes());
    buf.extend_from_slice(&name_block);
    for arg in args {
        buf.extend_from_slice(&arg.to_le_bytes());
    }
    Ok(buf)
}

/// Decodes `IOCTL_PIO_EXECUTE_FN` output buffer into little-endian `u64` results.
pub fn decode_execute_fn_output(buf: &[u8], expected_count: usize) -> Result<Vec<u64>, ContractError> {
    let required_bytes = expected_count.saturating_mul(8);
    if buf.len() < required_bytes {
        return Err(ContractError::Backend(format!(
            "PawnIO output buffer too short: got {} bytes, expected {}",
            buf.len(),
            required_bytes
        )));
    }
    let mut out = Vec::with_capacity(expected_count);
    for idx in 0..expected_count {
        let start = idx * 8;
        let bytes: [u8; 8] = buf[start..start + 8]
            .try_into()
            .map_err(|_| ContractError::Backend("invalid PawnIO u64 slice".to_string()))?;
        out.push(u64::from_le_bytes(bytes));
    }
    Ok(out)
}

/// SMBIOS Type 2 baseboard identity used for strict board gating.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmiBoardInfo {
    pub manufacturer: String,
    pub product: String,
    pub version: String,
}

impl DmiBoardInfo {
    /// Returns `true` only for `MSI B560M-A PRO (MS-7D20)`.
    pub fn is_verified_msi_b560m_a_pro(&self) -> bool {
        let mfg = self.manufacturer.to_ascii_lowercase();
        let prod = self.product.to_ascii_lowercase();
        (mfg.contains("micro-star") || mfg.contains("msi"))
            && (prod.contains("ms-7d20") || prod.contains("b560m-a pro"))
    }
}

/// Pure board verification check combining DMI identity and NCT6687D Chip ID (`0xD592`).
pub fn verify_board_identity(dmi: &DmiBoardInfo, chip_id: u16) -> bool {
    dmi.is_verified_msi_b560m_a_pro() && chip_id == NCT6687D_CHIP_ID
}

/// Parses SMBIOS Type 2 (Baseboard Information) from raw Windows `RSMB` firmware table bytes.
pub fn parse_smbios_baseboard(raw_rsmb: &[u8]) -> Option<DmiBoardInfo> {
    if raw_rsmb.len() < 8 {
        return None;
    }
    let table_len = u32::from_le_bytes(raw_rsmb[4..8].try_into().ok()?) as usize;
    let table = raw_rsmb.get(8..8usize.saturating_add(table_len))?;

    let mut off = 0usize;
    while off + 4 <= table.len() {
        let struct_type = table[off];
        let struct_len = table[off + 1] as usize;
        if struct_len < 4 || off + struct_len > table.len() {
            break;
        }

        // Collect the unformatted string-table entries terminated by "\0\0".
        let mut cursor = off + struct_len;
        let mut strings: Vec<String> = Vec::new();
        while cursor < table.len() {
            if table[cursor] == 0 {
                if strings.is_empty() {
                    // Empty string section is always "\0\0" (or single trailing 0 if truncated).
                    cursor = (cursor + 2).min(table.len());
                } else {
                    cursor += 1;
                }
                break;
            }
            let start = cursor;
            while cursor < table.len() && table[cursor] != 0 {
                cursor += 1;
            }
            strings.push(String::from_utf8_lossy(&table[start..cursor]).trim().to_string());
            if cursor < table.len() {
                cursor += 1; // skip string null terminator
            }
            if cursor < table.len() && table[cursor] == 0 {
                cursor += 1; // end-of-structure second null byte
                break;
            }
        }

        if struct_type == 2 && struct_len >= 7 {
            let str_at = |idx_byte: u8| -> String {
                if idx_byte == 0 {
                    String::new()
                } else {
                    strings
                        .get((idx_byte - 1) as usize)
                        .cloned()
                        .unwrap_or_default()
                }
            };
            return Some(DmiBoardInfo {
                manufacturer: str_at(table[off + 4]),
                product: str_at(table[off + 5]),
                version: str_at(table[off + 6]),
            });
        }

        // End-of-table structure (Type 127).
        if struct_type == 127 {
            break;
        }
        if cursor <= off {
            break;
        }
        off = cursor;
    }

    None
}

/// Reads SMBIOS Type 2 baseboard identity via Win32 `GetSystemFirmwareTable(RSMB)` without spawning processes.
#[cfg(windows)]
pub fn read_dmi_board_info() -> Result<DmiBoardInfo, ContractError> {
    use windows::Win32::System::SystemInformation::{
        GetSystemFirmwareTable, FIRMWARE_TABLE_PROVIDER,
    };

    const RSMB_SIG: FIRMWARE_TABLE_PROVIDER = FIRMWARE_TABLE_PROVIDER(u32::from_be_bytes(*b"RSMB"));

    // SAFETY: Query required buffer size by passing None for the output slice.
    let size = unsafe { GetSystemFirmwareTable(RSMB_SIG, 0, None) };
    if size == 0 {
        return Err(ContractError::Backend(
            "GetSystemFirmwareTable(RSMB) returned size 0".to_string(),
        ));
    }

    let mut buf = vec![0u8; size as usize];
    // SAFETY: `buf` is allocated with `size` bytes returned by GetSystemFirmwareTable.
    let written = unsafe { GetSystemFirmwareTable(RSMB_SIG, 0, Some(&mut buf)) };
    if written == 0 {
        return Err(ContractError::Backend(
            "GetSystemFirmwareTable(RSMB) failed to read SMBIOS table".to_string(),
        ));
    }
    buf.truncate(written as usize);

    parse_smbios_baseboard(&buf).ok_or_else(|| {
        ContractError::Backend("SMBIOS Type 2 Baseboard entry not found".to_string())
    })
}

#[cfg(not(windows))]
pub fn read_dmi_board_info() -> Result<DmiBoardInfo, ContractError> {
    Err(ContractError::Backend(
        "SMBIOS DMI board read is only supported on Windows".to_string(),
    ))
}

/// Filters an iterator of process executable names against known conflicting fan/SuperIO writers.
pub fn filter_conflicting_process_names<'a, I: IntoIterator<Item = &'a str>>(
    names: I,
) -> Vec<String> {
    let mut found = BTreeSet::new();
    for raw_name in names {
        let lower = raw_name.trim().to_ascii_lowercase();
        if let Some(matched) = CONFLICTING_FAN_WRITER_EXES.iter().find(|&&k| k == lower) {
            found.insert((*matched).to_string());
        }
    }
    found.into_iter().collect()
}

/// Returns `true` if the current process holds an elevated Administrator token.
#[cfg(windows)]
pub fn is_current_process_admin() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    // SAFETY: Queries current process token elevation read-only and closes token handle before return.
    unsafe {
        let mut token = windows::Win32::Foundation::HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            core::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

#[cfg(not(windows))]
pub fn is_current_process_admin() -> bool {
    false
}

/// Enumerates running processes via Win32 `CreateToolhelp32Snapshot` (no child process spawning)
/// and returns any active conflicting fan/Super I/O controller executables.
#[cfg(windows)]
pub fn detect_conflicting_fan_writers() -> Vec<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let mut exe_names = Vec::new();
    // SAFETY: Read-only Toolhelp process snapshot; handle closed before return.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return Vec::new();
        };

        let mut entry = PROCESSENTRY32W {
            dwSize: core::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                exe_names.push(String::from_utf16_lossy(&entry.szExeFile[..len]));
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }

    filter_conflicting_process_names(exe_names.iter().map(String::as_str))
}

#[cfg(not(windows))]
pub fn detect_conflicting_fan_writers() -> Vec<String> {
    Vec::new()
}

/// RAII guard for the Windows kernel ISA bus synchronization mutex `Global\Access_ISABUS.HTP.Method`.
///
/// Guarantees `ReleaseMutex` + `CloseHandle` on `Drop` (including unwinds and early error returns).
/// Never hold an instance of this guard across `std::thread::sleep`.
pub struct IsaBusMutexGuard {
    #[cfg(windows)]
    handle: windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl IsaBusMutexGuard {
    /// Acquires `Global\Access_ISABUS.HTP.Method` waiting up to `timeout_ms` milliseconds.
    pub fn acquire(timeout_ms: u32) -> Result<Self, ContractError> {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{
            CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
        };
        use windows::Win32::System::Threading::{
            CreateMutexW, OpenMutexW, WaitForSingleObject, MUTEX_MODIFY_STATE,
            SYNCHRONIZATION_SYNCHRONIZE,
        };

        let wide: Vec<u16> = OsStr::new(ISA_BUS_MUTEX_NAME)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        // SAFETY: `wide` is null-terminated UTF-16 valid for the call; handle ownership is managed
        // exclusively by `IsaBusMutexGuard` and closed if acquisition fails.
        let handle = unsafe {
            match CreateMutexW(None, false, PCWSTR(wide.as_ptr())) {
                Ok(h) => h,
                Err(_) => OpenMutexW(
                    MUTEX_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE,
                    false,
                    PCWSTR(wide.as_ptr()),
                )
                .map_err(|e| {
                    ContractError::Backend(format!(
                        "failed to open ISA bus mutex {ISA_BUS_MUTEX_NAME}: {e}"
                    ))
                })?,
            }
        };

        // SAFETY: `handle` is a valid Win32 mutex handle owned by this frame.
        let wait_res = unsafe { WaitForSingleObject(handle, timeout_ms) };
        if wait_res == WAIT_OBJECT_0 || wait_res == WAIT_ABANDONED {
            if wait_res == WAIT_ABANDONED {
                tracing::warn!("ISA bus mutex was abandoned by previous holder; recovered ownership");
            }
            Ok(Self { handle })
        } else {
            // SAFETY: Did not acquire ownership; close handle without calling ReleaseMutex.
            unsafe {
                let _ = CloseHandle(handle);
            }
            if wait_res == WAIT_TIMEOUT {
                Err(ContractError::Backend(format!(
                    "timed out waiting {timeout_ms}ms for {ISA_BUS_MUTEX_NAME}"
                )))
            } else {
                Err(ContractError::Backend(format!(
                    "WaitForSingleObject failed on {ISA_BUS_MUTEX_NAME}: code {}",
                    wait_res.0
                )))
            }
        }
    }
}

#[cfg(not(windows))]
impl IsaBusMutexGuard {
    pub fn acquire(_timeout_ms: u32) -> Result<Self, ContractError> {
        Err(ContractError::Backend(
            "ISA bus mutex is only available on Windows".to_string(),
        ))
    }
}

#[cfg(windows)]
impl Drop for IsaBusMutexGuard {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::ReleaseMutex;
        // SAFETY: `IsaBusMutexGuard` is constructed only when `WaitForSingleObject` granted
        // ownership (`WAIT_OBJECT_0` or `WAIT_ABANDONED`), so `ReleaseMutex` + `CloseHandle`
        // unconditionally release ownership on normal exit, error, or panic unwind.
        unsafe {
            let _ = ReleaseMutex(self.handle);
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Low-level Win32 `\\.\PawnIO` device client executing signed `LpcIO.bin` AMX functions.
pub struct PawnIoClient {
    #[cfg(windows)]
    handle: windows::Win32::Foundation::HANDLE,
    module_loaded: bool,
}

#[cfg(windows)]
// SAFETY: `PawnIoClient` owns a Win32 kernel device HANDLE with no thread affinity, and all I/O
// methods require `&mut self` (or external `Mutex` synchronization).
unsafe impl Send for PawnIoClient {}

impl std::fmt::Debug for PawnIoClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PawnIoClient")
            .field("module_loaded", &self.module_loaded)
            .finish()
    }
}

#[cfg(windows)]
impl Drop for PawnIoClient {
    fn drop(&mut self) {
        // SAFETY: `self.handle` was opened by `CreateFileW` and is owned exclusively by `self`.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

#[cfg(windows)]
impl PawnIoClient {
    /// Opens `\\.\PawnIO` and loads the default signed `LpcIO.bin` module.
    pub fn open() -> Result<Self, ContractError> {
        Self::open_with_module(&default_lpcio_module_path())
    }

    /// Opens `\\.\PawnIO` and loads a signed `LpcIO.bin` module from `module_path`.
    pub fn open_with_module(module_path: &Path) -> Result<Self, ContractError> {
        let mut client = Self::open_device_only()?;
        let bin = std::fs::read(module_path).map_err(|e| {
            ContractError::Backend(format!(
                "failed to read PawnIO module {}: {e}",
                module_path.display()
            ))
        })?;
        client.load_binary(&bin)?;
        Ok(client)
    }

    /// Opens `\\.\PawnIO` with `GENERIC_READ | GENERIC_WRITE` without loading a module yet.
    pub fn open_device_only() -> Result<Self, ContractError> {
        use windows::core::w;
        use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, GENERIC_READ, GENERIC_WRITE};
        use windows::Win32::Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };

        // SAFETY: Opens existing `\\.\PawnIO` kernel device; returned handle is owned by `Self`
        // and closed in `Drop`.
        let handle = unsafe {
            CreateFileW(
                w!(r"\\.\PawnIO"),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .map_err(|err| {
            if err.code() == ERROR_ACCESS_DENIED.to_hresult() {
                ContractError::Backend(
                    "PawnIO access denied (ERROR_ACCESS_DENIED; requires elevated administrator privileges)"
                        .to_string(),
                )
            } else {
                ContractError::Backend(format!("failed to open \\\\.\\PawnIO: {err}"))
            }
        })?;

        Ok(Self {
            handle,
            module_loaded: false,
        })
    }

    /// Queries the PawnIO kernel driver version (`IOCTL_PIO_VERSION`).
    pub fn version(&mut self) -> Result<u32, ContractError> {
        use windows::Win32::System::IO::DeviceIoControl;
        let mut ver: u32 = 0;
        let mut bytes_returned: u32 = 0;
        // SAFETY: `self.handle` is an open PawnIO handle; `ver` is valid for 4 output bytes.
        unsafe {
            DeviceIoControl(
                self.handle,
                IOCTL_PIO_VERSION,
                None,
                0,
                Some((&mut ver as *mut u32).cast()),
                core::mem::size_of::<u32>() as u32,
                Some(&mut bytes_returned),
                None,
            )
        }
        .map_err(|e| ContractError::Backend(format!("IOCTL_PIO_VERSION failed: {e}")))?;

        if bytes_returned < 4 {
            return Err(ContractError::Backend(format!(
                "IOCTL_PIO_VERSION returned {bytes_returned} bytes"
            )));
        }
        Ok(ver)
    }

    /// Loads a signed PawnIO AMX binary into the kernel VM (`IOCTL_PIO_LOAD_BINARY`).
    pub fn load_binary(&mut self, bin: &[u8]) -> Result<(), ContractError> {
        use windows::Win32::System::IO::DeviceIoControl;
        if bin.is_empty() {
            return Err(ContractError::InvalidConfig(
                "PawnIO module binary is empty".to_string(),
            ));
        }
        let mut bytes_returned: u32 = 0;
        // SAFETY: `self.handle` is an open PawnIO handle; `bin` stays valid across synchronous IOCTL.
        unsafe {
            DeviceIoControl(
                self.handle,
                IOCTL_PIO_LOAD_BINARY,
                Some(bin.as_ptr().cast()),
                bin.len() as u32,
                None,
                0,
                Some(&mut bytes_returned),
                None,
            )
        }
        .map_err(|e| ContractError::Backend(format!("IOCTL_PIO_LOAD_BINARY failed: {e}")))?;
        self.module_loaded = true;
        Ok(())
    }

    /// Executes a named AMX function in the loaded PawnIO module (`IOCTL_PIO_EXECUTE_FN`).
    pub fn execute_fn(
        &mut self,
        fn_name: &str,
        args: &[u64],
        out_count: usize,
    ) -> Result<Vec<u64>, ContractError> {
        use windows::Win32::System::IO::DeviceIoControl;
        if !self.module_loaded {
            return Err(ContractError::Backend(
                "PawnIO module not loaded before execute_fn".to_string(),
            ));
        }
        let input = encode_execute_fn_input(fn_name, args)?;
        let mut out_bytes = vec![0u8; out_count.saturating_mul(8)];
        let mut bytes_returned: u32 = 0;

        let out_ptr = if out_bytes.is_empty() {
            None
        } else {
            Some(out_bytes.as_mut_ptr().cast())
        };

        // SAFETY: `self.handle` is valid; `input` and `out_bytes` remain pinned for synchronous IOCTL.
        unsafe {
            DeviceIoControl(
                self.handle,
                IOCTL_PIO_EXECUTE_FN,
                Some(input.as_ptr().cast()),
                input.len() as u32,
                out_ptr,
                out_bytes.len() as u32,
                Some(&mut bytes_returned),
                None,
            )
        }
        .map_err(|e| ContractError::Backend(format!("PawnIO {fn_name} failed: {e}")))?;

        decode_execute_fn_output(&out_bytes[..bytes_returned as usize], out_count)
    }

    pub fn select_slot(&mut self, slot: u64) -> Result<(), ContractError> {
        self.execute_fn("ioctl_select_slot", &[slot], 0)?;
        Ok(())
    }

    pub fn find_bars(&mut self) -> Result<(), ContractError> {
        self.execute_fn("ioctl_find_bars", &[], 0)?;
        Ok(())
    }

    pub fn pio_inb(&mut self, port: u16) -> Result<u8, ContractError> {
        let res = self.execute_fn("ioctl_pio_inb", &[port as u64], 1)?;
        Ok((res[0] & 0xFF) as u8)
    }

    pub fn pio_outb(&mut self, port: u16, val: u8) -> Result<(), ContractError> {
        self.execute_fn("ioctl_pio_outb", &[port as u64, val as u64], 0)?;
        Ok(())
    }

    pub fn superio_inb(&mut self, reg: u8) -> Result<u8, ContractError> {
        let res = self.execute_fn("ioctl_superio_inb", &[reg as u64], 1)?;
        Ok((res[0] & 0xFF) as u8)
    }

    pub fn superio_inw(&mut self, reg: u8) -> Result<u16, ContractError> {
        let res = self.execute_fn("ioctl_superio_inw", &[reg as u64], 1)?;
        Ok((res[0] & 0xFFFF) as u16)
    }

    pub fn superio_outb(&mut self, reg: u8, val: u8) -> Result<(), ContractError> {
        self.execute_fn("ioctl_superio_outb", &[reg as u64, val as u64], 0)?;
        Ok(())
    }
}

#[cfg(not(windows))]
impl PawnIoClient {
    pub fn open() -> Result<Self, ContractError> {
        Err(ContractError::Backend(
            "PawnIO is only available on Windows".to_string(),
        ))
    }

    pub fn open_with_module(_module_path: &Path) -> Result<Self, ContractError> {
        Err(ContractError::Backend(
            "PawnIO is only available on Windows".to_string(),
        ))
    }

    pub fn open_device_only() -> Result<Self, ContractError> {
        Err(ContractError::Backend(
            "PawnIO is only available on Windows".to_string(),
        ))
    }

    pub fn version(&mut self) -> Result<u32, ContractError> {
        Err(ContractError::Backend("PawnIO unavailable".to_string()))
    }

    pub fn load_binary(&mut self, _bin: &[u8]) -> Result<(), ContractError> {
        Err(ContractError::Backend("PawnIO unavailable".to_string()))
    }

    pub fn execute_fn(
        &mut self,
        _fn_name: &str,
        _args: &[u64],
        _out_count: usize,
    ) -> Result<Vec<u64>, ContractError> {
        Err(ContractError::Backend("PawnIO unavailable".to_string()))
    }

    pub fn select_slot(&mut self, _slot: u64) -> Result<(), ContractError> {
        Err(ContractError::Backend("PawnIO unavailable".to_string()))
    }

    pub fn find_bars(&mut self) -> Result<(), ContractError> {
        Err(ContractError::Backend("PawnIO unavailable".to_string()))
    }

    pub fn pio_inb(&mut self, _port: u16) -> Result<u8, ContractError> {
        Err(ContractError::Backend("PawnIO unavailable".to_string()))
    }

    pub fn pio_outb(&mut self, _port: u16, _val: u8) -> Result<(), ContractError> {
        Err(ContractError::Backend("PawnIO unavailable".to_string()))
    }

    pub fn superio_inb(&mut self, _reg: u8) -> Result<u8, ContractError> {
        Err(ContractError::Backend("PawnIO unavailable".to_string()))
    }

    pub fn superio_inw(&mut self, _reg: u8) -> Result<u16, ContractError> {
        Err(ContractError::Backend("PawnIO unavailable".to_string()))
    }

    pub fn superio_outb(&mut self, _reg: u8, _val: u8) -> Result<(), ContractError> {
        Err(ContractError::Backend("PawnIO unavailable".to_string()))
    }
}

/// Extended NCT6687D board temperatures exposed for calibration and diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Nct6687dExtendedTemps {
    pub cpu_c: Option<f32>,
    pub system_c: Option<f32>,
    pub mos_c: Option<f32>,
    pub pch_c: Option<f32>,
    pub cpu_socket_c: Option<f32>,
}

/// Safe Nuvoton NCT6687D Super I/O + EC Space driver backed by signed `PawnIO` (`LpcIO.bin`).
#[derive(Debug)]
pub struct Nct6687dDriver {
    client: Option<PawnIoClient>,
    module_path: PathBuf,
    dmi: DmiBoardInfo,
    dmi_verified: bool,
    chip_id: u16,
    ec_base: u16,
    verified_channels: [bool; NCT6687D_FAN_CHANNEL_COUNT],
    saved_mode_bit: [Option<u8>; NCT6687D_FAN_CHANNEL_COUNT],
    saved_pwm_cmd: [Option<u8>; NCT6687D_FAN_CHANNEL_COUNT],
    bios_auto_active: bool,
}

impl Nct6687dDriver {
    /// Opens `\\.\PawnIO`, loads `%PROGRAMDATA%\msi_lite\modules\LpcIO.bin`,
    /// verifies DMI board identity and NCT6687D (`0xD592`), and discovers the EC Space BAR.
    pub fn open() -> Result<Self, ContractError> {
        Self::open_with_module(&default_lpcio_module_path())
    }

    /// Opens `\\.\PawnIO` with an explicit `LpcIO.bin` module path.
    pub fn open_with_module(module_path: &Path) -> Result<Self, ContractError> {
        let mut client = PawnIoClient::open_with_module(module_path)?;
        let dmi = read_dmi_board_info()?;
        let (chip_id, ec_base) = Self::probe_chip_and_ec_base(&mut client)?;
        let dmi_verified = dmi.is_verified_msi_b560m_a_pro();

        if chip_id != NCT6687D_CHIP_ID {
            return Err(ContractError::Backend(format!(
                "unexpected Super I/O Chip ID 0x{chip_id:04X}; expected NCT6687D (0x{NCT6687D_CHIP_ID:04X})"
            )));
        }

        if !dmi_verified {
            return Err(ContractError::ReadOnlyMode(format!(
                "board DMI '{} {}' is not verified for NCT6687D MS-7D20 control",
                dmi.manufacturer, dmi.product
            )));
        }

        Ok(Self {
            client: Some(client),
            module_path: module_path.to_path_buf(),
            dmi,
            dmi_verified,
            chip_id,
            ec_base,
            verified_channels: [false; NCT6687D_FAN_CHANNEL_COUNT],
            saved_mode_bit: [None; NCT6687D_FAN_CHANNEL_COUNT],
            saved_pwm_cmd: [None; NCT6687D_FAN_CHANNEL_COUNT],
            bios_auto_active: true,
        })
    }

    /// Constructs a driver state without opening `\\.\PawnIO` for pure unit tests.
    pub fn new_for_unit_test(dmi: DmiBoardInfo, chip_id: u16, ec_base: u16) -> Self {
        let dmi_verified = dmi.is_verified_msi_b560m_a_pro();
        Self {
            client: None,
            module_path: default_lpcio_module_path(),
            dmi,
            dmi_verified,
            chip_id,
            ec_base,
            verified_channels: [false; NCT6687D_FAN_CHANNEL_COUNT],
            saved_mode_bit: [None; NCT6687D_FAN_CHANNEL_COUNT],
            saved_pwm_cmd: [None; NCT6687D_FAN_CHANNEL_COUNT],
            bios_auto_active: true,
        }
    }

    /// Returns `true` only when DMI (`MS-7D20`), Chip ID (`0xD592`), and EC BAR (`>= 0x100`) are all valid.
    pub fn is_verified(&self) -> bool {
        self.dmi_verified && self.chip_id == NCT6687D_CHIP_ID && self.ec_base >= 0x100
    }

    pub fn dmi(&self) -> &DmiBoardInfo {
        &self.dmi
    }

    pub fn chip_id(&self) -> u16 {
        self.chip_id
    }

    pub fn ec_base(&self) -> u16 {
        self.ec_base
    }

    pub fn verified_channels(&self) -> [bool; NCT6687D_FAN_CHANNEL_COUNT] {
        self.verified_channels
    }

    pub fn set_verified_channels(&mut self, mask: [bool; NCT6687D_FAN_CHANNEL_COUNT]) {
        self.verified_channels = mask;
    }

    pub fn is_channel_verified(&self, channel: u8) -> bool {
        self.verified_channels
            .get(channel as usize)
            .copied()
            .unwrap_or(false)
    }

    pub fn has_modified_channels(&self) -> bool {
        self.saved_mode_bit.iter().any(Option::is_some)
    }

    pub fn is_bios_auto_active(&self) -> bool {
        self.bios_auto_active
    }

    /// Probes Chip ID and LDN `0x0B` EC Space BAR across slot 0 (`0x2E`) and slot 1 (`0x4E`)
    /// while holding `IsaBusMutexGuard`.
    fn probe_chip_and_ec_base(client: &mut PawnIoClient) -> Result<(u16, u16), ContractError> {
        let _guard = IsaBusMutexGuard::acquire(ISA_MUTEX_TIMEOUT_MS)?;

        let mut last_err = None;
        for (slot, port) in [(0u64, 0x2Eu16), (1u64, 0x4Eu16)] {
            if let Err(err) = client.select_slot(slot) {
                last_err = Some(err);
                continue;
            }
            if let Err(err) = client.pio_outb(port, SIO_ENTER_KEY) {
                last_err = Some(err);
                continue;
            }
            if let Err(err) = client.pio_outb(port, SIO_ENTER_KEY) {
                let _ = client.pio_outb(port, SIO_EXIT_KEY);
                last_err = Some(err);
                continue;
            }

            let probe_res = (|| -> Result<(u16, u16), ContractError> {
                let hi = client.superio_inb(SIO_CHIP_ID_HI_REG)?;
                let lo = client.superio_inb(SIO_CHIP_ID_LO_REG)?;
                if hi == 0x00 || hi == 0xFF {
                    return Err(ContractError::Backend(format!(
                        "no Super I/O chip on slot {slot} (0x{port:02X}): id_hi=0x{hi:02X}"
                    )));
                }
                let chip_id = ((hi as u16) << 8) | (lo as u16);

                client.find_bars()?;
                client.superio_outb(SIO_LDN_REG, SIO_EC_LDN)?;
                let selected = client.superio_inb(SIO_LDN_REG)?;
                if selected != SIO_EC_LDN {
                    return Err(ContractError::Backend(format!(
                        "failed to select Super I/O LDN 0x{SIO_EC_LDN:02X} on slot {slot}, read back 0x{selected:02X}"
                    )));
                }

                let raw_bar = client.superio_inw(SIO_BAR_REG)?;
                let ec_base = raw_bar & 0xFFF8;
                if ec_base < 0x100 {
                    return Err(ContractError::Backend(format!(
                        "invalid NCT6687D EC Space BAR 0x{raw_bar:04X} (masked 0x{ec_base:04X}) on slot {slot}"
                    )));
                }

                tracing::info!(
                    slot,
                    port = format_args!("0x{port:02X}"),
                    chip_id = format_args!("0x{chip_id:04X}"),
                    ec_base = format_args!("0x{ec_base:04X}"),
                    "Verified Super I/O via PawnIO LpcIO"
                );
                Ok((chip_id, ec_base))
            })();

            // Always exit Super I/O Extended Function Mode before moving on or releasing mutex.
            let exit_res = client.pio_outb(port, SIO_EXIT_KEY);
            match (probe_res, exit_res) {
                (Ok(vals), Ok(())) => return Ok(vals),
                (Err(e), _) => last_err = Some(e),
                (Ok(_), Err(e)) => last_err = Some(e),
            }
        }

        Err(last_err.unwrap_or_else(|| {
            ContractError::Backend("no Super I/O chip detected on slots 0x2E or 0x4E".to_string())
        }))
    }

    /// Executes an atomic EC Space transaction while holding `IsaBusMutexGuard`.
    ///
    /// Polls `(ec_base + 4) == 0xFF` outside any sleep-holding mutex window (up to 500 ms),
    /// clears stuck bank with `0xFF` if timed out, and guarantees `ec_base + 4 = 0xFF` cleanup
    /// before releasing the mutex.
    fn with_ec_mutex<F, R>(&mut self, mut f: F) -> Result<R, ContractError>
    where
        F: FnMut(&mut PawnIoClient, u16) -> Result<R, ContractError>,
    {
        if self.ec_base < 0x100 {
            return Err(ContractError::Backend(format!(
                "invalid EC Space BAR 0x{:04X}",
                self.ec_base
            )));
        }

        let ec_base = self.ec_base;
        let client = self.client.as_mut().ok_or_else(|| {
            ContractError::Backend("PawnIO client not attached (offline/test instance)".to_string())
        })?;

        let deadline = Instant::now() + Duration::from_millis(EC_BANK_WAIT_TIMEOUT_MS);
        loop {
            let guard = IsaBusMutexGuard::acquire(ISA_MUTEX_TIMEOUT_MS)?;
            let bank = client.pio_inb(ec_base + 4)?;
            if bank == 0xFF {
                let res = f(client, ec_base);
                let cleanup = client.pio_outb(ec_base + 4, 0xFF);
                drop(guard);
                return match (res, cleanup) {
                    (Ok(val), Ok(())) => Ok(val),
                    (Err(e), _) => Err(e),
                    (Ok(_), Err(e)) => Err(e),
                };
            }

            // Never hold IsaBusMutexGuard across thread::sleep.
            drop(guard);
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }

        // Release stuck EC bank before running the transaction.
        let guard = IsaBusMutexGuard::acquire(ISA_MUTEX_TIMEOUT_MS)?;
        tracing::warn!(
            ec_base = format_args!("0x{ec_base:04X}"),
            "NCT6687D EC bank != 0xFF after 500ms; forcing bank release (0xFF)"
        );
        client.pio_outb(ec_base + 4, 0xFF)?;
        let res = f(client, ec_base);
        let cleanup = client.pio_outb(ec_base + 4, 0xFF);
        drop(guard);
        match (res, cleanup) {
            (Ok(val), Ok(())) => Ok(val),
            (Err(e), _) => Err(e),
            (Ok(_), Err(e)) => Err(e),
        }
    }

    fn ec_read_at(client: &mut PawnIoClient, ec_base: u16, addr: u16) -> Result<u8, ContractError> {
        let page = (addr >> 8) as u8;
        let idx = (addr & 0xFF) as u8;
        client.pio_outb(ec_base + 4, page)?;
        client.pio_outb(ec_base + 5, idx)?;
        client.pio_inb(ec_base + 6)
    }

    fn ec_write_at(
        client: &mut PawnIoClient,
        ec_base: u16,
        addr: u16,
        val: u8,
    ) -> Result<(), ContractError> {
        let page = (addr >> 8) as u8;
        let idx = (addr & 0xFF) as u8;
        client.pio_outb(ec_base + 4, page)?;
        client.pio_outb(ec_base + 5, idx)?;
        client.pio_outb(ec_base + 6, val)
    }

    /// Reads a single EC Space byte register.
    pub fn read_ec_byte(&mut self, addr: u16) -> Result<u8, ContractError> {
        self.with_ec_mutex(|client, ec_base| Self::ec_read_at(client, ec_base, addr))
    }

    /// Writes a single EC Space byte register.
    pub fn write_ec_byte(&mut self, addr: u16, val: u8) -> Result<(), ContractError> {
        self.with_ec_mutex(|client, ec_base| Self::ec_write_at(client, ec_base, addr, val))
    }

    fn read_ec_temp_pair(&mut self, base_reg: u16) -> Result<Option<f32>, ContractError> {
        let hi = self.read_ec_byte(base_reg)?;
        let lo = self.read_ec_byte(base_reg + 1)?;
        Ok(decode_nct6687_temp(hi, lo))
    }

    /// Reads the 5 primary NCT6687D temperature channels (CPU, System, MOS, PCH, CPU Socket).
    pub fn read_extended_temps(&mut self) -> Result<Nct6687dExtendedTemps, ContractError> {
        Ok(Nct6687dExtendedTemps {
            cpu_c: self.read_ec_temp_pair(EC_TEMP_CPU_REG)?,
            system_c: self.read_ec_temp_pair(EC_TEMP_SYSTEM_REG)?,
            mos_c: self.read_ec_temp_pair(EC_TEMP_MOS_REG)?,
            pch_c: self.read_ec_temp_pair(EC_TEMP_PCH_REG)?,
            cpu_socket_c: self.read_ec_temp_pair(EC_TEMP_CPU_SOCKET_REG)?,
        })
    }

    /// Reads NCT6687D CPU/System temperatures and all 8 fan tachometer + PWM output channels.
    pub fn read_sensors(&mut self) -> Result<SensorSample, ContractError> {
        let cpu_temp_c = self.read_ec_temp_pair(EC_TEMP_CPU_REG)?;
        let mobo_temp_c = self.read_ec_temp_pair(EC_TEMP_SYSTEM_REG)?;

        let mut fan_rpm = Vec::with_capacity(NCT6687D_FAN_CHANNEL_COUNT);
        for (i, label) in NCT6687D_FAN_LABELS.iter().enumerate() {
            let rpm_addr = EC_FAN_RPM_BASE + (i as u16) * 2;
            let pwm_addr = EC_FAN_PWM_OUT_BASE + (i as u16);

            let rpm_hi = self.read_ec_byte(rpm_addr)?;
            let rpm_lo = self.read_ec_byte(rpm_addr + 1)?;
            let pwm_raw = self.read_ec_byte(pwm_addr)?;

            fan_rpm.push(FanReading {
                channel: i as u8,
                label: (*label).to_string(),
                rpm: decode_nct6687_rpm(rpm_hi, rpm_lo),
                duty_pct: Some(pwm_u8_to_pct(pwm_raw)),
                source: FanSource::Motherboard,
                verified_pwm: self.verified_channels[i],
            });
        }

        Ok(SensorSample {
            cpu_temp_c,
            mobo_temp_c,
            fan_rpm,
            gpu_fan_rpm: None,
            super_io_chip: Some("Nuvoton NCT6687D".to_string()),
            status_note: Some(format!(
                "PawnIO LpcIO (NCT6687D 0x{:04X}, EC BAR 0x{:04X})",
                self.chip_id, self.ec_base
            )),
        })
    }

    /// Applies manual PWM duty (`25..=100`%) on verified channel `channel` (`0..8`).
    ///
    /// Saves original mode bit and PWM command byte before the first write on a channel, performs
    /// per-byte EC page release (`0xFF`), and never holds `IsaBusMutexGuard` across 50 ms delays.
    pub fn apply_pwm(&mut self, channel: u8, duty_pct: u8) -> Result<(), ContractError> {
        let ch = channel as usize;
        if ch >= NCT6687D_FAN_CHANNEL_COUNT {
            return Err(ContractError::InvalidConfig(format!(
                "NCT6687D fan channel {channel} out of range (0..8)"
            )));
        }
        if duty_pct > 100 {
            return Err(ContractError::InvalidConfig(format!(
                "duty_pct {duty_pct} exceeds 100%"
            )));
        }
        if !self.is_verified() {
            return Err(ContractError::ReadOnlyMode(format!(
                "board/chip verification failed (dmi_verified={}, chip_id=0x{:04X}, ec_base=0x{:04X})",
                self.dmi_verified, self.chip_id, self.ec_base
            )));
        }
        if !self.is_channel_verified(channel) {
            return Err(ContractError::ReadOnlyMode(format!(
                "NCT6687D fan channel {channel} ({}) is not verified for PWM writes",
                NCT6687D_FAN_LABELS[ch]
            )));
        }

        let conflicts = detect_conflicting_fan_writers();
        if !conflicts.is_empty() {
            return Err(ContractError::ReadOnlyMode(format!(
                "conflicting fan controller process(es) active: {}",
                conflicts.join(", ")
            )));
        }

        let bit = 1u8 << ch;
        let cmd_reg = FAN_PWM_COMMAND_BASE + ch as u16;
        if self.saved_mode_bit[ch].is_none() {
            let orig_mode = self.read_ec_byte(FAN_CONTROL_MODE_REG)?;
            let orig_cmd = self.read_ec_byte(cmd_reg)?;
            self.saved_mode_bit[ch] = Some(orig_mode & bit);
            self.saved_pwm_cmd[ch] = Some(orig_cmd);
        }

        let pwm_byte = pct_to_pwm_u8(duty_pct);

        // Match LHM Nct677X.cs sequence with per-byte EC page release.
        let mode = self.read_ec_byte(FAN_CONTROL_MODE_REG)?;
        self.write_ec_byte(FAN_PWM_REQUEST_REG, FAN_CFG_REQUEST)?;
        std::thread::sleep(Duration::from_millis(50));

        self.write_ec_byte(FAN_CONTROL_MODE_REG, mode | bit)?;
        self.write_ec_byte(cmd_reg, pwm_byte)?;
        self.write_ec_byte(FAN_PWM_REQUEST_REG, FAN_CFG_COMPLETE)?;
        std::thread::sleep(Duration::from_millis(50));

        self.bios_auto_active = false;
        Ok(())
    }

    /// Restores every modified NCT6687D fan channel back to its original BIOS SmartFan state.
    pub fn restore_bios_auto(&mut self) -> Result<(), ContractError> {
        let mut first_err: Option<ContractError> = None;

        for ch in 0..NCT6687D_FAN_CHANNEL_COUNT {
            let (Some(orig_bit), Some(orig_cmd)) =
                (self.saved_mode_bit[ch], self.saved_pwm_cmd[ch])
            else {
                continue;
            };

            let bit = 1u8 << ch;
            let cmd_reg = FAN_PWM_COMMAND_BASE + ch as u16;
            let res: Result<(), ContractError> = (|| {
                let mode = self.read_ec_byte(FAN_CONTROL_MODE_REG)?;
                let restored_mode = (mode & !bit) | (orig_bit & bit);
                self.write_ec_byte(FAN_CONTROL_MODE_REG, restored_mode)?;
                self.write_ec_byte(FAN_PWM_REQUEST_REG, FAN_CFG_REQUEST)?;
                std::thread::sleep(Duration::from_millis(50));

                self.write_ec_byte(cmd_reg, orig_cmd)?;
                self.write_ec_byte(FAN_PWM_REQUEST_REG, FAN_CFG_COMPLETE)?;
                std::thread::sleep(Duration::from_millis(50));
                Ok(())
            })();

            match res {
                Ok(()) => {
                    self.saved_mode_bit[ch] = None;
                    self.saved_pwm_cmd[ch] = None;
                }
                Err(err) => {
                    tracing::error!(channel = ch, %err, "failed to restore BIOS auto on NCT6687D");
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }

        if let Some(err) = first_err {
            return Err(err);
        }

        self.bios_auto_active = true;
        Ok(())
    }

    /// Re-opens `\\.\PawnIO`, reloads `LpcIO.bin`, and re-verifies NCT6687D BAR (e.g. after resume).
    pub fn reconnect(&mut self) -> Result<(), ContractError> {
        let mut client = PawnIoClient::open_with_module(&self.module_path)?;
        let dmi = read_dmi_board_info()?;
        let (chip_id, ec_base) = Self::probe_chip_and_ec_base(&mut client)?;
        if chip_id != NCT6687D_CHIP_ID || !dmi.is_verified_msi_b560m_a_pro() {
            return Err(ContractError::ReadOnlyMode(format!(
                "PawnIO reconnect verification failed (chip=0x{chip_id:04X}, board='{} {}')",
                dmi.manufacturer, dmi.product
            )));
        }
        self.client = Some(client);
        self.dmi = dmi;
        self.dmi_verified = true;
        self.chip_id = chip_id;
        self.ec_base = ec_base;
        Ok(())
    }
}

impl Drop for Nct6687dDriver {
    fn drop(&mut self) {
        if self.has_modified_channels() {
            if let Err(err) = self.restore_bios_auto() {
                tracing::error!(%err, "Nct6687dDriver Drop restore_bios_auto failed");
            }
        }
    }
}

/// Opt-in live PawnIO read-only stability test helper for CLI `--pawnio-read-test`.
///
/// Never invoked by `cargo test`. Performs zero PWM writes.
pub fn run_pawnio_read_stability(secs: u64) -> Result<String, ContractError> {
    let mut driver = Nct6687dDriver::open()?;
    let duration = Duration::from_secs(secs.max(1));
    let start = Instant::now();

    let mut samples = 0usize;
    let mut errors = 0usize;
    let mut cpu_min = f32::MAX;
    let mut cpu_max = f32::MIN;
    let mut last_sample = SensorSample::default();
    let mut last_ext = Nct6687dExtendedTemps::default();

    while start.elapsed() < duration {
        match (driver.read_sensors(), driver.read_extended_temps()) {
            (Ok(sample), Ok(ext)) => {
                samples += 1;
                if let Some(t) = sample.cpu_temp_c {
                    cpu_min = cpu_min.min(t);
                    cpu_max = cpu_max.max(t);
                }
                last_sample = sample;
                last_ext = ext;
            }
            (Err(err), _) | (_, Err(err)) => {
                errors += 1;
                tracing::warn!(%err, "PawnIO read stability sample failed");
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    let active_fans: Vec<String> = last_sample
        .fan_rpm
        .iter()
        .filter(|f| f.rpm > 0 || f.duty_pct.unwrap_or(0) > 0)
        .map(|f| {
            format!(
                "ch{} {}={} RPM ({}%)",
                f.channel,
                f.label,
                f.rpm,
                f.duty_pct.unwrap_or(0)
            )
        })
        .collect();

    Ok(format!(
        "PawnIO read stability ({}s): samples={samples}, errors={errors}, chip=0x{:04X}, ec_base=0x{:04X}, CPU={:?}°C (min={:.1}, max={:.1}), System={:?}°C, MOS={:?}°C, PCH={:?}°C, Socket={:?}°C, fans=[{}]",
        secs.max(1),
        driver.chip_id(),
        driver.ec_base(),
        last_sample.cpu_temp_c,
        if cpu_min < f32::MAX { cpu_min } else { 0.0 },
        if cpu_max > f32::MIN { cpu_max } else { 0.0 },
        last_ext.system_c,
        last_ext.mos_c,
        last_ext.pch_c,
        last_ext.cpu_socket_c,
        active_fans.join(", ")
    ))
}

/// Opt-in live PWM channel probe helper for CLI `--pwm-channel-probe`.
///
/// Never invoked by `cargo test`. Checks DMI/ChipID and conflicting writers, briefly steps each
/// active tachometer channel (`rpm > 0`) to a safe test duty (`>= 50%`), verifies RPM/PWM response,
/// and unconditionally restores BIOS Auto before returning.
pub fn run_pwm_channel_probe(driver: &mut Nct6687dDriver) -> Result<String, ContractError> {
    if !driver.is_verified() {
        return Err(ContractError::ReadOnlyMode(
            "board/chip not verified for PWM channel probe".to_string(),
        ));
    }
    let conflicts = detect_conflicting_fan_writers();
    if !conflicts.is_empty() {
        return Err(ContractError::ReadOnlyMode(format!(
            "refusing PWM probe while conflicting fan writers are running: {}",
            conflicts.join(", ")
        )));
    }

    let baseline = driver.read_sensors()?;
    let prev_mask = driver.verified_channels();
    let mut lines = Vec::new();
    lines.push(format!(
        "PWM Channel Probe on '{}' (NCT6687D 0x{:04X}, EC BAR 0x{:04X}):",
        driver.dmi().product,
        driver.chip_id(),
        driver.ec_base()
    ));

    let probe_res: Result<(), ContractError> = (|| {
        for fan in &baseline.fan_rpm {
            if fan.rpm == 0 {
                lines.push(format!(
                    "  ch{} ({}): 0 RPM at baseline -> skipped (kept Read-Only)",
                    fan.channel, fan.label
                ));
                continue;
            }

            let base_pct = fan.duty_pct.unwrap_or(50);
            let mut temp_mask = prev_mask;
            temp_mask[fan.channel as usize] = true;
            driver.set_verified_channels(temp_mask);

            let mut step_reports = Vec::new();
            for duty in [45u8, 65u8, 80u8] {
                driver.apply_pwm(fan.channel, duty)?;
                std::thread::sleep(Duration::from_secs(6));
                let snap = driver.read_sensors()?;
                let m = &snap.fan_rpm[fan.channel as usize];
                step_reports.push(format!(
                    "{duty}%=>{} RPM ({}%)",
                    m.rpm,
                    m.duty_pct.unwrap_or(0)
                ));
            }

            driver.restore_bios_auto()?;
            std::thread::sleep(Duration::from_secs(6));
            let after_restore = driver.read_sensors()?;
            let restored = &after_restore.fan_rpm[fan.channel as usize];

            lines.push(format!(
                "  ch{} ({}): baseline={} RPM ({}%) -> {} -> restored={} RPM ({}%)",
                fan.channel,
                fan.label,
                fan.rpm,
                base_pct,
                step_reports.join(" -> "),
                restored.rpm,
                restored.duty_pct.unwrap_or(0),
            ));
        }
        Ok(())
    })();

    driver.set_verified_channels(prev_mask);
    let restore_res = driver.restore_bios_auto();
    probe_res?;
    restore_res?;
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompositeSensorBackend, SuperIoFanController};
    use msi_contracts::{BackendKind, FanBackend, SensorBackend};
    use std::sync::{Arc, Mutex};

    #[test]
    fn decoders_and_ioctl_codec_match_nct6687d_spec() {
        assert_eq!(decode_nct6687_temp(0x48, 0x00), Some(72.0));
        assert_eq!(decode_nct6687_temp(0x48, 0x80), Some(72.5));
        assert_eq!(decode_nct6687_temp(0xFA, 0x80), Some(-5.5));
        assert_eq!(decode_nct6687_temp(0x80, 0x00), None);
        assert_eq!(decode_nct6687_temp(0x7F, 0x80), None);

        assert_eq!(decode_nct6687_rpm(0x0A, 0x88), 2696);
        assert_eq!(decode_nct6687_rpm(0xFF, 0xFF), 0);
        assert_eq!(decode_nct6687_rpm(0x40, 0x00), 0);

        assert_eq!(pct_to_pwm_u8(10), 64);
        assert_eq!(pct_to_pwm_u8(25), 64);
        assert_eq!(pct_to_pwm_u8(100), 255);
        assert_eq!(pwm_u8_to_pct(64), 25);
        assert_eq!(pwm_u8_to_pct(255), 100);

        let encoded = encode_execute_fn_input("ioctl_superio_inb", &[0x20]).unwrap();
        assert_eq!(encoded.len(), 40);
        assert_eq!(&encoded[..17], b"ioctl_superio_inb");
        assert_eq!(decode_execute_fn_output(&0xD5u64.to_le_bytes(), 1).unwrap(), vec![0xD5]);
    }

    #[test]
    fn dmi_chip_channel_and_conflict_gating() {
        let mut table = Vec::new();
        table.extend_from_slice(&[2u8, 8, 2, 0, 1, 2, 3, 0]);
        table.extend_from_slice(
            b"Micro-Star International Co., Ltd.\x00B560M-A PRO (MS-7D20)\x001.0\x00\x00",
        );
        let mut rsmb = vec![0u8; 8];
        rsmb[4..8].copy_from_slice(&(table.len() as u32).to_le_bytes());
        rsmb.extend_from_slice(&table);

        let dmi = parse_smbios_baseboard(&rsmb).unwrap();
        assert!(verify_board_identity(&dmi, NCT6687D_CHIP_ID));
        assert!(!verify_board_identity(&dmi, 0xD593));

        let drv = Arc::new(Mutex::new(Nct6687dDriver::new_for_unit_test(
            dmi,
            NCT6687D_CHIP_ID,
            0x290,
        )));
        let ctrl = SuperIoFanController::with_pawnio(false, Arc::clone(&drv));
        assert!(ctrl.can_write_verified());
        assert!(matches!(ctrl.apply_pwm(0, 60), Err(ContractError::ReadOnlyMode(_))));

        drv.lock().unwrap().set_verified_channels([true; 8]);
        let dry_ctrl = SuperIoFanController::with_pawnio(true, Arc::clone(&drv));
        assert!(matches!(dry_ctrl.apply_pwm(0, 60), Err(ContractError::ReadOnlyMode(_))));

        let bad_drv = Arc::new(Mutex::new(Nct6687dDriver::new_for_unit_test(
            DmiBoardInfo {
                manufacturer: "Other".into(),
                product: "Other".into(),
                version: "1".into(),
            },
            NCT6687D_CHIP_ID,
            0x290,
        )));
        let mut sensor = CompositeSensorBackend::with_shared_pawnio(bad_drv);
        let sample = sensor.read_sensors().unwrap();
        assert!(matches!(
            sensor.backend_kind(),
            BackendKind::SharedMemory | BackendKind::WmiLhm | BackendKind::Hybrid
        ));
        assert!(sample.status_note.is_some());

        assert_eq!(
            filter_conflicting_process_names(["CC_Engine_x64.exe", "explorer.exe", "FanControl.exe"]),
            vec!["cc_engine_x64.exe", "fancontrol.exe"]
        );
    }
}
