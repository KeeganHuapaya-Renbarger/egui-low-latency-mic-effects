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

/// Zero-latency envelope-following soft-knee safety limiter with brickwall ceiling at `-1.0 dBFS`.
pub struct SoftKneeLimiterStage {
    config: LimiterConfig,
    alpha_attack: f32,
    alpha_release: f32,
    env: f32,
    gain_linear: f32,
    last_peak_dbfs: f32,
    last_rms_dbfs: f32,
    last_gr_db: f32,
}

impl SoftKneeLimiterStage {
    /// Create a new `SoftKneeLimiterStage` at 48,000 Hz.
    pub fn new(config: LimiterConfig) -> Self {
        Self::with_sample_rate(48_000, config)
    }

    /// Create a new `SoftKneeLimiterStage` at `sample_rate`.
    pub fn with_sample_rate(sample_rate: u32, config: LimiterConfig) -> Self {
        let sr = (sample_rate as f32).max(1.0);
        Self {
            config,
            // Fast 0.2 ms attack catches peaks; smooth 60 ms release avoids waveform bending
            alpha_attack: 1.0 - (-1.0 / (0.0002 * sr)).exp(),
            alpha_release: 1.0 - (-1.0 / (0.060 * sr)).exp(),
            env: 0.0,
            gain_linear: 1.0,
            last_peak_dbfs: -120.0,
            last_rms_dbfs: -120.0,
            last_gr_db: 0.0,
        }
    }

    /// Update limiter configuration without allocations.
    pub fn set_config(&mut self, config: LimiterConfig) {
        self.config = config;
    }

    /// Clear envelope, gain-reduction, and meter state.
    pub fn reset(&mut self) {
        self.env = 0.0;
        self.gain_linear = 1.0;
        self.last_peak_dbfs = -120.0;
        self.last_rms_dbfs = -120.0;
        self.last_gr_db = 0.0;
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

            // Envelope follower on signal magnitude (fast 0.2 ms attack, smooth 60 ms release)
            if abs > self.env {
                self.env += self.alpha_attack * (abs - self.env);
            } else {
                self.env += self.alpha_release * (abs - self.env);
            }

            let target_gain_db = if self.env <= 1e-6 {
                0.0
            } else {
                let env_db = linear_to_dbfs(self.env);
                let out_db = if knee <= 0.001 {
                    env_db.min(ceiling_db)
                } else if env_db <= knee_start {
                    env_db
                } else if env_db >= ceiling_db + knee {
                    ceiling_db
                } else {
                    // Smooth quadratic knee approaching ceiling_db
                    let t = (env_db - knee_start) / (2.0 * knee);
                    let compressed = knee_start + (2.0 * knee) * (t - 0.5 * t * t);
                    compressed.min(ceiling_db)
                };
                (out_db - env_db).min(0.0)
            };

            let target_gain = db_to_linear(target_gain_db);
            if target_gain < self.gain_linear {
                self.gain_linear += self.alpha_attack * (target_gain - self.gain_linear);
            } else {
                self.gain_linear += self.alpha_release * (target_gain - self.gain_linear);
            }

            let gr = -target_gain_db;
            if gr > max_gr {
                max_gr = gr;
            }

            // Apply smoothed gain multiplier, then hard-clamp only as a last-resort safety net
            let out = (x * self.gain_linear).clamp(-ceiling_linear, ceiling_linear);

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
