use std::sync::mpsc::{self, Receiver};

/// Result of prompting UAC elevation via `ShellExecuteW(..., "runas", ...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElevateResult {
    Launched,
    Cancelled,
    Failed(String),
}

/// Builds the relaunch CLI arguments preserving `--open-ui`, `--replace-existing`,
/// and optionally `--enable-fan-write`.
pub fn build_relaunch_args(enable_fan_write: bool) -> String {
    if enable_fan_write {
        "--open-ui --replace-existing --enable-fan-write".to_string()
    } else {
        "--open-ui --replace-existing".to_string()
    }
}

/// Spawns a background thread to invoke Windows UAC elevation on user click only.
#[cfg(windows)]
pub fn launch_elevated_async(enable_fan_write: bool) -> Receiver<ElevateResult> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("msi-uac-relaunch".to_string())
        .spawn(move || {
            let result = launch_elevated_blocking(enable_fan_write);
            let _ = tx.send(result);
        })
        .ok();
    rx
}

#[cfg(not(windows))]
pub fn launch_elevated_async(_enable_fan_write: bool) -> Receiver<ElevateResult> {
    let (tx, rx) = mpsc::channel();
    let _ = tx.send(ElevateResult::Failed(
        "Admin elevation is Windows-only".to_string(),
    ));
    rx
}

#[cfg(windows)]
fn launch_elevated_blocking(enable_fan_write: bool) -> ElevateResult {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{PCWSTR, w};
    use windows::Win32::Foundation::{ERROR_CANCELLED, GetLastError};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(err) => return ElevateResult::Failed(format!("Không xác định được exe: {err}")),
    };
    let args = build_relaunch_args(enable_fan_write);

    let exe_wide: Vec<u16> = exe
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let args_wide: Vec<u16> = OsStr::new(&args)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `exe_wide` and `args_wide` are null-terminated UTF-16 buffers valid for the call.
    let hinst = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(exe_wide.as_ptr()),
            PCWSTR(args_wide.as_ptr()),
            None,
            SW_SHOWNORMAL,
        )
    };
    let code = hinst.0 as isize;
    if code > 32 {
        ElevateResult::Launched
    } else {
        // SAFETY: Reads last Win32 error set by ShellExecuteW on failure.
        let win_err = unsafe { GetLastError() };
        if win_err == ERROR_CANCELLED || code == 5 {
            ElevateResult::Cancelled
        } else {
            ElevateResult::Failed(format!(
                "ShellExecuteW thất bại (code={code}, win32={})",
                win_err.0
            ))
        }
    }
}

/// Opens a directory path in Windows Explorer on explicit user click.
#[cfg(windows)]
pub fn open_directory_in_shell(path: &str) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{PCWSTR, w};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let trimmed = path.trim();
    if trimmed.is_empty() {
        return;
    }
    let path_wide: Vec<u16> = OsStr::new(trimmed)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `path_wide` is null-terminated UTF-16 and lives across ShellExecuteW.
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(path_wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(not(windows))]
pub fn open_directory_in_shell(_path: &str) {}

#[cfg(test)]
mod tests {
    use super::build_relaunch_args;

    #[test]
    fn relaunch_args_format_is_accurate() {
        assert_eq!(build_relaunch_args(false), "--open-ui --replace-existing");
        assert_eq!(
            build_relaunch_args(true),
            "--open-ui --replace-existing --enable-fan-write"
        );
    }
}
