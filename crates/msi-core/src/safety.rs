use msi_contracts::{PowerEvent, SafetyState};
use std::time::{Duration, Instant};

/// Hard CPU temperature threshold (°C) triggering mandatory 100% fan override.
pub const DEFAULT_THERMAL_OVERRIDE_C: f32 = 88.0;
/// Maximum consecutive ticks missing `cpu_temp_c` before forcing 100% fallback.
pub const DEFAULT_MAX_STALE_TICKS: u32 = 3;
/// Absolute minimum PWM duty (%) enforced when applying an active manual/curve duty.
pub const MIN_SAFETY_FLOOR_PCT: u8 = 25;

/// Output of evaluating [`SafetyPolicy`] for a single telemetry tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SafetyDecision {
    pub state: SafetyState,
    pub target_duty_pct: Option<u8>,
    pub stale_ticks: u32,
}

/// Evaluates thermal overrides, stale-sensor fallback, WakeGrace suppression,
/// safety floor clamping, and read-only awareness.
#[derive(Debug, Clone)]
pub struct SafetyPolicy {
    thermal_override_c: f32,
    max_stale_ticks: u32,
    wake_grace_secs: u64,
    stale_ticks: u32,
    wake_grace_until: Option<Instant>,
}

impl Default for SafetyPolicy {
    fn default() -> Self {
        Self::new(5)
    }
}

impl SafetyPolicy {
    /// Creates a new [`SafetyPolicy`] with the given `wake_grace_secs`.
    pub fn new(wake_grace_secs: u64) -> Self {
        Self {
            thermal_override_c: DEFAULT_THERMAL_OVERRIDE_C,
            max_stale_ticks: DEFAULT_MAX_STALE_TICKS,
            wake_grace_secs,
            stale_ticks: 0,
            wake_grace_until: None,
        }
    }

    /// Updates `wake_grace_secs` (for example after config changes).
    pub fn set_wake_grace_secs(&mut self, wake_grace_secs: u64) {
        self.wake_grace_secs = wake_grace_secs;
    }

    /// Returns the current consecutive stale sensor tick counter.
    pub fn stale_ticks(&self) -> u32 {
        self.stale_ticks
    }

    /// Handles a system [`PowerEvent`] (`Suspend` / `Resume`).
    ///
    /// On `Resume`, resets `stale_ticks` to `0` and opens the `wake_grace_secs`
    /// window starting at `now`.
    pub fn on_power_event(&mut self, event: PowerEvent, now: Instant) {
        match event {
            PowerEvent::Suspend => {
                self.wake_grace_until = None;
            }
            PowerEvent::Resume => {
                self.stale_ticks = 0;
                self.wake_grace_until = if self.wake_grace_secs > 0 {
                    Some(now + Duration::from_secs(self.wake_grace_secs))
                } else {
                    None
                };
            }
        }
    }

    /// Returns `true` if `now` falls inside the active post-resume grace window.
    pub fn in_wake_grace(&self, now: Instant) -> bool {
        self.wake_grace_until.is_some_and(|until| now < until)
    }

    /// Evaluates safety rules for the current tick and returns the resolved
    /// [`SafetyState`] and effective `target_duty_pct`.
    pub fn evaluate(
        &mut self,
        cpu_temp_c: Option<f32>,
        requested_duty: Option<u8>,
        safety_floor_pct: u8,
        fan_write_enabled: bool,
        now: Instant,
    ) -> SafetyDecision {
        let valid_temp = cpu_temp_c.filter(|t| t.is_finite());
        if valid_temp.is_some() {
            self.stale_ticks = 0;
        } else {
            self.stale_ticks = self.stale_ticks.saturating_add(1);
        }

        // 1. Hard thermal override takes top priority (even during WakeGrace or ReadOnly).
        if valid_temp.is_some_and(|t| t >= self.thermal_override_c) {
            return SafetyDecision {
                state: SafetyState::ThermalOverride,
                target_duty_pct: Some(100),
                stale_ticks: self.stale_ticks,
            };
        }

        let in_grace = self.in_wake_grace(now);

        // 2. Missing sensor during WakeGrace suppresses StaleFallback.
        if valid_temp.is_none() && in_grace {
            return SafetyDecision {
                state: SafetyState::WakeGrace,
                target_duty_pct: None,
                stale_ticks: self.stale_ticks,
            };
        }

        // 3. Stale sensor failsafe (> 3 consecutive ticks missing CPU temp).
        if self.stale_ticks > self.max_stale_ticks {
            return SafetyDecision {
                state: SafetyState::StaleFallback,
                target_duty_pct: Some(100),
                stale_ticks: self.stale_ticks,
            };
        }

        // 4. Active duty floor enforcement (`>= max(safety_floor_pct, 25)`).
        let effective_floor = safety_floor_pct.clamp(MIN_SAFETY_FLOOR_PCT, 100);
        let clamped_duty = requested_duty.map(|d| d.clamp(effective_floor, 100));

        // 5. Read-only / dry-run awareness when no override is active.
        let state = if !fan_write_enabled {
            SafetyState::ReadOnly
        } else {
            SafetyState::Normal
        };

        SafetyDecision {
            state,
            target_duty_pct: clamped_duty,
            stale_ticks: self.stale_ticks,
        }
    }
}
