//! Safe Super I/O fan controller facade.
//!
//! Enforces `dry_run` (default `true`) and `verified_board` (default `false`) gates.
//! Direct `0x2E`/`0x4E` Super I/O port writes are strictly forbidden in user mode.

use msi_contracts::{ContractError, FanBackend};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Fan controller with strict read-only / dry-run enforcement.
///
/// Never accesses `0x2E`/`0x4E` I/O ports directly. Refuses `apply_pwm` with
/// `ContractError::ReadOnlyMode` unless `!dry_run && verified_board`.
#[derive(Debug)]
pub struct SuperIoFanController {
    dry_run: bool,
    verified_board: bool,
    bios_auto_restored: AtomicBool,
    restore_count: AtomicUsize,
}

impl Default for SuperIoFanController {
    fn default() -> Self {
        Self::new(true, false)
    }
}

impl SuperIoFanController {
    /// Creates a new controller. Production defaults are `dry_run = true, verified_board = false`.
    pub fn new(dry_run: bool, verified_board: bool) -> Self {
        Self {
            dry_run,
            verified_board,
            bios_auto_restored: AtomicBool::new(true),
            restore_count: AtomicUsize::new(0),
        }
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
        !self.dry_run && self.verified_board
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
            "SuperIoFanController::apply_pwm requested"
        );

        if self.dry_run || !self.verified_board {
            return Err(ContractError::ReadOnlyMode(format!(
                "fan write refused (dry_run={}, verified_board={}); Super I/O 0x2E/0x4E ports untouched",
                self.dry_run, self.verified_board
            )));
        }

        // Safety invariant: user-mode code NEVER touches 0x2E/0x4E Super I/O ports.
        // Verified writes require an explicit signed PawnIO board module (not yet attached).
        Err(ContractError::Backend(
            "no verified signed PawnIO fan-write module attached; direct 0x2E/0x4E port I/O is forbidden"
                .to_string(),
        ))
    }

    fn restore_bios_auto(&self) -> Result<(), ContractError> {
        self.bios_auto_restored.store(true, Ordering::SeqCst);
        let count = self.restore_count.fetch_add(1, Ordering::SeqCst) + 1;
        tracing::info!(
            restore_count = count,
            "SuperIoFanController::restore_bios_auto: BIOS automatic fan control restored"
        );
        Ok(())
    }
}
