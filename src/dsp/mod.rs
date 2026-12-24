//! Zero-allocation 5-stage real-time DSP pipeline operating internally at 48,000 Hz.

pub mod compressor;
pub mod denoise;
pub mod expander;
pub mod gain;
pub mod limiter;
pub mod resampler;

use std::sync::atomic::{AtomicU32, Ordering};

use compressor::{CompressorConfig, KotelnikovCompressorStage};
use denoise::{RnNoiseConfig, RnNoiseStage};
use expander::{BertomExpanderStage, ExpanderConfig};
use gain::{InputGainConfig, InputGainStage};
use limiter::{LimiterConfig, SoftKneeLimiterStage};
use resampler::WindowedSincResampler;

/// Internal DSP sample rate (48,000 Hz).
pub const INTERNAL_SAMPLE_RATE: u32 = 48_000;
/// Internal frame size (480 samples = 10.0 ms at 48 kHz).
pub const FRAME_SIZE: usize = 480;

const SCRATCH_CAP: usize = 8192;

/// Combined configuration for all 5 DSP stages.
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct DspConfig {
    pub input_gain: InputGainConfig,
    pub expander: ExpanderConfig,
    pub denoise: RnNoiseConfig,
    pub compressor: CompressorConfig,
    pub limiter: LimiterConfig,
}

/// Lock-free atomic telemetry exposed from the audio thread to the UI.
#[derive(Default)]
pub struct DspTelemetry {
    post_gain_peak_bits: AtomicU32,
    post_gain_rms_bits: AtomicU32,
    post_gain_syllable_bits: AtomicU32,
    output_peak_bits: AtomicU32,
    output_rms_bits: AtomicU32,
    output_syllable_bits: AtomicU32,
    total_gr_bits: AtomicU32,
}

/// Snapshot of lock-free DSP telemetry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DspTelemetrySnapshot {
    pub post_gain_peak_dbfs: f32,
    pub post_gain_rms_dbfs: f32,
    pub post_gain_syllable_dbfs: f32,
    pub output_peak_dbfs: f32,
    pub output_rms_dbfs: f32,
    pub output_syllable_dbfs: f32,
    pub total_gain_reduction_db: f32,
}

impl DspTelemetry {
    pub fn new() -> Self {
        let neg_inf = (-120.0_f32).to_bits();
        Self {
            post_gain_peak_bits: AtomicU32::new(neg_inf),
            post_gain_rms_bits: AtomicU32::new(neg_inf),
            post_gain_syllable_bits: AtomicU32::new(neg_inf),
            output_peak_bits: AtomicU32::new(neg_inf),
            output_rms_bits: AtomicU32::new(neg_inf),
            output_syllable_bits: AtomicU32::new(neg_inf),
            total_gr_bits: AtomicU32::new(0.0_f32.to_bits()),
        }
    }

