//! Native Win32 `WM_POWERBROADCAST` listener on a dedicated hidden top-level window.
//!
//! IMPORTANT: Windows only broadcasts `WM_POWERBROADCAST` to top-level windows
//! (`WS_OVERLAPPED`, `hwndParent = None`), NOT to `HWND_MESSAGE` message-only windows.
//! Never calls `SetThreadExecutionState` (never blocks OS Sleep).

use crate::safety::FanSafetyGuard;
use msi_contracts::{ContractError, PowerEvent};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;

pub const PBT_APMSUSPEND: u32 = 0x0004;
pub const PBT_APMRESUMESUSPEND: u32 = 0x0007;
pub const PBT_APMRESUMEAUTOMATIC: u32 = 0x0012;

/// Pure message dispatcher for `WM_POWERBROADCAST` `wParam` codes.
pub fn handle_power_broadcast_code(
    pbt_code: u32,
    guard: Option<&FanSafetyGuard>,
    on_event: &(dyn Fn(PowerEvent) + Send + Sync),
) -> Option<PowerEvent> {
    match pbt_code {
        PBT_APMSUSPEND => {
            tracing::info!("WM_POWERBROADCAST: PBT_APMSUSPEND -> restoring BIOS fan auto");
            if let Some(g) = guard {
                if let Err(err) = g.trigger_suspend_restore() {
                    tracing::error!(%err, "PBT_APMSUSPEND FanSafetyGuard restore failed");
                }
            }
            on_event(PowerEvent::Suspend);
            Some(PowerEvent::Suspend)
        }
        PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
            tracing::info!(
                pbt_code,
                "WM_POWERBROADCAST: system resume detected"
            );
            if let Some(g) = guard {
                g.mark_active();
            }
            on_event(PowerEvent::Resume);
            Some(PowerEvent::Resume)
        }
        _ => None,
    }
}

static LISTENER_SEQ: AtomicUsize = AtomicUsize::new(1);

/// Dedicated background thread hosting a hidden top-level Win32 window for power transitions.
pub struct PowerBroadcastListener {
    #[cfg(windows)]
    hwnd_raw: isize,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for PowerBroadcastListener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PowerBroadcastListener")
            .field("active", &self.thread.is_some())
            .finish()
    }
}

