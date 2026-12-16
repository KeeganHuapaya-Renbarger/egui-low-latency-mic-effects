//! Deterministic synthetic noise and transient generators for DSP TDD tests.

use std::f32::consts::PI;

/// Deterministic 64-bit SplitMix64 PRNG.
pub struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform float in `[-1.0, 1.0)`.
    pub fn next_f32_bipolar(&mut self) -> f32 {
        let bits = (self.next_u64() >> 40) as u32;
        (bits as f32 / (1u32 << 24) as f32) * 2.0 - 1.0
    }
}

/// Convert dBFS to linear amplitude.
pub fn db_to_linear(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

/// Normalize a buffer to a target RMS in dBFS.
pub fn normalize_rms_dbfs(samples: &mut [f32], target_dbfs: f32) {
    if samples.is_empty() {
        return;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let rms = (sum_sq / samples.len() as f64).sqrt() as f32;
    if rms > 1e-12 {
        let scale = db_to_linear(target_dbfs) / rms;
        for s in samples.iter_mut() {
            *s *= scale;
        }
    }
}

/// Attenuate a signal by `atten_db` (e.g., `-12.0`, `-24.0`, `-36.0`).
pub fn apply_gain_db(samples: &[f32], gain_db: f32) -> Vec<f32> {
    let g = db_to_linear(gain_db);
    samples.iter().map(|&s| s * g).collect()
}

/// Simple 2nd-order biquad filter for deterministic noise shaping.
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
    fn lowpass(sample_rate: f32, freq: f32, q: f32) -> Self {
        let w0 = 2.0 * PI * freq / sample_rate;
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

    fn bandpass(sample_rate: f32, freq: f32, q: f32) -> Self {
        let w0 = 2.0 * PI * freq / sample_rate;
        let alpha = w0.sin() / (2.0 * q);
        let cos_w0 = w0.cos();
        let a0 = 1.0 + alpha;
        Self {
            b0: alpha / a0,
            b1: 0.0,
            b2: -alpha / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// PC Fan / AC noise: resonant low-pass filtered pink noise (180-350 Hz) with slow 3 Hz blade modulation.
pub fn generate_pc_fan_ac(num_samples: usize, sample_rate: u32, level_dbfs: f32, seed: u64) -> Vec<f32> {
    let mut rng = DeterministicRng::new(seed);
    let sr = sample_rate as f32;
    let mut lpf = Biquad::lowpass(sr, 350.0, 1.4);
    let mut res = Biquad::bandpass(sr, 240.0, 2.2);

    // Paul Kellet pink noise approximation state
    let (mut b0, mut b1, mut b2, mut b3, mut b4, mut b5, mut b6) =
        (0.0_f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);

    let mut out = Vec::with_capacity(num_samples);
    for i in 0..num_samples {
        let white = rng.next_f32_bipolar();
        b0 = 0.99886 * b0 + white * 0.0555179;
        b1 = 0.99332 * b1 + white * 0.0750759;
        b2 = 0.96900 * b2 + white * 0.153_852;
        b3 = 0.86650 * b3 + white * 0.3104856;
        b4 = 0.55000 * b4 + white * 0.5329522;
        b5 = -0.7616 * b5 - white * 0.0168980;
        let pink = (b0 + b1 + b2 + b3 + b4 + b5 + b6 + white * 0.5362) * 0.11;
        b6 = white * 0.115926;

        let shaped = lpf.process(pink) + 0.6 * res.process(pink);
        let mod_3hz = 0.75 + 0.25 * (2.0 * PI * 3.0 * i as f32 / sr).sin();
        out.push(shaped * mod_3hz);
    }

    normalize_rms_dbfs(&mut out, level_dbfs);
    out
}

/// Freeway / Traffic rumble: heavy brownian noise (30-160 Hz).
pub fn generate_traffic_rumble(num_samples: usize, sample_rate: u32, level_dbfs: f32, seed: u64) -> Vec<f32> {
    let mut rng = DeterministicRng::new(seed);
    let sr = sample_rate as f32;
    let mut lpf = Biquad::lowpass(sr, 160.0, 0.9);
    let mut brown = 0.0_f32;
    let mut out = Vec::with_capacity(num_samples);

    for _ in 0..num_samples {
        let white = rng.next_f32_bipolar();
        brown = (brown + 0.02 * white).clamp(-1.0, 1.0) * 0.995;
        out.push(lpf.process(brown));
    }

    normalize_rms_dbfs(&mut out, level_dbfs);
    out
}

/// 60 Hz electrical hum + 120/180/300 Hz harmonics + low-level white hiss.
pub fn generate_electrical_hum_hiss(
    num_samples: usize,
    sample_rate: u32,
    level_dbfs: f32,
    seed: u64,
) -> Vec<f32> {
    let mut rng = DeterministicRng::new(seed);
    let sr = sample_rate as f32;
    let mut out = Vec::with_capacity(num_samples);

    for i in 0..num_samples {
        let t = i as f32 / sr;
        let hum = 0.60 * (2.0 * PI * 60.0 * t).sin()
            + 0.25 * (2.0 * PI * 120.0 * t).sin()
            + 0.15 * (2.0 * PI * 180.0 * t).sin()
            + 0.08 * (2.0 * PI * 300.0 * t).sin();
        let hiss = 0.08 * rng.next_f32_bipolar();
        out.push(hum + hiss);
    }

    normalize_rms_dbfs(&mut out, level_dbfs);
    out
}

/// Inject a +18 dB transient vocal burst mid-sentence into an existing buffer.
pub fn inject_loud_spike(samples: &mut [f32], sample_rate: u32, spike_db: f32) {
    if samples.is_empty() {
        return;
    }
    let center = samples.len() / 2;
    let burst_len = (sample_rate as usize / 20).min(samples.len()); // 50 ms burst
    let start = center.saturating_sub(burst_len / 2);
    let end = (start + burst_len).min(samples.len());
    let gain = db_to_linear(spike_db);

    for (idx, s) in samples[start..end].iter_mut().enumerate() {
        let env = (PI * idx as f32 / burst_len as f32).sin();
        let burst = env * 0.5 * (2.0 * PI * 440.0 * idx as f32 / sample_rate as f32).sin() * gain;
        *s += burst;
    }
}
