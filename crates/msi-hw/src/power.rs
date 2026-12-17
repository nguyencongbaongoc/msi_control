//! Windows Power Plan (`powrprof.dll`) backend.
//!
//! Enumerates, queries, and switches *existing* Windows power schemes only.
//! Never creates, duplicates, or deletes power plans.

use msi_contracts::{ContractError, PowerBackend, PowerPlanInfo};

/// Native Win32 `powrprof.dll` power plan controller.
#[derive(Debug, Default, Clone, Copy)]
pub struct WinPowerPlan;

impl WinPowerPlan {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use windows::core::GUID;
    use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HLOCAL, LocalFree};
    use windows::Win32::System::Power::{
        ACCESS_SCHEME, PowerEnumerate, PowerGetActiveScheme, PowerReadFriendlyName,
        PowerSetActiveScheme,
    };

    struct LocalMemGuard(*mut GUID);

    impl Drop for LocalMemGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Pointer returned by PowerGetActiveScheme is allocated with LocalAlloc.
                unsafe {
                    let _ = LocalFree(Some(HLOCAL(self.0.cast())));
                }
            }
        }
    }

    pub fn format_guid(g: &GUID) -> String {
        format!(
            "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            g.data1,
            g.data2,
            g.data3,
            g.data4[0],
            g.data4[1],
            g.data4[2],
            g.data4[3],
            g.data4[4],
            g.data4[5],
            g.data4[6],
            g.data4[7],
        )
    }

    pub fn parse_guid(s: &str) -> Result<GUID, ContractError> {
        let cleaned = s.trim().trim_start_matches('{').trim_end_matches('}');
        let parts: Vec<&str> = cleaned.split('-').collect();
        if parts.len() != 5
            || parts[0].len() != 8
            || parts[1].len() != 4
            || parts[2].len() != 4
            || parts[3].len() != 4
            || parts[4].len() != 12
        {
            return Err(ContractError::InvalidConfig(format!(
                "invalid power plan GUID format: {s}"
            )));
        }
        let data1 = u32::from_str_radix(parts[0], 16)
            .map_err(|e| ContractError::InvalidConfig(format!("invalid GUID data1: {e}")))?;
        let data2 = u16::from_str_radix(parts[1], 16)
            .map_err(|e| ContractError::InvalidConfig(format!("invalid GUID data2: {e}")))?;
        let data3 = u16::from_str_radix(parts[2], 16)
            .map_err(|e| ContractError::InvalidConfig(format!("invalid GUID data3: {e}")))?;
        let d4_hi = u16::from_str_radix(parts[3], 16)
            .map_err(|e| ContractError::InvalidConfig(format!("invalid GUID data4: {e}")))?;
        let mut data4 = [0u8; 8];
        data4[0] = (d4_hi >> 8) as u8;
        data4[1] = (d4_hi & 0xFF) as u8;
        for i in 0..6 {
            let slice = &parts[4][i * 2..i * 2 + 2];
            data4[2 + i] = u8::from_str_radix(slice, 16)
                .map_err(|e| ContractError::InvalidConfig(format!("invalid GUID data4 tail: {e}")))?;
        }
        Ok(GUID {
            data1,
            data2,
            data3,
            data4,
        })
    }

    fn read_active_guid() -> Result<Option<GUID>, ContractError> {
        let mut ptr: *mut GUID = core::ptr::null_mut();
        // SAFETY: PowerGetActiveScheme writes an allocated GUID* on ERROR_SUCCESS; LocalMemGuard frees it.
        let status = unsafe { PowerGetActiveScheme(None, &mut ptr) };
        if status != ERROR_SUCCESS {
            return Err(ContractError::Backend(format!(
                "PowerGetActiveScheme failed with Win32 error {}",
                status.0
            )));
        }
        let _guard = LocalMemGuard(ptr);
        if ptr.is_null() {
            return Ok(None);
        }
        // SAFETY: `ptr` is non-null and valid per ERROR_SUCCESS from PowerGetActiveScheme.
        Ok(Some(unsafe { *ptr }))
    }

    fn read_friendly_name(guid: &GUID) -> String {
        let mut size = 0u32;
        // SAFETY: First call queries required buffer byte length for UTF-16 friendly name.
        let status = unsafe {
            PowerReadFriendlyName(None, Some(guid), None, None, None, &mut size)
        };
        if (status != ERROR_SUCCESS && status.0 != 234) || size == 0 {
            return format_guid(guid);
        }
        let mut buf = vec![0u8; size as usize];
        // SAFETY: `buf` has `size` bytes allocated per the size query above.
        let status2 = unsafe {
            PowerReadFriendlyName(
                None,
                Some(guid),
                None,
                None,
                Some(buf.as_mut_ptr()),
                &mut size,
            )
        };
        if status2 != ERROR_SUCCESS {
            return format_guid(guid);
        }
        let u16_len = (size as usize) / 2;
        let mut wide = Vec::with_capacity(u16_len);
        for chunk in buf[..u16_len * 2].as_chunks::<2>().0 {
            let val = u16::from_le_bytes([chunk[0], chunk[1]]);
            if val == 0 {
                break;
            }
            wide.push(val);
        }
        let name = String::from_utf16_lossy(&wide).trim().to_string();
        if name.is_empty() {
            format_guid(guid)
        } else {
            name
        }
    }

    pub fn list_plans() -> Result<Vec<PowerPlanInfo>, ContractError> {
        let active = read_active_guid().ok().flatten();
        let mut plans = Vec::new();
        let mut index = 0u32;

        loop {
            let mut guid = GUID::zeroed();
            let mut size = core::mem::size_of::<GUID>() as u32;
            // SAFETY: Enumerates power scheme GUID into stack-allocated `GUID` buffer.
            let status = unsafe {
                PowerEnumerate(
                    None,
                    None,
                    None,
                    ACCESS_SCHEME,
                    index,
                    Some((&mut guid as *mut GUID).cast::<u8>()),
                    &mut size,
                )
            };
            if status == ERROR_NO_MORE_ITEMS {
                break;
            }
            if status != ERROR_SUCCESS {
                if plans.is_empty() {
                    return Err(ContractError::Backend(format!(
                        "PowerEnumerate failed at index {index}: Win32 error {}",
                        status.0
                    )));
                }
                break;
            }
            let is_active = active.as_ref().is_some_and(|a| a == &guid);
            plans.push(PowerPlanInfo {
                guid: format_guid(&guid),
                name: read_friendly_name(&guid),
                active: is_active,
            });
            index = index.saturating_add(1);
            if index > 256 {
                break;
            }
        }

        Ok(plans)
    }

    pub fn active_plan() -> Result<Option<PowerPlanInfo>, ContractError> {
        let Some(guid) = read_active_guid()? else {
            return Ok(None);
        };
        Ok(Some(PowerPlanInfo {
            guid: format_guid(&guid),
            name: read_friendly_name(&guid),
            active: true,
        }))
    }

    pub fn set_active_plan(guid_str: &str) -> Result<(), ContractError> {
        let target = parse_guid(guid_str)?;
        // Verify the requested scheme already exists; never create or mutate schemes.
        let existing = list_plans()?;
        let target_norm = format_guid(&target);
        if !existing
            .iter()
            .any(|p| p.guid.eq_ignore_ascii_case(&target_norm))
        {
            return Err(ContractError::InvalidConfig(format!(
                "power plan GUID does not exist on this system: {target_norm}"
            )));
        }
        // SAFETY: Switches active power scheme to an existing, validated GUID.
        let status = unsafe { PowerSetActiveScheme(None, Some(&target)) };
        if status != ERROR_SUCCESS {
            return Err(ContractError::Backend(format!(
                "PowerSetActiveScheme failed with Win32 error {}",
                status.0
            )));
        }
        tracing::info!(guid = %target_norm, "WinPowerPlan switched active Windows power plan");
        Ok(())
    }
}

impl PowerBackend for WinPowerPlan {
    fn list_plans(&self) -> Result<Vec<PowerPlanInfo>, ContractError> {
        #[cfg(windows)]
        {
            win_impl::list_plans()
        }
        #[cfg(not(windows))]
        {
            Ok(Vec::new())
        }
    }

    fn active_plan(&self) -> Result<Option<PowerPlanInfo>, ContractError> {
        #[cfg(windows)]
        {
            win_impl::active_plan()
        }
        #[cfg(not(windows))]
        {
            Ok(None)
        }
    }

    fn set_active_plan(&self, guid: &str) -> Result<(), ContractError> {
        #[cfg(windows)]
        {
            win_impl::set_active_plan(guid)
        }
        #[cfg(not(windows))]
        {
            let _ = guid;
            Err(ContractError::Backend(
                "WinPowerPlan requires Windows".to_string(),
            ))
        }
    }
}
