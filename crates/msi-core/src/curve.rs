use msi_contracts::{ContractError, CurveConfig, FanCurvePoint};
use std::time::{Duration, Instant};

/// Stateful fan curve evaluator with validation, linear interpolation,
/// two-way hysteresis, and deterministic ramp-down delay.
#[derive(Debug, Clone)]
pub struct FanCurve {
    config: CurveConfig,
    anchor_temp_c: Option<f32>,
    current_duty: Option<u8>,
    ramp_down_since: Option<Instant>,
}

impl FanCurve {
    /// Validates `config` and constructs a new stateful [`FanCurve`].
    pub fn new(config: CurveConfig) -> Result<Self, ContractError> {
        Self::validate(&config)?;
        Ok(Self {
            config,
            anchor_temp_c: None,
            current_duty: None,
            ramp_down_since: None,
        })
    }

    /// Validates that a [`CurveConfig`] is non-empty, has finite strictly
    /// increasing temperatures, duties in `0..=100`, non-negative finite
    /// hysteresis, and a safety floor in `0..=100`.
    pub fn validate(config: &CurveConfig) -> Result<(), ContractError> {
        if config.points.is_empty() {
            return Err(ContractError::InvalidConfig(
                "fan curve must contain at least one point".to_string(),
            ));
        }
        if !config.hysteresis_c.is_finite() || config.hysteresis_c < 0.0 {
            return Err(ContractError::InvalidConfig(format!(
                "invalid hysteresis_c: {}",
                config.hysteresis_c
            )));
        }
        if config.safety_floor_pct > 100 {
            return Err(ContractError::InvalidConfig(format!(
                "safety_floor_pct out of range 0..=100: {}",
                config.safety_floor_pct
            )));
        }

        let mut prev_temp: Option<f32> = None;
        for (idx, point) in config.points.iter().enumerate() {
            if !point.temp_c.is_finite() {
                return Err(ContractError::InvalidConfig(format!(
                    "curve point {idx} has non-finite temp_c"
                )));
            }
            if point.duty_pct > 100 {
                return Err(ContractError::InvalidConfig(format!(
                    "curve point {idx} duty_pct out of range 0..=100: {}",
                    point.duty_pct
                )));
            }
            if let Some(prev) = prev_temp {
                if point.temp_c <= prev {
                    return Err(ContractError::InvalidConfig(format!(
                        "curve temperatures must be strictly increasing (point {idx}: {} <= {prev})",
                        point.temp_c
                    )));
                }
            }
            prev_temp = Some(point.temp_c);
        }

        Ok(())
    }

    /// Returns a reference to the underlying [`CurveConfig`].
    pub fn config(&self) -> &CurveConfig {
        &self.config
    }

    /// Replaces the curve configuration after validation and resets dynamic state.
    pub fn update_config(&mut self, config: CurveConfig) -> Result<(), ContractError> {
        Self::validate(&config)?;
        self.config = config;
        self.reset();
        Ok(())
    }

    /// Clears hysteresis and ramp-down delay state.
    pub fn reset(&mut self) {
        self.anchor_temp_c = None;
        self.current_duty = None;
        self.ramp_down_since = None;
    }

    /// Stateless piecewise-linear interpolation clamped at the first and last points.
    pub fn interpolate(&self, temp_c: f32) -> u8 {
        interpolate_points(&self.config.points, temp_c)
    }

    /// Evaluates the fan duty for `temp_c` at deterministic timestamp `now`,
    /// applying two-way hysteresis and `ramp_down_delay_secs`.
    pub fn evaluate(&mut self, temp_c: f32, now: Instant) -> u8 {
        let raw_target = self.interpolate(temp_c);

        let (Some(curr_duty), Some(anchor_temp)) = (self.current_duty, self.anchor_temp_c) else {
            self.current_duty = Some(raw_target);
            self.anchor_temp_c = Some(temp_c);
            self.ramp_down_since = None;
            return raw_target;
        };

        let delta = temp_c - anchor_temp;
        let hyst = self.config.hysteresis_c;

        // Two-way hysteresis: resist minor upward or downward oscillations around anchor_temp.
        if delta.abs() < hyst {
            self.ramp_down_since = None;
            return curr_duty;
        }

        if raw_target > curr_duty {
            // Ramp UP immediately once outside upward hysteresis deadband.
            self.current_duty = Some(raw_target);
            self.anchor_temp_c = Some(temp_c);
            self.ramp_down_since = None;
            return raw_target;
        }

        if raw_target < curr_duty {
            let delay = Duration::from_secs(self.config.ramp_down_delay_secs);
            let since = *self.ramp_down_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= delay {
                self.current_duty = Some(raw_target);
                self.anchor_temp_c = Some(temp_c);
                self.ramp_down_since = None;
                return raw_target;
            }
            return curr_duty;
        }

        // Duty unchanged even though temp moved past hysteresis.
        self.ramp_down_since = None;
        curr_duty
    }
}

/// Stateless piecewise-linear interpolation over validated sorted curve points.
pub fn interpolate_points(points: &[FanCurvePoint], temp_c: f32) -> u8 {
    if points.is_empty() {
        return 100;
    }
    if !temp_c.is_finite() {
        return 100;
    }
    if temp_c <= points[0].temp_c {
        return points[0].duty_pct.min(100);
    }
    let last = points[points.len() - 1];
    if temp_c >= last.temp_c {
        return last.duty_pct.min(100);
    }

    for window in points.windows(2) {
        let p0 = window[0];
        let p1 = window[1];
        if temp_c >= p0.temp_c && temp_c <= p1.temp_c {
            let span = p1.temp_c - p0.temp_c;
            if span <= f32::EPSILON {
                return p1.duty_pct.min(100);
            }
            let ratio = (temp_c - p0.temp_c) / span;
            let duty = p0.duty_pct as f32 + ratio * (p1.duty_pct as f32 - p0.duty_pct as f32);
            return duty.round().clamp(0.0, 100.0) as u8;
        }
    }

    last.duty_pct.min(100)
}
