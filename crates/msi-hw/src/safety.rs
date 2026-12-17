//! Multi-path fan safety guard guaranteeing BIOS automatic control restoration.
//!
//! Covers all 4 exit/interrupt paths idempotently:
//! 1. `Drop` (normal scope exit and stack unwind)
//! 2. Win32 console/OS control handler (`SetConsoleCtrlHandler`: Ctrl+C, Break, Close, Logoff, Shutdown)
//! 3. `std::panic::set_hook` (chains previous hook after restoring BIOS auto)
//! 4. `trigger_suspend_restore()` invoked on `WM_POWERBROADCAST` (`PBT_APMSUSPEND`)

use msi_contracts::{ContractError, FanBackend};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock, Weak};

struct SafetyInner {
    fan: Arc<dyn FanBackend>,
    restored_for_cycle: AtomicBool,
    restore_invocations: AtomicUsize,
}

impl SafetyInner {
    fn ensure_restored(&self, reason: &str) -> Result<(), ContractError> {
        if self
            .restored_for_cycle
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            tracing::info!(
                reason,
                "FanSafetyGuard: invoking restore_bios_auto()"
            );
            self.restore_invocations.fetch_add(1, Ordering::SeqCst);
            self.fan.restore_bios_auto()
        } else {
            tracing::debug!(
                reason,
                "FanSafetyGuard: restore_bios_auto() already completed for current cycle"
            );
            Ok(())
        }
    }
}

static GUARD_REGISTRY: OnceLock<Mutex<Vec<Weak<SafetyInner>>>> = OnceLock::new();
static PANIC_HOOK_ONCE: Once = Once::new();
static CONSOLE_HANDLER_ONCE: Once = Once::new();

fn registry() -> &'static Mutex<Vec<Weak<SafetyInner>>> {
    GUARD_REGISTRY.get_or_init(|| Mutex::new(Vec::new()))
}

fn register_guard(inner: &Arc<SafetyInner>) {
    if let Ok(mut list) = registry().lock() {
        list.retain(|w| w.strong_count() > 0);
        list.push(Arc::downgrade(inner));
    }
}

fn restore_all_registered(reason: &str) {
    // Snapshot live Arcs while holding the registry lock, then drop the lock before calling
    // FanBackend::restore_bios_auto() to prevent lock-order inversions in handlers.
    let targets: Vec<Arc<SafetyInner>> = {
        let Ok(mut list) = registry().lock() else {
            return;
        };
        list.retain(|w| w.strong_count() > 0);
        list.iter().filter_map(Weak::upgrade).collect()
    };

    for target in targets {
        if let Err(err) = target.ensure_restored(reason) {
            tracing::error!(reason, %err, "FanSafetyGuard failed to restore BIOS auto");
        }
    }
}

fn install_panic_hook() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic_info| {
            restore_all_registered("panic_hook");
            prev_hook(panic_info);
        }));
    });
}

#[cfg(windows)]
unsafe extern "system" fn console_ctrl_handler(ctrl_type: u32) -> windows::core::BOOL {
    use windows::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_C_EVENT, CTRL_LOGOFF_EVENT,
        CTRL_SHUTDOWN_EVENT,
    };
    let reason = match ctrl_type {
        CTRL_C_EVENT => "ctrl_c",
        CTRL_BREAK_EVENT => "ctrl_break",
        CTRL_CLOSE_EVENT => "console_close",
        CTRL_LOGOFF_EVENT => "user_logoff",
        CTRL_SHUTDOWN_EVENT => "os_shutdown",
        _ => "console_other",
    };
    restore_all_registered(reason);
    // Return FALSE so standard Windows shutdown / termination continues after restoring fans.
    windows::core::BOOL(0)
}

fn install_console_handler() {
    #[cfg(windows)]
    CONSOLE_HANDLER_ONCE.call_once(|| {
        use windows::Win32::System::Console::SetConsoleCtrlHandler;
        // SAFETY: `console_ctrl_handler` is a valid `extern "system"` callback for the process lifetime.
        unsafe {
            if let Err(err) = SetConsoleCtrlHandler(Some(console_ctrl_handler), true) {
                tracing::warn!(%err, "failed to install SetConsoleCtrlHandler");
            }
        }
    });
}

/// RAII guard that ensures `FanBackend::restore_bios_auto()` runs on Drop, Panic,
/// Windows Console/OS termination signals, and System Suspend (`PBT_APMSUSPEND`).
pub struct FanSafetyGuard {
    inner: Arc<SafetyInner>,
}

impl std::fmt::Debug for FanSafetyGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FanSafetyGuard")
            .field(
                "restored_for_cycle",
                &self.inner.restored_for_cycle.load(Ordering::SeqCst),
            )
            .field(
                "restore_invocations",
                &self.inner.restore_invocations.load(Ordering::SeqCst),
            )
            .finish()
    }
}

impl FanSafetyGuard {
    /// Creates a `FanSafetyGuard` and installs the process-wide panic hook and
    /// `SetConsoleCtrlHandler` safety handlers (idempotently).
    pub fn new(fan: Arc<dyn FanBackend>) -> Self {
        let inner = Arc::new(SafetyInner {
            fan,
            restored_for_cycle: AtomicBool::new(false),
            restore_invocations: AtomicUsize::new(0),
        });
        register_guard(&inner);
        install_panic_hook();
        install_console_handler();
        Self { inner }
    }

    /// Re-arms the guard after a `PowerEvent::Resume` or new active fan control cycle so
    /// subsequent suspend or exit events will restore BIOS auto again.
    pub fn mark_active(&self) {
        self.inner
            .restored_for_cycle
            .store(false, Ordering::SeqCst);
    }

    /// Invoked on `PBT_APMSUSPEND` to return fans to BIOS automatic control before Sleep.
    pub fn trigger_suspend_restore(&self) -> Result<(), ContractError> {
        self.inner.ensure_restored("power_suspend")
    }

    /// Explicit idempotent restore trigger (e.g., user clicking "BIOS Auto").
    pub fn restore_now(&self) -> Result<(), ContractError> {
        self.inner.ensure_restored("explicit_restore")
    }

    /// Whether `restore_bios_auto()` has already been executed in the current cycle.
    pub fn is_restored(&self) -> bool {
        self.inner.restored_for_cycle.load(Ordering::SeqCst)
    }

    /// Total number of `restore_bios_auto()` calls dispatched by this guard instance.
    pub fn restore_invocations(&self) -> usize {
        self.inner.restore_invocations.load(Ordering::SeqCst)
    }
}

impl Drop for FanSafetyGuard {
    fn drop(&mut self) {
        if let Err(err) = self.inner.ensure_restored("drop") {
            tracing::error!(%err, "FanSafetyGuard Drop restore_bios_auto failed");
        }
    }
}
