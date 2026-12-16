//! Stage 3: Pure-Rust `nnnoiseless` RNNoise denoiser with bypass toggle and VAD grace hold.

use nnnoiseless::DenoiseState;

use super::FRAME_SIZE;

/// Configuration for Stage 3 (`RnNoiseStage`).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RnNoiseConfig {
    /// Enable/disable toggle (default `true`). When `false`, bypasses with `0.0 ms` latency.
    pub enabled: bool,
    /// VAD threshold (`0.0` to `0.85`, default `0.60`).
    pub vad_threshold: f32,
    /// VAD grace period in milliseconds (default `200.0 ms` = 20 frames).
    pub vad_grace_ms: f32,
    /// Retroactive grace in milliseconds (default `0.0 ms`).
    pub retroactive_grace_ms: f32,
}

impl Default for RnNoiseConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            vad_threshold: 0.60,
            vad_grace_ms: 200.0,
            retroactive_grace_ms: 0.0,
        }
    }
}

/// Pure-Rust `nnnoiseless` RNNoise stage operating on 480-sample (10 ms) frames at 48 kHz.
pub struct RnNoiseStage {
    config: RnNoiseConfig,
    state: Box<DenoiseState<'static>>,
    in_buf: [f32; FRAME_SIZE],
    out_buf: [f32; FRAME_SIZE],
    frame_pos: usize,
    grace_frames_remaining: usize,
    gate_gain: f32,
    last_vad_prob: f32,
}

impl RnNoiseStage {
    /// Create a new `RnNoiseStage` with pre-allocated 480-sample frame buffers.
    pub fn new(config: RnNoiseConfig) -> Self {
        Self {
            config,
            state: DenoiseState::new(),
            in_buf: [0.0; FRAME_SIZE],
            out_buf: [0.0; FRAME_SIZE],
            frame_pos: 0,
            grace_frames_remaining: 0,
            gate_gain: 1.0,
            last_vad_prob: 0.0,
        }
    }

    /// Update configuration without allocations.
    pub fn set_config(&mut self, config: RnNoiseConfig) {
        self.config = config;
    }

    /// Latency introduced by this stage in samples (`480` when enabled, `0` when bypassed).
    pub fn latency_samples(&self) -> usize {
        if self.config.enabled {
            FRAME_SIZE
        } else {
            0
        }
    }

    /// Last frame's RNNoise VAD probability (`0.0` to `1.0`).
    pub fn last_vad_prob(&self) -> f32 {
        self.last_vad_prob
    }

    /// Process a buffer in-place with zero heap allocations.
    pub fn process_in_place(&mut self, buffer: &mut [f32]) {
        self.process_in_place_with_energy(buffer, -120.0, -25.0);
    }

    /// Process a buffer in-place with energy-assisted VAD hold for sustained singing/notes.
    pub fn process_in_place_with_energy(
        &mut self,
        buffer: &mut [f32],
        post_gain_rms_dbfs: f32,
        noise_threshold_dbfs: f32,
    ) {
        if !self.config.enabled {
            return;
        }

        let vad_thresh = self.config.vad_threshold.clamp(0.0, 0.85);
        let grace_frames = ((self.config.vad_grace_ms.max(0.0)) / 10.0).round() as usize;
        let strong_vocal_energy = post_gain_rms_dbfs >= noise_threshold_dbfs + 6.0;

        for sample in buffer.iter_mut() {
            // Scale [-1.0, 1.0] -> i16 range for nnnoiseless
            self.in_buf[self.frame_pos] = *sample * 32768.0;
            let delayed_out = self.out_buf[self.frame_pos];
            *sample = delayed_out;
            self.frame_pos += 1;

            if self.frame_pos == FRAME_SIZE {
                let mut denoised = [0.0_f32; FRAME_SIZE];
                let vad_prob = self.state.process_frame(&mut denoised, &self.in_buf);
                self.last_vad_prob = vad_prob;

                if vad_prob >= vad_thresh || strong_vocal_energy {
                    self.grace_frames_remaining = grace_frames;
                } else if self.grace_frames_remaining > 0 {
                    self.grace_frames_remaining -= 1;
                }

                // When VAD + grace is inactive, smoothly attenuate residual noise floor
                let target_gate =
                    if self.grace_frames_remaining > 0 || vad_prob >= vad_thresh || strong_vocal_energy {
                        1.0_f32
                    } else {
                        0.05012_f32 // -26.0 dB soft floor
                    };

                let smooth = if target_gate > self.gate_gain { 0.30 } else { 0.08 };
                for (i, &s) in denoised.iter().enumerate() {
                    self.gate_gain += smooth * (target_gate - self.gate_gain);
                    self.out_buf[i] = (s / 32768.0) * self.gate_gain;
                }
                self.frame_pos = 0;
            }
        }
    }
}
