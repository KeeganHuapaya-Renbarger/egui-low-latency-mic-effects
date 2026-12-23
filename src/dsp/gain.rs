//! Stage 1: Clean linear input gain with ~5 ms per-sample parameter smoothing
//! and optional downward-only auto peak cap at the -12.0 dBFS Ideal Speech Zone ceiling.

/// Configuration for Stage 1 (`InputGainStage`).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct InputGainConfig {
    /// Gain in dB (`-24.0` to `+40.0`, default `+10.0`).
    pub gain_db: f32,
    /// Downward-only auto peak trim above `-12.0 dBFS` post-gain (never boosts quiet audio).
    pub auto_peak_cap: bool,
}

impl Default for InputGainConfig {
    fn default() -> Self {
        Self {
            gain_db: 10.0,
            auto_peak_cap: true,
        }
    }
}

/// Zero-allocation input gain stage with ~5 ms linear ramping and dual-release auto peak cap.
pub struct InputGainStage {
    current_linear: f32,
    target_linear: f32,
    step_linear: f32,
    ramp_samples: usize,
    samples_remaining: usize,
    auto_peak_cap: bool,
    ceiling_linear: f32,
    peak_hold_samples: usize,
    peak_hold_counter: usize,
    peak_hold_env: f32,
    trim_linear: f32,
    sustain_env: f32,
    alpha_attack: f32,
    alpha_fast_release: f32,
    alpha_slow_release: f32,
    alpha_sustain_attack: f32,
    alpha_sustain_release: f32,
    last_peak_dbfs: f32,
    last_rms_dbfs: f32,
}

impl InputGainStage {
    /// Create a new `InputGainStage` at `sample_rate` (48,000 Hz internal).
    pub fn new(sample_rate: u32, config: InputGainConfig) -> Self {
        let sr = (sample_rate as f32).max(1.0);
        let ramp_samples = (sr * 0.005).round().max(1.0) as usize;
        let peak_hold_samples = (sr * 0.010).round().max(1.0) as usize;
        let initial = db_to_linear(config.gain_db.clamp(-24.0, 40.0));
        Self {
            current_linear: initial,
            target_linear: initial,
            step_linear: 0.0,
            ramp_samples,
            samples_remaining: 0,
            auto_peak_cap: config.auto_peak_cap,
            ceiling_linear: db_to_linear(-12.0),
            peak_hold_samples,
            peak_hold_counter: 0,
            peak_hold_env: 0.0,
            trim_linear: 1.0,
            sustain_env: 0.0,
            alpha_attack: 1.0 - (-1.0 / (0.0015 * sr)).exp(),
            alpha_fast_release: 1.0 - (-1.0 / (0.120 * sr)).exp(),
            alpha_slow_release: 1.0 - (-1.0 / (0.400 * sr)).exp(),
            alpha_sustain_attack: 1.0 - (-1.0 / (0.150 * sr)).exp(),
            alpha_sustain_release: 1.0 - (-1.0 / (0.400 * sr)).exp(),
            last_peak_dbfs: -120.0,
            last_rms_dbfs: -120.0,
        }
    }

    /// Update target gain in dB (`-24.0` to `+40.0`) with ~5 ms smoothing.
    pub fn set_config(&mut self, config: InputGainConfig) {
        let clamped_db = config.gain_db.clamp(-24.0, 40.0);
        let new_target = db_to_linear(clamped_db);
        if (new_target - self.target_linear).abs() > 1e-6 {
            self.target_linear = new_target;
            self.samples_remaining = self.ramp_samples;
            self.step_linear = (self.target_linear - self.current_linear) / self.ramp_samples as f32;
        }
        self.auto_peak_cap = config.auto_peak_cap;
        if !self.auto_peak_cap {
            self.peak_hold_counter = 0;
            self.peak_hold_env = 0.0;
            self.trim_linear = 1.0;
            self.sustain_env = 0.0;
        }
    }

    /// Clear envelope, peak-hold, and gain-ramp state.
    pub fn reset(&mut self) {
        self.current_linear = self.target_linear;
        self.samples_remaining = 0;
        self.peak_hold_counter = 0;
        self.peak_hold_env = 0.0;
        self.trim_linear = 1.0;
        self.sustain_env = 0.0;
        self.last_peak_dbfs = -120.0;
        self.last_rms_dbfs = -120.0;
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
            let mut out = *sample * self.current_linear;

            if self.auto_peak_cap {
                let raw_abs = out.abs();
                if raw_abs >= self.peak_hold_env {
                    self.peak_hold_env = raw_abs;
                    self.peak_hold_counter = self.peak_hold_samples;
                } else if self.peak_hold_counter > 0 {
                    self.peak_hold_counter -= 1;
                } else {
                    self.peak_hold_env = raw_abs;
                }

                let desired_trim = if self.peak_hold_env > self.ceiling_linear {
                    (self.ceiling_linear / self.peak_hold_env).clamp(0.0625, 1.0)
                } else {
                    1.0
                };

                // Track sustained loudness so quick laughs release fast (~120 ms)
                // while sustained close-mic talking holds smoothly (~400 ms).
                let excess = 1.0 - desired_trim;
                if excess > self.sustain_env {
                    self.sustain_env += self.alpha_sustain_attack * (excess - self.sustain_env);
                } else {
                    self.sustain_env += self.alpha_sustain_release * (excess - self.sustain_env);
                }

                if desired_trim < self.trim_linear {
                    self.trim_linear += self.alpha_attack * (desired_trim - self.trim_linear);
                } else {
                    let sustain_blend = (self.sustain_env * 2.5).clamp(0.0, 1.0);
                    let alpha_rel = self.alpha_fast_release
                        + sustain_blend * (self.alpha_slow_release - self.alpha_fast_release);
                    self.trim_linear += alpha_rel * (desired_trim - self.trim_linear);
                    if self.trim_linear > 0.9999 {
                        self.trim_linear = 1.0;
                    }
                }

                out *= self.trim_linear;
            }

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


