//! Stage 5: Zero-latency soft-knee safety ceiling limiter at -1.0 dBFS.

use super::gain::{db_to_linear, linear_to_dbfs};

/// Configuration for Stage 5 (`SoftKneeLimiterStage`).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct LimiterConfig {
    /// Ceiling in dBFS (default `-1.0`).
    pub ceiling_dbfs: f32,
    /// Knee softness in dB (`0.0` to `12.0`, default `8.0`).
    pub knee_db: f32,
}

impl Default for LimiterConfig {
    fn default() -> Self {
        Self {
            ceiling_dbfs: -1.0,
            knee_db: 8.0,
        }
    }
}

/// Zero-latency soft-knee safety limiter with brickwall ceiling at `-1.0 dBFS`.
pub struct SoftKneeLimiterStage {
    config: LimiterConfig,
    last_peak_dbfs: f32,
    last_rms_dbfs: f32,
    last_gr_db: f32,
}

impl SoftKneeLimiterStage {
    /// Create a new `SoftKneeLimiterStage`.
    pub fn new(config: LimiterConfig) -> Self {
        Self {
            config,
            last_peak_dbfs: -120.0,
            last_rms_dbfs: -120.0,
            last_gr_db: 0.0,
        }
    }

    /// Update limiter configuration without allocations.
    pub fn set_config(&mut self, config: LimiterConfig) {
        self.config = config;
    }

    /// Process a buffer in-place with zero latency and zero allocations.
    pub fn process_in_place(&mut self, buffer: &mut [f32]) {
        if buffer.is_empty() {
            return;
        }

        let ceiling_db = self.config.ceiling_dbfs;
        let ceiling_linear = db_to_linear(ceiling_db);
        let knee = self.config.knee_db.clamp(0.0, 12.0);
        let knee_start = ceiling_db - knee;

        let mut peak = 0.0_f32;
        let mut sum_sq = 0.0_f64;
        let mut max_gr = 0.0_f32;

        for sample in buffer.iter_mut() {
            let x = *sample;
            let abs = x.abs();
            let out = if abs <= 1e-6 {
                x
            } else {
                let in_db = linear_to_dbfs(abs);
                let out_db = if knee <= 0.001 {
                    in_db.min(ceiling_db)
                } else if in_db <= knee_start {
                    in_db
                } else if in_db >= ceiling_db + knee {
                    ceiling_db
                } else {
                    // Smooth quadratic knee approaching ceiling_db
                    let t = (in_db - knee_start) / (2.0 * knee);
                    let compressed = knee_start + (2.0 * knee) * (t - 0.5 * t * t);
                    compressed.min(ceiling_db)
                };
                let gr = (in_db - out_db).max(0.0);
                if gr > max_gr {
                    max_gr = gr;
                }
                let scaled = x.signum() * db_to_linear(out_db);
                // Hard brickwall safety clamp so floating-point rounding never exceeds ceiling
                scaled.clamp(-ceiling_linear, ceiling_linear)
            };

            *sample = out;
            let out_abs = out.abs();
            if out_abs > peak {
                peak = out_abs;
            }
            sum_sq += (out as f64) * (out as f64);
        }

        let rms = (sum_sq / buffer.len() as f64).sqrt() as f32;
        self.last_peak_dbfs = linear_to_dbfs(peak);
        self.last_rms_dbfs = linear_to_dbfs(rms);
        self.last_gr_db = max_gr;
    }

    pub fn ceiling_linear(&self) -> f32 {
        db_to_linear(self.config.ceiling_dbfs)
    }

    pub fn peak_dbfs(&self) -> f32 {
        self.last_peak_dbfs
    }

    pub fn rms_dbfs(&self) -> f32 {
        self.last_rms_dbfs
    }

    pub fn gain_reduction_db(&self) -> f32 {
        self.last_gr_db
    }
}
