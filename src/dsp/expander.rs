//! Stage 2: Zero-latency 6-band Linkwitz-Riley downward expander (Bertom Denoiser Classic model).

use std::f32::consts::PI;

use super::gain::db_to_linear;

/// Crossover frequencies for the 6-band splitter (Hz).
pub const EXPANDER_BAND_FREQS_HZ: [f32; 6] = [60.0, 183.0, 560.0, 1_700.0, 5_200.0, 16_000.0];

/// Default maximum attenuation per band in dB (eased on 60/183 Hz for deep chest voices).
pub const DEFAULT_BAND_MAX_ATTEN_DB: [f32; 6] = [-8.0, -4.0, -7.0, -8.0, -10.0, -12.0];

/// Progressive HF bias threshold offsets (dB) per band when `hf_bias` is enabled.
const HF_BIAS_OFFSETS_DB: [f32; 6] = [0.0, -1.5, -3.0, -5.0, -7.0, -9.0];

/// Configuration for Stage 2 (`BertomExpanderStage`).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ExpanderConfig {
    /// 60 Hz High-Pass Filter toggle (default `true`).
    pub hpf_enabled: bool,
    /// 16.0 kHz Low-Pass Filter toggle (default `false`).
    pub lpf_enabled: bool,
    /// Master threshold in post-gain dBFS (default `-25.0`).
    pub threshold_dbfs: f32,
    /// Progressive high-frequency threshold bias (default `true`).
    pub hf_bias: bool,
    /// Max attenuation per band in dB (negative values).
    pub band_max_atten_db: [f32; 6],
}

impl Default for ExpanderConfig {
    fn default() -> Self {
        Self {
            hpf_enabled: true,
            lpf_enabled: false,
            threshold_dbfs: -25.0,
            hf_bias: true,
            band_max_atten_db: DEFAULT_BAND_MAX_ATTEN_DB,
        }
    }
}

impl ExpanderConfig {
    /// Convert Simple Mode macro percentage (`0.0..=100.0`, default `65.0`) to post-gain threshold dBFS.
    pub fn threshold_from_macro_percent(percent: f32) -> f32 {
        let p = percent.clamp(0.0, 100.0);
        -51.0 + 0.4 * p
    }

    /// Convert current threshold dBFS back to Simple Mode macro percentage (`0.0..=100.0`).
    pub fn macro_percent(&self) -> f32 {
        ((self.threshold_dbfs + 51.0) / 0.4).clamp(0.0, 100.0)
    }
}

#[derive(Clone, Copy)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn butterworth_lp(sample_rate: f32, freq: f32) -> Self {
        let w0 = 2.0 * PI * freq.min(sample_rate * 0.45) / sample_rate;
        let q = std::f32::consts::FRAC_1_SQRT_2;
        let alpha = w0.sin() / (2.0 * q);
        let cos_w0 = w0.cos();
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 - cos_w0) * 0.5) / a0,
            b1: (1.0 - cos_w0) / a0,
            b2: ((1.0 - cos_w0) * 0.5) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn butterworth_hp(sample_rate: f32, freq: f32) -> Self {
        let w0 = 2.0 * PI * freq.min(sample_rate * 0.45) / sample_rate;
        let q = std::f32::consts::FRAC_1_SQRT_2;
        let alpha = w0.sin() / (2.0 * q);
        let cos_w0 = w0.cos();
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cos_w0) * 0.5) / a0,
            b1: -(1.0 + cos_w0) / a0,
            b2: ((1.0 + cos_w0) * 0.5) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// 4th-order Linkwitz-Riley (LR4) two-way crossover (two cascaded 2nd-order Butterworth filters).
#[derive(Clone, Copy)]
struct LinkwitzRiley4 {
    lp1: Biquad,
    lp2: Biquad,
    hp1: Biquad,
    hp2: Biquad,
}

impl LinkwitzRiley4 {
    fn new(sample_rate: f32, freq: f32) -> Self {
        Self {
            lp1: Biquad::butterworth_lp(sample_rate, freq),
            lp2: Biquad::butterworth_lp(sample_rate, freq),
            hp1: Biquad::butterworth_hp(sample_rate, freq),
            hp2: Biquad::butterworth_hp(sample_rate, freq),
        }
    }

    #[inline]
    fn split(&mut self, x: f32) -> (f32, f32) {
        let low = self.lp2.process(self.lp1.process(x));
        let high = self.hp2.process(self.hp1.process(x));
        (low, high)
    }
}

/// Zero-latency 6-band Linkwitz-Riley downward expander + Cutoff Threshold noise gate.
pub struct BertomExpanderStage {
    config: ExpanderConfig,
    hpf_60: [Biquad; 2],
    lpf_16k: [Biquad; 2],
    crossovers: [LinkwitzRiley4; 5],
    band_env: [f32; 6],
    band_gain: [f32; 6],
    env_attack: f32,
    env_release: f32,
    env_release_low: f32,
    gain_smooth: f32,
    gate_env: f32,
    gate_gain: f32,
    gate_attack: f32,
    gate_release: f32,
    gate_hold_samples: usize,
    gate_hold_counter: usize,
}

