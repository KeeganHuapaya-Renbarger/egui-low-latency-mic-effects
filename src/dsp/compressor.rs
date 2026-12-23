//! Stage 4: Zero-latency dual-release mastering compressor (TDR Kotelnikov model).

use std::f32::consts::PI;

use super::gain::{db_to_linear, linear_to_dbfs};

/// Configuration for Stage 4 (`KotelnikovCompressorStage`).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct CompressorConfig {
    /// Sidechain high-pass filter frequency in Hz (`Low Freq Relax`, default `100.0`).
    pub low_freq_relax_hz: f32,
    /// Peak/RMS detector blend in dB (`Peak Crest`, default `6.0`).
    pub peak_crest_db: f32,
    /// Compression threshold in dB (default `-24.0`).
    pub threshold_db: f32,
    /// Compression ratio (`1.5` to `6.0`, default `3.0`).
    pub ratio: f32,
    /// Soft knee width in dB (default `8.0`).
    pub knee_db: f32,
    /// Attack time in ms (default `10.0`).
    pub attack_ms: f32,
    /// Fast peak release time in ms (default `120.0`).
    pub peak_release_ms: f32,
    /// Slow RMS release time in ms (default `400.0`).
    pub rms_release_ms: f32,
    /// Makeup gain in dB (default `+6.0`).
    pub makeup_db: f32,
    /// Output gain in dB (default `+5.0`).
    pub out_gain_db: f32,
}

impl Default for CompressorConfig {
    fn default() -> Self {
        Self {
            low_freq_relax_hz: 100.0,
            peak_crest_db: 6.0,
            threshold_db: -24.0,
            ratio: 3.0,
            knee_db: 8.0,
            attack_ms: 10.0,
            peak_release_ms: 120.0,
            rms_release_ms: 400.0,
            makeup_db: 6.0,
            out_gain_db: 5.0,
        }
    }
}

/// Zero-latency dual-release mastering compressor.
pub struct KotelnikovCompressorStage {
    config: CompressorConfig,
    sample_rate: f32,
    sc_hpf_alpha: f32,
    sc_prev_in: f32,
    sc_prev_out: f32,
    peak_env: f32,
    rms_sq_env: f32,
    gr_db: f32,
    attack_coeff: f32,
    peak_rel_coeff: f32,
    rms_rel_coeff: f32,
}

impl KotelnikovCompressorStage {
    /// Create a new `KotelnikovCompressorStage` at `sample_rate` (48,000 Hz internal).
    pub fn new(sample_rate: u32, config: CompressorConfig) -> Self {
        let sr = sample_rate as f32;
        let mut stage = Self {
            config,
            sample_rate: sr,
            sc_hpf_alpha: 0.0,
            sc_prev_in: 0.0,
            sc_prev_out: 0.0,
            peak_env: 0.0,
            rms_sq_env: 0.0,
            gr_db: 0.0,
            attack_coeff: 0.0,
            peak_rel_coeff: 0.0,
            rms_rel_coeff: 0.0,
        };
        stage.recompute_coeffs();
        stage
    }

    /// Update compressor configuration without allocations.
    pub fn set_config(&mut self, config: CompressorConfig) {
        self.config = config;
        self.recompute_coeffs();
    }

    fn recompute_coeffs(&mut self) {
        let sr = self.sample_rate;
        let rc = 1.0 / (2.0 * PI * self.config.low_freq_relax_hz.max(10.0));
        let dt = 1.0 / sr;
        self.sc_hpf_alpha = rc / (rc + dt);

        self.attack_coeff = 1.0 - (-1.0 / (sr * (self.config.attack_ms.max(0.1) * 0.001))).exp();
        self.peak_rel_coeff =
            1.0 - (-1.0 / (sr * (self.config.peak_release_ms.max(1.0) * 0.001))).exp();
        self.rms_rel_coeff =
            1.0 - (-1.0 / (sr * (self.config.rms_release_ms.max(1.0) * 0.001))).exp();
    }

    /// Current gain reduction in dB (positive value = amount reduced).
    pub fn gain_reduction_db(&self) -> f32 {
        self.gr_db
    }

    /// Process a buffer in-place with zero latency and zero allocations.
    pub fn process_in_place(&mut self, buffer: &mut [f32]) {
        let ratio = self.config.ratio.clamp(1.5, 6.0);
        let thresh = self.config.threshold_db;
        let knee = self.config.knee_db.max(0.0);
        let post_gain = db_to_linear(self.config.makeup_db + self.config.out_gain_db);

        // Crest blend weight from peak_crest_db (6.0 dB => balanced blend)
        let crest_weight = (self.config.peak_crest_db / 12.0).clamp(0.0, 1.0);

        for sample in buffer.iter_mut() {
            let x = *sample;

            // 6 dB/Oct sidechain HPF @ 100 Hz
            let sc = self.sc_hpf_alpha * (self.sc_prev_out + x - self.sc_prev_in);
            self.sc_prev_in = x;
            self.sc_prev_out = sc;

            let sc_abs = sc.abs();
            // Fast peak detector
            if sc_abs > self.peak_env {
                self.peak_env += self.attack_coeff * (sc_abs - self.peak_env);
            } else {
                self.peak_env += self.peak_rel_coeff * (sc_abs - self.peak_env);
            }

            // RMS loudness detector
            let sc_sq = sc * sc;
            if sc_sq > self.rms_sq_env {
                self.rms_sq_env += self.attack_coeff * (sc_sq - self.rms_sq_env);
            } else {
                self.rms_sq_env += self.rms_rel_coeff * (sc_sq - self.rms_sq_env);
            }
            let rms_env = self.rms_sq_env.max(0.0).sqrt();

            let peak_db = linear_to_dbfs(self.peak_env);
            let rms_db = linear_to_dbfs(rms_env);
            let detector_db = crest_weight * peak_db + (1.0 - crest_weight) * rms_db;

            // Soft-knee gain reduction curve
            let gr = soft_knee_gain_reduction(detector_db, thresh, ratio, knee);
            self.gr_db = gr;

            *sample = x * db_to_linear(-gr) * post_gain;
        }
    }
}

#[inline]
fn soft_knee_gain_reduction(input_db: f32, thresh_db: f32, ratio: f32, knee_db: f32) -> f32 {
    let slope = 1.0 - 1.0 / ratio;
    if knee_db <= 0.001 {
        if input_db > thresh_db {
            (input_db - thresh_db) * slope
        } else {
            0.0
        }
    } else {
        let half_knee = knee_db * 0.5;
        if input_db <= thresh_db - half_knee {
            0.0
        } else if input_db >= thresh_db + half_knee {
            (input_db - thresh_db) * slope
        } else {
            let over = input_db - thresh_db + half_knee;
            slope * (over * over) / (2.0 * knee_db)
        }
    }
}
