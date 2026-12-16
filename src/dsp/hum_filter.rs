//! Zero-latency biquad notch filter for 60 Hz / 50 Hz electrical hum + 2nd harmonic.

use std::f32::consts::PI;

use serde::{Deserialize, Serialize};

/// Mains electrical hum fundamental frequency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum HumFreq {
    #[default]
    Hz60,
    Hz50,
}

impl HumFreq {
    pub fn fundamental_hz(self) -> f32 {
        match self {
            Self::Hz60 => 60.0,
            Self::Hz50 => 50.0,
        }
    }
}

/// Configuration for the electrical hum notch filter.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct HumNotchConfig {
    pub enabled: bool,
    pub frequency: HumFreq,
}

#[derive(Clone, Copy)]
struct NotchBiquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl NotchBiquad {
    fn new(sample_rate: f32, freq_hz: f32, q: f32) -> Self {
        let w0 = 2.0 * PI * freq_hz / sample_rate;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: 1.0 / a0,
            b1: (-2.0 * cos_w0) / a0,
            b2: 1.0 / a0,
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

/// Zero-latency high-Q notch stage targeting fundamental (60/50 Hz) and 2nd harmonic (120/100 Hz).
pub struct HumNotchStage {
    config: HumNotchConfig,
    sample_rate: f32,
    notch_f1_a: NotchBiquad,
    notch_f1_b: NotchBiquad,
    notch_f2_a: NotchBiquad,
    notch_f2_b: NotchBiquad,
}

impl HumNotchStage {
    pub fn new(sample_rate: u32, config: HumNotchConfig) -> Self {
        let sr = sample_rate as f32;
        let f1 = config.frequency.fundamental_hz();
        let f2 = f1 * 2.0;
        Self {
            config,
            sample_rate: sr,
            notch_f1_a: NotchBiquad::new(sr, f1, 8.0),
            notch_f1_b: NotchBiquad::new(sr, f1, 8.0),
            notch_f2_a: NotchBiquad::new(sr, f2, 8.0),
            notch_f2_b: NotchBiquad::new(sr, f2, 8.0),
        }
    }

    pub fn set_config(&mut self, config: HumNotchConfig) {
        if config.frequency != self.config.frequency {
            let f1 = config.frequency.fundamental_hz();
            let f2 = f1 * 2.0;
            self.notch_f1_a = NotchBiquad::new(self.sample_rate, f1, 8.0);
            self.notch_f1_b = NotchBiquad::new(self.sample_rate, f1, 8.0);
            self.notch_f2_a = NotchBiquad::new(self.sample_rate, f2, 8.0);
            self.notch_f2_b = NotchBiquad::new(self.sample_rate, f2, 8.0);
        }
        self.config = config;
    }

    pub fn process_in_place(&mut self, buffer: &mut [f32]) {
        if !self.config.enabled {
            return;
        }
        for s in buffer.iter_mut() {
            let mut x = *s;
            x = self.notch_f1_a.process(x);
            x = self.notch_f1_b.process(x);
            x = self.notch_f2_a.process(x);
            x = self.notch_f2_b.process(x);
            *s = x;
        }
    }
}
