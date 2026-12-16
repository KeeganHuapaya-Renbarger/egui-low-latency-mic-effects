//! Pre-allocated windowed-sinc resampler with zero audio-thread heap allocations.

use std::f32::consts::PI;

const SINC_HALF_TAPS: usize = 8; // 16-tap Hann-windowed sinc
const RING_CAP: usize = 16_384;

/// Pre-allocated streaming resampler supporting 16 kHz, 44.1 kHz, 48 kHz, and 96 kHz.
pub struct WindowedSincResampler {
    from_rate: u32,
    to_rate: u32,
    step: f64,
    phase: f64,
    ring: Vec<f32>,
    write_pos: usize,
    available: usize,
}

impl WindowedSincResampler {
    /// Allocate all resampler buffers upfront for `from_rate -> to_rate`.
    pub fn new(from_rate: u32, to_rate: u32) -> Self {
        let step = from_rate as f64 / to_rate.max(1) as f64;
        Self {
            from_rate,
            to_rate,
            step,
            phase: SINC_HALF_TAPS as f64,
            ring: vec![0.0; RING_CAP],
            write_pos: SINC_HALF_TAPS * 2,
            available: SINC_HALF_TAPS * 2,
        }
    }

    /// Resample `input` into `output` without any heap allocations. Returns samples written.
    pub fn process(&mut self, input: &[f32], output: &mut [f32]) -> usize {
        if self.from_rate == self.to_rate {
            let n = input.len().min(output.len());
            output[..n].copy_from_slice(&input[..n]);
            return n;
        }

        // Push input samples into ring buffer
        for &s in input {
            self.ring[self.write_pos] = s;
            self.write_pos = (self.write_pos + 1) % RING_CAP;
            self.available += 1;
        }

        let cutoff = (self.to_rate as f32 / self.from_rate as f32).min(1.0) * 0.92;
        let mut out_count = 0usize;

        while out_count < output.len() && self.phase + (SINC_HALF_TAPS as f64) < self.available as f64 {
            let center = self.phase.floor() as isize;
            let frac = (self.phase - center as f64) as f32;

            let base_idx = (self.write_pos as isize - self.available as isize + center)
                .rem_euclid(RING_CAP as isize);

            let mut acc = 0.0_f32;
            let mut weight_sum = 0.0_f32;
            for tap in -(SINC_HALF_TAPS as isize)..=(SINC_HALF_TAPS as isize) {
                let idx = (base_idx + tap).rem_euclid(RING_CAP as isize) as usize;
                let x = tap as f32 - frac;
                let w = hann_sinc(x, cutoff, SINC_HALF_TAPS as f32);
                acc += self.ring[idx] * w;
                weight_sum += w;
            }

            output[out_count] = if weight_sum.abs() > 1e-6 {
                acc / weight_sum
            } else {
                0.0
            };
            out_count += 1;
            self.phase += self.step;
        }

        // Consume integer samples that are no longer needed by the sinc window
        let consume = (self.phase.floor() as usize).saturating_sub(SINC_HALF_TAPS);
        if consume > 0 && consume <= self.available {
            self.phase -= consume as f64;
            self.available -= consume;
        }

        out_count
    }
}

#[inline]
fn hann_sinc(x: f32, cutoff: f32, half_width: f32) -> f32 {
    if x.abs() >= half_width {
        return 0.0;
    }
    let sinc = if x.abs() < 1e-5 {
        cutoff
    } else {
        let px = PI * x * cutoff;
        px.sin() / (PI * x)
    };
    let hann = 0.5 * (1.0 + (PI * x / half_width).cos());
    sinc * hann
}