impl BertomExpanderStage {
    /// Create a new `BertomExpanderStage` for `sample_rate` (48,000 Hz internal).
    pub fn new(sample_rate: u32, config: ExpanderConfig) -> Self {
        let sr = sample_rate as f32;
        let crossovers = [
            LinkwitzRiley4::new(sr, EXPANDER_BAND_FREQS_HZ[1]), // 183 Hz
            LinkwitzRiley4::new(sr, EXPANDER_BAND_FREQS_HZ[2]), // 560 Hz
            LinkwitzRiley4::new(sr, EXPANDER_BAND_FREQS_HZ[3]), // 1.7 kHz
            LinkwitzRiley4::new(sr, EXPANDER_BAND_FREQS_HZ[4]), // 5.2 kHz
            LinkwitzRiley4::new(sr, EXPANDER_BAND_FREQS_HZ[5]), // 16.0 kHz
        ];

        Self {
            config,
            hpf_60: [
                Biquad::butterworth_hp(sr, EXPANDER_BAND_FREQS_HZ[0]),
                Biquad::butterworth_hp(sr, EXPANDER_BAND_FREQS_HZ[0]),
            ],
            lpf_16k: [
                Biquad::butterworth_lp(sr, EXPANDER_BAND_FREQS_HZ[5]),
                Biquad::butterworth_lp(sr, EXPANDER_BAND_FREQS_HZ[5]),
            ],
            crossovers,
            band_env: [0.0; 6],
            band_gain: [1.0; 6],
            env_attack: 1.0 - (-1.0 / (sr * 0.002)).exp(),
            env_release: 1.0 - (-1.0 / (sr * 0.080)).exp(),
            env_release_low: 1.0 - (-1.0 / (sr * 0.090)).exp(),
            gain_smooth: 1.0 - (-1.0 / (sr * 0.015)).exp(),
            gate_env: 0.0,
            gate_gain: 1.0,
            gate_attack: 1.0 - (-1.0 / (sr * 0.0015)).exp(),
            gate_release: 1.0 - (-1.0 / (sr * 0.120)).exp(),
            gate_hold_samples: (sr * 0.120).round() as usize,
            gate_hold_counter: 0,
        }
    }

    /// Update expander configuration without allocations.
    pub fn set_config(&mut self, config: ExpanderConfig) {
        self.config = config;
    }

    /// Process a buffer in-place with zero latency and zero allocations.
    pub fn process_in_place(&mut self, buffer: &mut [f32]) {
        for sample in buffer.iter_mut() {
            let mut x = *sample;

            if self.config.hpf_enabled {
                x = self.hpf_60[0].process(x);
                x = self.hpf_60[1].process(x);
            }
            if self.config.lpf_enabled {
                x = self.lpf_16k[0].process(x);
                x = self.lpf_16k[1].process(x);
            }

            // 6-band cascaded LR4 split
            let (b0, r0) = self.crossovers[0].split(x);
            let (b1, r1) = self.crossovers[1].split(r0);
            let (b2, r2) = self.crossovers[2].split(r1);
            let (b3, r3) = self.crossovers[3].split(r2);
            let (b4, b5) = self.crossovers[4].split(r3);
            let bands = [b0, b1, b2, b3, b4, b5];

            let mut sum = 0.0_f32;
            for (idx, &band_sample) in bands.iter().enumerate() {
                let abs = band_sample.abs();
                let coeff = if abs > self.band_env[idx] {
                    self.env_attack
                } else if idx < 2 {
                    self.env_release_low
                } else {
                    self.env_release
                };
                self.band_env[idx] += coeff * (abs - self.band_env[idx]);

                let env_db = if self.band_env[idx] <= 1e-6 {
                    -120.0
                } else {
                    20.0 * self.band_env[idx].log10()
                };

                let bias = if self.config.hf_bias {
                    HF_BIAS_OFFSETS_DB[idx]
                } else {
                    0.0
                };
                let eff_thresh = self.config.threshold_dbfs + bias;
                let max_atten = self.config.band_max_atten_db[idx].min(0.0);

                // Smooth downward expansion below effective threshold
                let target_atten_db = if env_db >= eff_thresh {
                    0.0
                } else {
                    let below = eff_thresh - env_db;
                    // 2.5:1 downward expansion slope clamped to max_atten
                    (-below * 1.5).max(max_atten)
                };
                let target_gain = db_to_linear(target_atten_db);
                self.band_gain[idx] += self.gain_smooth * (target_gain - self.band_gain[idx]);

                sum += band_sample * self.band_gain[idx];
            }

            *sample = sum;

            // Smooth downward noise gate controlled by Cutoff Threshold (-60 to 0 dBFS)
            // 1.5 ms attack, 120 ms hold/release
            let in_abs = x.abs();
            if in_abs > self.gate_env {
                self.gate_env += self.gate_attack * (in_abs - self.gate_env);
            } else {
                self.gate_env += self.gate_release * (in_abs - self.gate_env);
            }
            let gate_db = if self.gate_env <= 1e-6 {
                -120.0
            } else {
                20.0 * self.gate_env.log10()
            };
            if gate_db >= self.config.threshold_dbfs {
                self.gate_hold_counter = self.gate_hold_samples;
            } else if self.gate_hold_counter > 0 {
                self.gate_hold_counter -= 1;
            }

            let target_gate = if self.gate_hold_counter > 0 {
                1.0_f32
            } else {
                // Smooth downward gate attenuation (-36 dB floor below threshold)
                let below = (self.config.threshold_dbfs - gate_db).max(0.0);
                db_to_linear((-below * 2.5).max(-36.0))
            };
            let g_coeff = if target_gate > self.gate_gain {
                self.gate_attack
            } else {
                self.gate_release
            };
            self.gate_gain += g_coeff * (target_gate - self.gate_gain);
            *sample *= self.gate_gain;
        }
    }
}