#[cfg(windows)]
mod win_listener {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        GetWindowLongPtrW, PostMessageW, PostQuitMessage, RegisterClassExW, SetWindowLongPtrW,
        TranslateMessage, UnregisterClassW, CREATESTRUCTW, GWLP_USERDATA, MSG, WINDOW_EX_STYLE,
        WM_CLOSE, WM_DESTROY, WM_NCCREATE, WM_POWERBROADCAST, WNDCLASSEXW, WS_OVERLAPPED,
    };

    struct ListenerState {
        guard: Option<Arc<FanSafetyGuard>>,
        on_event: Box<dyn Fn(PowerEvent) + Send + Sync>,
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_NCCREATE => {
                // SAFETY: `lparam` points to CREATESTRUCTW during WM_NCCREATE.
                let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
                if !cs.lpCreateParams.is_null() {
                    // SAFETY: Stores raw ListenerState pointer in GWLP_USERDATA until WM_DESTROY.
                    unsafe {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
                    }
                }
                // SAFETY: Delegates WM_NCCREATE to DefWindowProcW.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_POWERBROADCAST => {
                // SAFETY: GWLP_USERDATA holds valid ListenerState pointer until WM_DESTROY.
                let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ListenerState;
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    let _ = handle_power_broadcast_code(
                        wparam.0 as u32,
                        state.guard.as_deref(),
                        state.on_event.as_ref(),
                    );
                }
                LRESULT(1)
            }
            WM_CLOSE => {
                // SAFETY: Closes and destroys our hidden listener window on the owning thread.
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            WM_DESTROY => {
                // SAFETY: Reclaims ListenerState allocated in `spawn_win` and clears GWLP_USERDATA.
                unsafe {
                    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ListenerState;
                    if !ptr.is_null() {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                        drop(Box::from_raw(ptr));
                    }
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    pub fn spawn_win(
        guard: Option<Arc<FanSafetyGuard>>,
        on_event: impl Fn(PowerEvent) + Send + Sync + 'static,
    ) -> Result<PowerBroadcastListener, ContractError> {
        let (tx, rx) = mpsc::sync_channel::<Result<isize, String>>(1);
        let id = LISTENER_SEQ.fetch_add(1, Ordering::SeqCst);

        let handle = std::thread::Builder::new()
            .name(format!("msi-power-listener-{id}"))
            .spawn(move || {
                let class_name = format!("msi_lite_power_listener_{id}");
                let class_wide = to_wide_null(&class_name);
                let title_wide = to_wide_null("msi_lite_power_listener");

                // SAFETY: Registers a hidden top-level WS_OVERLAPPED window (hwndParent = None)
                // and runs its Win32 message loop until WM_CLOSE/WM_DESTROY.
                unsafe {
                    let hinstance = match GetModuleHandleW(None) {
                        Ok(h) => h,
                        Err(e) => {
                            let _ = tx.send(Err(format!("GetModuleHandleW failed: {e}")));
                            return;
                        }
                    };

                    let wc = WNDCLASSEXW {
                        cbSize: core::mem::size_of::<WNDCLASSEXW>() as u32,
                        lpfnWndProc: Some(wnd_proc),
                        hInstance: hinstance.into(),
                        lpszClassName: PCWSTR(class_wide.as_ptr()),
                        ..Default::default()
                    };

                    if RegisterClassExW(&wc) == 0 {
                        let _ = tx.send(Err("RegisterClassExW failed".to_string()));
                        return;
                    }

                    let state_ptr = Box::into_raw(Box::new(ListenerState {
                        guard,
                        on_event: Box::new(on_event),
                    }));

                    let hwnd = match CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_wide.as_ptr()),
                        PCWSTR(title_wide.as_ptr()),
                        WS_OVERLAPPED, // Hidden top-level window (no WS_VISIBLE, parent = None)
                        0,
                        0,
                        0,
                        0,
                        None,
                        None,
                        Some(hinstance.into()),
                        Some(state_ptr.cast()),
                    ) {
                        Ok(h) => h,
                        Err(e) => {
                            drop(Box::from_raw(state_ptr));
                            let _ = UnregisterClassW(PCWSTR(class_wide.as_ptr()), Some(hinstance.into()));
                            let _ = tx.send(Err(format!("CreateWindowExW failed: {e}")));
                            return;
                        }
                    };

                    let _ = tx.send(Ok(hwnd.0 as isize));

                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }

                    let _ = UnregisterClassW(PCWSTR(class_wide.as_ptr()), Some(hinstance.into()));
                }
            })
            .map_err(|e| ContractError::Backend(format!("failed to spawn power listener: {e}")))?;

        match rx.recv() {
            Ok(Ok(hwnd_raw)) => Ok(PowerBroadcastListener {
                hwnd_raw,
                thread: Some(handle),
            }),
            Ok(Err(msg)) => {
                let _ = handle.join();
                Err(ContractError::Backend(msg))
            }
            Err(e) => {
                let _ = handle.join();
                Err(ContractError::Backend(format!(
                    "power listener handshake failed: {e}"
                )))
            }
        }
    }

    pub fn post_power_broadcast(hwnd_raw: isize, pbt_code: u32) -> Result<(), ContractError> {
        if hwnd_raw == 0 {
            return Err(ContractError::Backend("power listener closed".to_string()));
        }
        // SAFETY: Posts WM_POWERBROADCAST to the active hidden listener HWND.
        unsafe {
            PostMessageW(
                Some(HWND(hwnd_raw as *mut core::ffi::c_void)),
                WM_POWERBROADCAST,
                WPARAM(pbt_code as usize),
                LPARAM(0),
            )
            .map_err(|e| ContractError::Backend(format!("PostMessageW failed: {e}")))
        }
    }

    pub fn post_close(hwnd_raw: isize) {
        if hwnd_raw != 0 {
            // SAFETY: Posts WM_CLOSE so the listener thread destroys the window and exits GetMessageW.
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut core::ffi::c_void)),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

impl PowerBroadcastListener {
    /// Spawns the dedicated hidden top-level window thread listening for `WM_POWERBROADCAST`.
    pub fn spawn(
        guard: Option<Arc<FanSafetyGuard>>,
        on_event: impl Fn(PowerEvent) + Send + Sync + 'static,
    ) -> Result<Self, ContractError> {
        #[cfg(windows)]
        {
            win_listener::spawn_win(guard, on_event)
        }
        #[cfg(not(windows))]
        {
            let _ = (guard, on_event);
            let id = LISTENER_SEQ.fetch_add(1, Ordering::SeqCst);
            let handle = std::thread::Builder::new()
                .name(format!("msi-power-listener-noop-{id}"))
                .spawn(|| {})
                .map_err(|e| ContractError::Backend(e.to_string()))?;
            Ok(Self {
                thread: Some(handle),
            })
        }
    }

    /// Posts a simulated `WM_POWERBROADCAST` message to the hidden Win32 window for testing.
    pub fn post_test_broadcast(&self, pbt_code: u32) -> Result<(), ContractError> {
        #[cfg(windows)]
        {
            win_listener::post_power_broadcast(self.hwnd_raw, pbt_code)
        }
        #[cfg(not(windows))]
        {
            let _ = pbt_code;
            Ok(())
        }
    }

    /// Posts `WM_CLOSE` to the hidden window and joins the listener thread cleanly.
    pub fn shutdown(&mut self) {
        #[cfg(windows)]
        {
            win_listener::post_close(self.hwnd_raw);
            self.hwnd_raw = 0;
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PowerBroadcastListener {
    fn drop(&mut self) {
        self.shutdown();
    }
}