    pub fn update(&self, snap: DspTelemetrySnapshot) {
        self.post_gain_peak_bits
            .store(snap.post_gain_peak_dbfs.to_bits(), Ordering::Relaxed);
        self.post_gain_rms_bits
            .store(snap.post_gain_rms_dbfs.to_bits(), Ordering::Relaxed);
        self.post_gain_syllable_bits
            .store(snap.post_gain_syllable_dbfs.to_bits(), Ordering::Relaxed);
        self.output_peak_bits
            .store(snap.output_peak_dbfs.to_bits(), Ordering::Relaxed);
        self.output_rms_bits
            .store(snap.output_rms_dbfs.to_bits(), Ordering::Relaxed);
        self.output_syllable_bits
            .store(snap.output_syllable_dbfs.to_bits(), Ordering::Relaxed);
        self.total_gr_bits
            .store(snap.total_gain_reduction_db.to_bits(), Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> DspTelemetrySnapshot {
        DspTelemetrySnapshot {
            post_gain_peak_dbfs: f32::from_bits(self.post_gain_peak_bits.load(Ordering::Relaxed)),
            post_gain_rms_dbfs: f32::from_bits(self.post_gain_rms_bits.load(Ordering::Relaxed)),
            post_gain_syllable_dbfs: f32::from_bits(
                self.post_gain_syllable_bits.load(Ordering::Relaxed),
            ),
            output_peak_dbfs: f32::from_bits(self.output_peak_bits.load(Ordering::Relaxed)),
            output_rms_dbfs: f32::from_bits(self.output_rms_bits.load(Ordering::Relaxed)),
            output_syllable_dbfs: f32::from_bits(
                self.output_syllable_bits.load(Ordering::Relaxed),
            ),
            total_gain_reduction_db: f32::from_bits(self.total_gr_bits.load(Ordering::Relaxed)),
        }
    }
}

/// Zero-allocation 5-stage real-time DSP pipeline.
pub struct DspPipeline {
    input_resampler: WindowedSincResampler,
    output_resampler: WindowedSincResampler,
    gain: InputGainStage,
    expander: BertomExpanderStage,
    denoise: RnNoiseStage,
    compressor: KotelnikovCompressorStage,
    limiter: SoftKneeLimiterStage,
    telemetry: DspTelemetry,
    scratch_48k: Vec<f32>,
    noise_threshold_dbfs: f32,
    in_syllable_peak_db: f32,
    out_syllable_peak_db: f32,
    syllable_active: bool,
    syllable_hold_samples: usize,
}

impl DspPipeline {
    /// Pre-allocate all DSP stages, resamplers, and scratch buffers.
    pub fn new(input_sample_rate: u32, output_sample_rate: u32, config: DspConfig) -> Self {
        Self {
            input_resampler: WindowedSincResampler::new(input_sample_rate, INTERNAL_SAMPLE_RATE),
            output_resampler: WindowedSincResampler::new(INTERNAL_SAMPLE_RATE, output_sample_rate),
            gain: InputGainStage::new(INTERNAL_SAMPLE_RATE, config.input_gain),
            expander: BertomExpanderStage::new(INTERNAL_SAMPLE_RATE, config.expander),
            denoise: RnNoiseStage::new(config.denoise),
            compressor: KotelnikovCompressorStage::new(INTERNAL_SAMPLE_RATE, config.compressor),
            limiter: SoftKneeLimiterStage::new(config.limiter),
            telemetry: DspTelemetry::new(),
            scratch_48k: vec![0.0; SCRATCH_CAP],
            noise_threshold_dbfs: config.expander.threshold_dbfs,
            in_syllable_peak_db: -120.0,
            out_syllable_peak_db: -120.0,
            syllable_active: false,
            syllable_hold_samples: 0,
        }
    }

    /// Update all 5 stage configurations with zero heap allocations.
    pub fn set_config(&mut self, config: DspConfig) {
        self.gain.set_config(config.input_gain);
        self.expander.set_config(config.expander);
        self.denoise.set_config(config.denoise);
        self.compressor.set_config(config.compressor);
        self.limiter.set_config(config.limiter);
        self.noise_threshold_dbfs = config.expander.threshold_dbfs;
    }

    /// Internal 48 kHz processing latency in samples (`480` RNNoise + `72` Stage 5 lookahead = `552`, or `72` when RNNoise is bypassed).
    pub fn latency_samples(&self) -> usize {
        self.denoise.latency_samples() + self.limiter.lookahead_samples()
    }

    /// Internal 48 kHz DSP latency in milliseconds (`11.5 ms` with RNNoise ON, `1.5 ms` when bypassed).
    pub fn latency_ms(&self) -> f32 {
        (self.latency_samples() as f32 / INTERNAL_SAMPLE_RATE as f32) * 1000.0
    }

    /// Lock-free telemetry handle.
    pub fn telemetry(&self) -> &DspTelemetry {
        &self.telemetry
    }

    /// Process a native 48 kHz block with zero heap allocations.
    pub fn process_block(&mut self, input: &[f32], output: &mut [f32]) {
        let len = input.len().min(output.len());
        output[..len].copy_from_slice(&input[..len]);
        self.process_48k_in_place(&mut output[..len]);
    }

    /// Process an external-rate block with pre-allocated input/output resampling and zero heap allocations.
    pub fn process_resampled(&mut self, input: &[f32], output: &mut [f32]) -> usize {
        let n_48k = self.input_resampler.process(input, &mut self.scratch_48k);
        let mut idx = 0;
        while idx < n_48k {
            let end = (idx + FRAME_SIZE).min(n_48k);
            let mut tmp = [0.0_f32; FRAME_SIZE];
            let chunk_len = end - idx;
            tmp[..chunk_len].copy_from_slice(&self.scratch_48k[idx..end]);
            self.process_48k_in_place(&mut tmp[..chunk_len]);
            self.scratch_48k[idx..end].copy_from_slice(&tmp[..chunk_len]);
            idx = end;
        }
        let n_out = self
            .output_resampler
            .process(&self.scratch_48k[..n_48k], output);
        let ceiling = self.limiter.ceiling_linear();
        for s in &mut output[..n_out] {
            *s = s.clamp(-ceiling, ceiling);
        }
        n_out
    }

    fn process_48k_in_place(&mut self, buffer: &mut [f32]) {
        if buffer.is_empty() {
            return;
        }

        // Stage 1: Input Gain
        self.gain.process_in_place(buffer);
        let post_gain_rms_db = self.gain.rms_dbfs();
        let post_gain_peak_db = self.gain.peak_dbfs();

        // Stage 2: Bertom 6-Band Expander
        self.expander.process_in_place(buffer);
        // Stage 3: nnnoiseless RNNoise (with energy-assisted VAD hold for singing/notes)
        self.denoise
            .process_in_place_with_energy(buffer, post_gain_rms_db, self.noise_threshold_dbfs);
        // Stage 4: Kotelnikov Dual-Release Compressor
        self.compressor.process_in_place(buffer);
        // Stage 5: -1.0 dBFS Soft-Knee Safety Limiter
        self.limiter.process_in_place(buffer);

        let out_rms_db = self.limiter.rms_dbfs();
        let out_peak_db = self.limiter.peak_dbfs();

        // Gated Speech Syllable Peak Envelope (~150 ms peak hold across active syllables, held 3.0 s after pause)
        if post_gain_peak_db > self.noise_threshold_dbfs {
            let release = (buffer.len() as f32 / (INTERNAL_SAMPLE_RATE as f32 * 0.15)).clamp(0.01, 1.0);
            if !self.syllable_active {
                self.in_syllable_peak_db = post_gain_peak_db;
                self.out_syllable_peak_db = out_peak_db;
                self.syllable_active = true;
            } else {
                self.in_syllable_peak_db = if post_gain_peak_db >= self.in_syllable_peak_db {
                    post_gain_peak_db
                } else {
                    self.in_syllable_peak_db + release * (post_gain_peak_db - self.in_syllable_peak_db)
                };
                self.out_syllable_peak_db = if out_peak_db >= self.out_syllable_peak_db {
                    out_peak_db
                } else {
                    self.out_syllable_peak_db + release * (out_peak_db - self.out_syllable_peak_db)
                };
            }
            self.syllable_hold_samples = INTERNAL_SAMPLE_RATE as usize * 3;
        } else if self.syllable_hold_samples > 0 {
            self.syllable_hold_samples = self.syllable_hold_samples.saturating_sub(buffer.len());
            if self.syllable_hold_samples == 0 {
                self.syllable_active = false;
                self.in_syllable_peak_db = -120.0;
                self.out_syllable_peak_db = -120.0;
            }
        }

        let total_gr = self.compressor.gain_reduction_db() + self.limiter.gain_reduction_db();
        self.telemetry.update(DspTelemetrySnapshot {
            post_gain_peak_dbfs: post_gain_peak_db,
            post_gain_rms_dbfs: post_gain_rms_db,
            post_gain_syllable_dbfs: self.in_syllable_peak_db,
            output_peak_dbfs: out_peak_db,
            output_rms_dbfs: out_rms_db,
            output_syllable_dbfs: self.out_syllable_peak_db,
            total_gain_reduction_db: total_gr,
        });
    }
}
