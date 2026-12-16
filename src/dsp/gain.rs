//! Stage 1: Clean linear input gain with ~5 ms per-sample parameter smoothing.

/// Configuration for Stage 1 (`InputGainStage`).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct InputGainConfig {
    /// Gain in dB (`-12.0` to `+40.0`, default `+10.0`).
    pub gain_db: f32,
}

impl Default for InputGainConfig {
    fn default() -> Self {
        Self { gain_db: 10.0 }
    }
}

/// Zero-allocation input gain stage with ~5 ms linear ramping.
pub struct InputGainStage {
    current_linear: f32,
    target_linear: f32,
    step_linear: f32,
    ramp_samples: usize,
    samples_remaining: usize,
    last_peak_dbfs: f32,
    last_rms_dbfs: f32,
}

impl InputGainStage {
    /// Create a new `InputGainStage` at `sample_rate` (48,000 Hz internal).
    pub fn new(sample_rate: u32, config: InputGainConfig) -> Self {
        let ramp_samples = ((sample_rate as f32) * 0.005).round().max(1.0) as usize;
        let initial = db_to_linear(config.gain_db.clamp(-12.0, 40.0));
        Self {
            current_linear: initial,
            target_linear: initial,
            step_linear: 0.0,
            ramp_samples,
            samples_remaining: 0,
            last_peak_dbfs: -120.0,
            last_rms_dbfs: -120.0,
        }
    }

    /// Update target gain in dB (`-12.0` to `+40.0`) with ~5 ms smoothing.
    pub fn set_config(&mut self, config: InputGainConfig) {
        let clamped_db = config.gain_db.clamp(-12.0, 40.0);
        let new_target = db_to_linear(clamped_db);
        if (new_target - self.target_linear).abs() > 1e-6 {
            self.target_linear = new_target;
            self.samples_remaining = self.ramp_samples;
            self.step_linear = (self.target_linear - self.current_linear) / self.ramp_samples as f32;
        }
    }

    /// Process a buffer in-place and update post-gain peak/RMS dBFS readings.
    pub fn process_in_place(&mut self, buffer: &mut [f32]) {
        if buffer.is_empty() {
            return;
        }

        let mut peak = 0.0_f32;
        let mut sum_sq = 0.0_f64;

        for sample in buffer.iter_mut() {
            if self.samples_remaining > 0 {
                self.current_linear += self.step_linear;
                self.samples_remaining -= 1;
                if self.samples_remaining == 0 {
                    self.current_linear = self.target_linear;
                }
            }
            let out = *sample * self.current_linear;
            *sample = out;

            let abs = out.abs();
            if abs > peak {
                peak = abs;
            }
            sum_sq += (out as f64) * (out as f64);
        }

        let rms = (sum_sq / buffer.len() as f64).sqrt() as f32;
        self.last_peak_dbfs = linear_to_dbfs(peak);
        self.last_rms_dbfs = linear_to_dbfs(rms);
    }

    /// Post-gain peak level in dBFS.
    pub fn peak_dbfs(&self) -> f32 {
        self.last_peak_dbfs
    }

    /// Post-gain RMS level in dBFS.
    pub fn rms_dbfs(&self) -> f32 {
        self.last_rms_dbfs
    }
}

#[inline]
pub(crate) fn db_to_linear(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

#[inline]
pub(crate) fn linear_to_dbfs(linear: f32) -> f32 {
    if linear <= 1e-6 {
        -120.0
    } else {
        20.0 * linear.log10()
    }
}
