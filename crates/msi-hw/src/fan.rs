//! Safe Super I/O fan controller facade.
//!
//! Enforces `dry_run` (default `true`), `verified_board` (default `false`),
//! `Nct6687dDriver` verification (DMI + Chip ID + per-channel mask), and conflicting
//! fan writer checks. Direct `0x2E`/`0x4E` Super I/O port writes are strictly forbidden
//! in user mode.

use crate::pawnio::{detect_conflicting_fan_writers, Nct6687dDriver};
use msi_contracts::{ContractError, FanBackend};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Fan controller with strict read-only / dry-run enforcement.
///
/// Never accesses `0x2E`/`0x4E` I/O ports directly. Refuses `apply_pwm` with
/// `ContractError::ReadOnlyMode` unless `!dry_run && verified_board`, and when a
/// `Nct6687dDriver` is attached also enforces `driver.is_verified()`,
/// `driver.is_channel_verified(channel)`, and zero conflicting fan writers.
#[derive(Debug)]
pub struct SuperIoFanController {
    dry_run: bool,
    verified_board: bool,
    driver: Option<Arc<Mutex<Nct6687dDriver>>>,
    bios_auto_restored: AtomicBool,
    restore_count: AtomicUsize,
}

impl Default for SuperIoFanController {
    fn default() -> Self {
        Self::new(true, false)
    }
}

impl SuperIoFanController {
    /// Creates a new controller without an attached PawnIO driver.
    /// Production defaults are `dry_run = true, verified_board = false`.
    pub fn new(dry_run: bool, verified_board: bool) -> Self {
        Self {
            dry_run,
            verified_board,
            driver: None,
            bios_auto_restored: AtomicBool::new(true),
            restore_count: AtomicUsize::new(0),
        }
    }

    /// Creates a controller backed by a verified `Nct6687dDriver` (`PawnIO` + `LpcIO.bin`).
    pub fn with_pawnio(dry_run: bool, driver: Arc<Mutex<Nct6687dDriver>>) -> Self {
        let verified_board = driver.lock().map(|d| d.is_verified()).unwrap_or(false);
        Self::with_pawnio_verified(dry_run, verified_board, driver)
    }

    /// Creates a PawnIO-backed controller with an explicit `verified_board` override.
    pub fn with_pawnio_verified(
        dry_run: bool,
        verified_board: bool,
        driver: Arc<Mutex<Nct6687dDriver>>,
    ) -> Self {
        Self {
            dry_run,
            verified_board,
            driver: Some(driver),
            bios_auto_restored: AtomicBool::new(true),
            restore_count: AtomicUsize::new(0),
        }
    }

    /// Returns a reference to the attached PawnIO driver, if any.
    pub fn pawnio_driver(&self) -> Option<&Arc<Mutex<Nct6687dDriver>>> {
        self.driver.as_ref()
    }

    /// Number of times `restore_bios_auto()` has been invoked.
    pub fn restore_count(&self) -> usize {
        self.restore_count.load(Ordering::SeqCst)
    }

    /// Whether BIOS automatic fan control is currently marked active.
    pub fn is_bios_auto_active(&self) -> bool {
        self.bios_auto_restored.load(Ordering::SeqCst)
    }
}

impl FanBackend for SuperIoFanController {
    fn is_dry_run(&self) -> bool {
        self.dry_run
    }

    fn can_write_verified(&self) -> bool {
        if self.dry_run || !self.verified_board {
            return false;
        }
        match &self.driver {
            Some(drv) => drv.lock().map(|d| d.is_verified()).unwrap_or(false),
            None => true,
        }
    }

    fn apply_pwm(&self, channel: u8, duty_pct: u8) -> Result<(), ContractError> {
        if duty_pct > 100 {
            return Err(ContractError::InvalidConfig(format!(
                "duty_pct {duty_pct} exceeds 100%"
            )));
        }

        tracing::info!(
            channel,
            duty_pct,
            dry_run = self.dry_run,
            verified_board = self.verified_board,
            has_pawnio_driver = self.driver.is_some(),
            "SuperIoFanController::apply_pwm requested"
        );

        if self.dry_run || !self.verified_board {
            return Err(ContractError::ReadOnlyMode(format!(
                "fan write refused (dry_run={}, verified_board={}); Super I/O 0x2E/0x4E ports untouched",
                self.dry_run, self.verified_board
            )));
        }

        let Some(ref drv_arc) = self.driver else {
            // Safety invariant: user-mode code NEVER touches 0x2E/0x4E Super I/O ports.
            return Err(ContractError::Backend(
                "no verified signed PawnIO fan-write module attached; direct 0x2E/0x4E port I/O is forbidden"
                    .to_string(),
            ));
        };

        let mut drv = drv_arc.lock().map_err(|_| {
            ContractError::Backend("NCT6687D PawnIO driver mutex poisoned".to_string())
        })?;

        if !drv.is_verified() {
            return Err(ContractError::ReadOnlyMode(
                "NCT6687D DMI/ChipID verification failed; PWM write refused".to_string(),
            ));
        }

        if !drv.is_channel_verified(channel) {
            return Err(ContractError::ReadOnlyMode(format!(
                "fan channel {channel} is not verified; PWM write refused"
            )));
        }

        let conflicts = detect_conflicting_fan_writers();
        if !conflicts.is_empty() {
            return Err(ContractError::ReadOnlyMode(format!(
                "conflicting fan controller(s) active: {}; PWM write refused",
                conflicts.join(", ")
            )));
        }

        drv.apply_pwm(channel, duty_pct)?;
        self.bios_auto_restored.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn restore_bios_auto(&self) -> Result<(), ContractError> {
        if let Some(ref drv_arc) = self.driver {
            let mut drv = drv_arc.lock().map_err(|_| {
                ContractError::Backend("NCT6687D PawnIO driver mutex poisoned".to_string())
            })?;
            drv.restore_bios_auto()?;
        }

        self.bios_auto_restored.store(true, Ordering::SeqCst);
        let count = self.restore_count.fetch_add(1, Ordering::SeqCst) + 1;
        tracing::info!(
            restore_count = count,
            has_pawnio_driver = self.driver.is_some(),
            "SuperIoFanController::restore_bios_auto: BIOS automatic fan control restored"
        );
        Ok(())
    }
}
