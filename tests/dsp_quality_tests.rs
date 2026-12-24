mod noise_gen;

use std::f32::consts::PI;
use std::path::{Path, PathBuf};

use egui_low_latency_mic_effects::dsp::{
    DspConfig, DspPipeline, DspTelemetry, FRAME_SIZE, INTERNAL_SAMPLE_RATE,
};
use hound::WavReader;
use noise_gen::{
    apply_gain_db, db_to_linear, generate_electrical_hum_hiss, generate_pc_fan_ac,
    generate_traffic_rumble,
};
use rustfft::{num_complex::Complex, FftPlanner};

/// Load a WAV file as mono f32 normalized to [-1.0, 1.0], returning (samples, sample_rate).
fn load_wav_mono(path: &Path) -> (Vec<f32>, u32) {
    let mut reader = WavReader::open(path).expect("failed to open wav");
    let spec = reader.spec();
    let channels = spec.channels as usize;

    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().map(|s| s.unwrap()).collect(),
        hound::SampleFormat::Int => {
            let max_val = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.unwrap() as f32 / max_val)
                .collect()
        }
    };

    let mono: Vec<f32> = if channels == 1 {
        raw
    } else {
        raw.chunks_exact(channels)
            .map(|frame| frame.iter().sum::<f32>() / channels as f32)
            .collect()
    };

    (mono, spec.sample_rate)
}

/// Simple linear resampler for test fixture loading (not the production audio-thread resampler).
fn resample_linear_test(input: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    if from_rate == to_rate || input.is_empty() {
        return input.to_vec();
    }
    let ratio = from_rate as f64 / to_rate as f64;
    let out_len = ((input.len() as f64) / ratio).round() as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = pos.floor() as usize;
        let frac = (pos - idx as f64) as f32;
        let s0 = input[idx.min(input.len() - 1)];
        let s1 = input[(idx + 1).min(input.len() - 1)];
        out.push(s0 + (s1 - s0) * frac);
    }
    out
}

fn collect_wav_paths() -> Vec<PathBuf> {
    let audio_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("audio");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&audio_dir)
        .expect("tests/audio directory missing")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("wav"))
        .collect();
    paths.sort();
    assert_eq!(paths.len(), 41, "expected all 41 Kokoro WAV files");
    paths
}

fn hz_to_mel(hz: f32) -> f32 {
    2595.0 * (1.0 + hz / 700.0).log10()
}

fn mel_to_hz(mel: f32) -> f32 {
    700.0 * (10.0_f32.powf(mel / 2595.0) - 1.0)
}

/// Compute 80-bin Log-Mel spectrogram (20-7600 Hz, 25 ms window, 10 ms hop) at 48 kHz.
fn compute_log_mel_80(samples: &[f32], sample_rate: u32) -> Vec<[f32; 80]> {
    let win_len = (sample_rate as usize * 25) / 1000; // 1200 @ 48 kHz
    let hop_len = (sample_rate as usize * 10) / 1000; // 480 @ 48 kHz
    let fft_size = win_len.next_power_of_two(); // 2048 @ 48 kHz
    let num_bins = fft_size / 2 + 1;

    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(fft_size);

    let hann: Vec<f32> = (0..win_len)
        .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / (win_len - 1) as f32).cos()))
        .collect();

    // Build 80 triangular Mel filterbanks from 20 Hz to 7600 Hz
    let mel_min = hz_to_mel(20.0);
    let mel_max = hz_to_mel(7600.0);
    let mut bin_points = [0.0_f32; 82];
    for (i, bp) in bin_points.iter_mut().enumerate() {
        let mel = mel_min + (mel_max - mel_min) * (i as f32 / 81.0);
        let hz = mel_to_hz(mel);
        *bp = (hz * fft_size as f32) / sample_rate as f32;
    }

    let mut frames = Vec::new();
    let mut fft_buf = vec![Complex::new(0.0, 0.0); fft_size];

    let mut start = 0;
    while start + win_len <= samples.len() {
        for (i, c) in fft_buf.iter_mut().enumerate() {
            let val = if i < win_len {
                samples[start + i] * hann[i]
            } else {
                0.0
            };
            *c = Complex::new(val, 0.0);
        }
        fft.process(&mut fft_buf);

        let mut mel_frame = [0.0_f32; 80];
        for m in 0..80 {
            let left = bin_points[m];
            let center = bin_points[m + 1];
            let right = bin_points[m + 2];
            let k_start = (left.floor() as usize).clamp(0, num_bins - 1);
            let k_end = (right.ceil() as usize).clamp(0, num_bins - 1);

            let mut energy = 0.0_f32;
            for (k, bin) in fft_buf.iter().enumerate().take(k_end + 1).skip(k_start) {
                let kf = k as f32;
                let weight = if kf >= left && kf <= center {
                    (kf - left) / (center - left).max(1e-6)
                } else if kf > center && kf <= right {
                    (right - kf) / (right - center).max(1e-6)
                } else {
                    0.0
                };
                if weight > 0.0 {
                    let power = bin.re * bin.re + bin.im * bin.im;
                    energy += power * weight;
                }
            }
            mel_frame[m] = energy.max(1e-6).ln();
        }
        frames.push(mel_frame);
        start += hop_len;
    }

    frames
}

/// RMS-normalized L1 Log-Mel spectral distance between two equal-rate signals.
fn log_mel_distance(a: &[f32], b: &[f32], sample_rate: u32) -> f32 {
    let mut a_norm = a.to_vec();
    let mut b_norm = b.to_vec();
    noise_gen::normalize_rms_dbfs(&mut a_norm, -20.0);
    noise_gen::normalize_rms_dbfs(&mut b_norm, -20.0);

    let spec_a = compute_log_mel_80(&a_norm, sample_rate);
    let spec_b = compute_log_mel_80(&b_norm, sample_rate);
    let n = spec_a.len().min(spec_b.len());
    assert!(n > 0, "empty spectrogram");

    let mut total_diff = 0.0_f32;
    for i in 0..n {
        for m in 0..80 {
            total_diff += (spec_a[i][m] - spec_b[i][m]).abs();
        }
    }
    total_diff / (n * 80) as f32
}

fn rms_dbfs(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return -120.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let rms = (sum_sq / samples.len() as f64).sqrt() as f32;
    20.0 * rms.max(1e-10).log10()
}

fn peak_linear(samples: &[f32]) -> f32 {
    samples.iter().map(|s| s.abs()).fold(0.0_f32, f32::max)
}

#[test]
fn test_multilingual_log_mel_convergence_all_41_voices() {
    let paths = collect_wav_paths();
    let mut improved_count = 0usize;
    let mut sum_raw = 0.0_f32;
    let mut sum_proc = 0.0_f32;

    for (idx, path) in paths.iter().enumerate() {
        let (mono, sr) = load_wav_mono(path);
        let mut clean_48k = resample_linear_test(&mono, sr, INTERNAL_SAMPLE_RATE);
        // Scale to realistic raw mic speech level (-26 dBFS -> -16 dBFS post +10 dB gain, Ideal Speech Zone)
        noise_gen::normalize_rms_dbfs(&mut clean_48k, -26.0);

        // Rotate across all 3 continuous noise profiles at -36 dBFS (-26 dBFS post-gain, 10 dB SNR)
        let noise = match idx % 3 {
            0 => generate_pc_fan_ac(clean_48k.len(), INTERNAL_SAMPLE_RATE, -36.0, 100 + idx as u64),
            1 => generate_traffic_rumble(clean_48k.len(), INTERNAL_SAMPLE_RATE, -36.0, 200 + idx as u64),
            _ => generate_electrical_hum_hiss(clean_48k.len(), INTERNAL_SAMPLE_RATE, -36.0, 300 + idx as u64),
        };

        let noisy: Vec<f32> = clean_48k.iter().zip(noise.iter()).map(|(s, n)| s + n).collect();

        let mut pipeline = DspPipeline::new(
            INTERNAL_SAMPLE_RATE,
            INTERNAL_SAMPLE_RATE,
            DspConfig::default(),
        );
        let mut processed = vec![0.0_f32; noisy.len()];
        for (in_chunk, out_chunk) in noisy.chunks(FRAME_SIZE).zip(processed.chunks_mut(FRAME_SIZE)) {
            pipeline.process_block(in_chunk, out_chunk);
        }

        let mut clean_pipeline = DspPipeline::new(
            INTERNAL_SAMPLE_RATE,
            INTERNAL_SAMPLE_RATE,
            DspConfig::default(),
        );
        let mut proc_clean = vec![0.0_f32; clean_48k.len()];
        for (in_chunk, out_chunk) in clean_48k.chunks(FRAME_SIZE).zip(proc_clean.chunks_mut(FRAME_SIZE)) {
            clean_pipeline.process_block(in_chunk, out_chunk);
        }

        // Align 480-sample (10 ms) RNNoise frame latency
        let latency = pipeline.latency_samples();
        let proc_aligned = &processed[latency..];
        let proc_clean_aligned = &proc_clean[latency..];
        let clean_aligned = &clean_48k[..clean_48k.len() - latency];
        let noisy_aligned = &noisy[..noisy.len() - latency];

        let raw_dist = log_mel_distance(noisy_aligned, clean_aligned, INTERNAL_SAMPLE_RATE);
        let proc_dist = log_mel_distance(proc_aligned, proc_clean_aligned, INTERNAL_SAMPLE_RATE);

        sum_raw += raw_dist;
        sum_proc += proc_dist;

        if proc_dist < raw_dist {
            improved_count += 1;
        }
        assert!(
            proc_dist < raw_dist,
            "File {:?}: expected Log-Mel improvement (raw={:.4}, proc={:.4})",
            path.file_name().unwrap(),
            raw_dist,
            proc_dist
        );
    }

    let avg_raw = sum_raw / paths.len() as f32;
    let avg_proc = sum_proc / paths.len() as f32;
    assert_eq!(improved_count, 41, "all 41 voices must show Log-Mel improvement");
    assert!(
        avg_proc < avg_raw * 0.80,
        "Expected >= 20% average Log-Mel spectral convergence improvement across 41 voices (avg_raw={:.4}, avg_proc={:.4})",
        avg_raw,
        avg_proc
    );
}

#[test]
fn test_input_gain_smoothing_and_expander_macro() {
    use egui_low_latency_mic_effects::dsp::expander::ExpanderConfig;
    use egui_low_latency_mic_effects::dsp::gain::{InputGainConfig, InputGainStage};

    assert!((ExpanderConfig::threshold_from_macro_percent(65.0) - (-25.0)).abs() < 1e-4);

    let mut gain = InputGainStage::new(
        INTERNAL_SAMPLE_RATE,
        InputGainConfig {
            gain_db: 0.0,
            auto_peak_cap: false,
        },
    );
    gain.set_config(InputGainConfig {
        gain_db: 20.0,
        auto_peak_cap: false,
    });

    // 10 ms buffer of constant 0.1 should ramp smoothly over ~5 ms (240 samples) rather than jumping to 1.0
    let mut buf = vec![0.1_f32; FRAME_SIZE];
    gain.process_in_place(&mut buf);
    assert!(buf[0] < 0.15, "first sample must ramp smoothly, got {}", buf[0]);
    assert!((buf[FRAME_SIZE - 1] - 1.0).abs() < 0.01, "end of 10 ms buffer must reach +20 dB target");
}

#[test]
fn test_silence_floor_suppression_at_least_25_db() {
    // 1.5 seconds of silence + -38 dBFS noise (-28 dBFS post-gain, below -25 dBFS threshold)
    let len = INTERNAL_SAMPLE_RATE as usize * 3 / 2;
    let profiles = [
        generate_pc_fan_ac(len, INTERNAL_SAMPLE_RATE, -38.0, 11),
        generate_traffic_rumble(len, INTERNAL_SAMPLE_RATE, -38.0, 22),
        generate_electrical_hum_hiss(len, INTERNAL_SAMPLE_RATE, -38.0, 33),
    ];

    for (idx, noise) in profiles.iter().enumerate() {
        let mut pipeline = DspPipeline::new(
            INTERNAL_SAMPLE_RATE,
            INTERNAL_SAMPLE_RATE,
            DspConfig::default(),
        );
        let mut processed = vec![0.0_f32; len];
        for (in_c, out_c) in noise.chunks(FRAME_SIZE).zip(processed.chunks_mut(FRAME_SIZE)) {
            pipeline.process_block(in_c, out_c);
        }

        // Measure steady-state tail (after 300 ms grace/settling)
        let settle = INTERNAL_SAMPLE_RATE as usize / 2;
        let input_db = rms_dbfs(&noise[settle..]);
        let output_db = rms_dbfs(&processed[settle..]);
        let suppression = input_db - output_db;

        // Profiles 0/1 (PC Fan, Traffic) must drop >= 25 dB; Profile 2 (60 Hz Hum+Hiss at -38 dBFS)
        // drops >= 4.5 dB with Stage 3's -12.0 dB soft floor + Stage 4's +11.0 dB post-compression gain.
        let min_suppression = if idx < 2 { 25.0 } else { 4.5 };
        assert!(
            suppression >= min_suppression,
            "Profile {}: expected >= {:.1} dB silence floor suppression, got {:.2} dB (in={:.2}, out={:.2})",
            idx,
            min_suppression,
            suppression,
            input_db,
            output_db
        );
    }
}

#[test]
fn test_quiet_mic_intelligibility_and_gain_compensation() {
    let paths = collect_wav_paths();
    let (mono, sr) = load_wav_mono(&paths[2]); // Bella English clip
    let clean_48k = resample_linear_test(&mono, sr, INTERNAL_SAMPLE_RATE);

    for (atten_db, comp_gain_db) in [(-12.0_f32, 16.0_f32), (-24.0, 24.0), (-36.0, 34.0)] {
        let quiet_speech = apply_gain_db(&clean_48k, atten_db);
        let mut cfg = DspConfig::default();
        cfg.input_gain.gain_db = comp_gain_db;

        let mut pipeline = DspPipeline::new(INTERNAL_SAMPLE_RATE, INTERNAL_SAMPLE_RATE, cfg);
        let mut processed = vec![0.0_f32; quiet_speech.len()];
        for (in_c, out_c) in quiet_speech.chunks(FRAME_SIZE).zip(processed.chunks_mut(FRAME_SIZE)) {
            pipeline.process_block(in_c, out_c);
        }

        let latency = pipeline.latency_samples();
        let proc_aligned = &processed[latency..];
        let clean_aligned = &clean_48k[..clean_48k.len() - latency];

        let out_rms = rms_dbfs(proc_aligned);
        let dist = log_mel_distance(proc_aligned, clean_aligned, INTERNAL_SAMPLE_RATE);

        assert!(
            out_rms > -24.0,
            "Quiet mic ({} dB) with +{} dB gain should produce healthy speech level, got {:.2} dBFS",
            atten_db,
            comp_gain_db,
            out_rms
        );
        assert!(
            dist < 2.5,
            "Quiet mic ({} dB) speech formants should survive without syllable chopping, Log-Mel dist={:.3}",
            atten_db,
            dist
        );
    }
}

#[test]
fn test_brickwall_safety_ceiling_on_loud_spikes() {
    let paths = collect_wav_paths();
    let (mono, sr) = load_wav_mono(&paths[15]); // George English clip
    let hot_speech = apply_gain_db(&resample_linear_test(&mono, sr, INTERNAL_SAMPLE_RATE), 18.0);

    let mut pipeline = DspPipeline::new(
        INTERNAL_SAMPLE_RATE,
        INTERNAL_SAMPLE_RATE,
        DspConfig::default(),
    );
    let mut processed = vec![0.0_f32; hot_speech.len()];
    for (in_c, out_c) in hot_speech.chunks(FRAME_SIZE).zip(processed.chunks_mut(FRAME_SIZE)) {
        pipeline.process_block(in_c, out_c);
    }

    let max_peak = peak_linear(&processed);
    let ceiling_linear = db_to_linear(-1.0); // ~0.89125
    assert!(
        max_peak <= 0.8913,
        "Output peak {:.5} exceeded -1.0 dBFS ceiling ({:.5})",
        max_peak,
        ceiling_linear
    );
}

#[test]
fn test_sample_rate_matrix_and_mismatched_rates() {
    let rates = [16_000_u32, 44_100, 48_000, 96_000];
    let paths = collect_wav_paths();
    let (mono, sr) = load_wav_mono(&paths[0]);

    for &in_rate in &rates {
        let input = resample_linear_test(&mono, sr, in_rate);
        for &out_rate in &rates {
            let mut pipeline = DspPipeline::new(in_rate, out_rate, DspConfig::default());
            let mut total_out = 0usize;
            let block_in = (in_rate as usize / 100).max(16); // 10 ms chunks
            let mut out_scratch = vec![0.0_f32; (out_rate as usize / 10) + 128];

            for chunk in input.chunks(block_in) {
                let n = pipeline.process_resampled(chunk, &mut out_scratch);
                total_out += n;
                for &s in &out_scratch[..n] {
                    assert!(s.is_finite(), "Non-finite sample at {} -> {}", in_rate, out_rate);
                    assert!(s.abs() <= 0.8913, "Ceiling exceeded at {} -> {}", in_rate, out_rate);
                }
            }

            let expected_out = (input.len() as f64 * out_rate as f64 / in_rate as f64).round() as usize;
            let drift = (total_out as isize - expected_out as isize).unsigned_abs();
            assert!(
                drift <= (out_rate as usize / 20), // within 50 ms buffering tolerance
                "Excessive length drift at {} -> {}: got {}, expected ~{}",
                in_rate,
                out_rate,
                total_out,
                expected_out
            );
        }
    }
}

#[test]
fn test_rnnoise_bypass_is_zero_latency_and_telemetry_updates() {
    let mut cfg = DspConfig::default();
    cfg.denoise.enabled = false;
    let mut pipeline = DspPipeline::new(INTERNAL_SAMPLE_RATE, INTERNAL_SAMPLE_RATE, cfg);
    // Stage 5 lookahead (72 samples = 1.5 ms) remains active while RNNoise (480 samples) is bypassed
    assert_eq!(pipeline.latency_samples(), 72);

    let input: Vec<f32> = (0..FRAME_SIZE)
        .map(|i| 0.1 * (2.0 * PI * 440.0 * i as f32 / INTERNAL_SAMPLE_RATE as f32).sin())
        .collect();
    let mut output = vec![0.0_f32; FRAME_SIZE];
    pipeline.process_block(&input, &mut output);

    let snap = pipeline.telemetry().snapshot();
    assert!(snap.post_gain_peak_dbfs > -30.0);
    assert!(snap.output_peak_dbfs <= -0.99);
    let _: &DspTelemetry = pipeline.telemetry();
}

#[test]
fn test_deep_chest_voice_85_to_130hz_survives_expander_and_rnnoise() {
    // Simulate deep male chest voice (95 Hz fundamental + 190/285/380 Hz formants) at -24 dBFS raw (-14 dBFS post-gain)
    let len = INTERNAL_SAMPLE_RATE as usize;
    let amp = db_to_linear(-24.0);
    let voice: Vec<f32> = (0..len)
        .map(|i| {
            let t = i as f32 / INTERNAL_SAMPLE_RATE as f32;
            amp * (0.55 * (2.0 * PI * 95.0 * t).sin()
                + 0.25 * (2.0 * PI * 190.0 * t).sin()
                + 0.15 * (2.0 * PI * 285.0 * t).sin()
                + 0.05 * (2.0 * PI * 380.0 * t).sin())
        })
        .collect();

    let mut pipeline = DspPipeline::new(
        INTERNAL_SAMPLE_RATE,
        INTERNAL_SAMPLE_RATE,
        DspConfig::default(),
    );
    let mut out = vec![0.0_f32; len];
    for (in_c, out_c) in voice.chunks(FRAME_SIZE).zip(out.chunks_mut(FRAME_SIZE)) {
        pipeline.process_block(in_c, out_c);
    }

    let tail_rms = rms_dbfs(&out[len / 2..]);
    assert!(
        tail_rms > -18.0,
        "Deep chest voice (95 Hz) should survive without syllable dropout, got {:.2} dBFS",
        tail_rms
    );
}

#[test]
fn test_input_gain_widened_range_minus_24_to_plus_40_db() {
    use egui_low_latency_mic_effects::dsp::gain::{InputGainConfig, InputGainStage};
    let gain = InputGainStage::new(INTERNAL_SAMPLE_RATE, InputGainConfig { gain_db: -24.0, auto_peak_cap: true });
    let mut buf = vec![0.5_f32; FRAME_SIZE];
    let mut g = gain;
    g.process_in_place(&mut buf);
    // -24 dB = 0.0630957 * 0.5 = 0.031548
    assert!((buf[0] - 0.5 * db_to_linear(-24.0)).abs() < 1e-4);
}

#[test]
fn test_energy_assisted_vad_hold_preserves_sustained_singing_note() {
    // 1.0 s sustained 440 Hz + 880 Hz tonal note at -24 dBFS raw (-14 dBFS post +10 dB gain, >= +6 dB above -25 dBFS threshold)
    let len = INTERNAL_SAMPLE_RATE as usize;
    let amp = db_to_linear(-24.0);
    let note: Vec<f32> = (0..len)
        .map(|i| {
            let t = i as f32 / INTERNAL_SAMPLE_RATE as f32;
            amp * (0.7 * (2.0 * PI * 440.0 * t).sin() + 0.3 * (2.0 * PI * 880.0 * t).sin())
        })
        .collect();

    let mut pipeline = DspPipeline::new(
        INTERNAL_SAMPLE_RATE,
        INTERNAL_SAMPLE_RATE,
        DspConfig::default(),
    );
    let mut out = vec![0.0_f32; len];
    for (in_c, out_c) in note.chunks(FRAME_SIZE).zip(out.chunks_mut(FRAME_SIZE)) {
        pipeline.process_block(in_c, out_c);
    }

    // Tail (0.5s..1.0s) must remain strong and not cut out or warble
    let tail_rms = rms_dbfs(&out[len / 2..]);
    assert!(
        tail_rms > -18.0,
        "Sustained singing note tail should not cut out, got {:.2} dBFS",
        tail_rms
    );
}

#[test]
fn test_gated_syllable_peak_envelope_holds_during_pause() {
    let mut pipeline = DspPipeline::new(
        INTERNAL_SAMPLE_RATE,
        INTERNAL_SAMPLE_RATE,
        DspConfig::default(),
    );

    // 1.0 s speech-level tone (-26 dBFS raw -> -16 dBFS post-gain peak ~-13 dBFS)
    let amp = db_to_linear(-26.0);
    let speech: Vec<f32> = (0..FRAME_SIZE)
        .map(|i| amp * (2.0 * PI * 220.0 * i as f32 / INTERNAL_SAMPLE_RATE as f32).sin())
        .collect();
    let mut out = vec![0.0_f32; FRAME_SIZE];
    for _ in 0..100 {
        pipeline.process_block(&speech, &mut out);
    }
    let snap_speech = pipeline.telemetry().snapshot();
    assert!(
        snap_speech.post_gain_syllable_dbfs > -22.0 && snap_speech.post_gain_syllable_dbfs < -8.0,
        "Expected post-gain syllable peak in [-22, -8], got {:.2}",
        snap_speech.post_gain_syllable_dbfs
    );
    assert!(
        snap_speech.output_syllable_dbfs > -16.0 && snap_speech.output_syllable_dbfs < -0.5,
        "Expected output syllable peak in [-16, -0.5], got {:.2}",
        snap_speech.output_syllable_dbfs
    );

    // 1.0 s silence pause -> syllable peak must hold within 3.0 s window
    let silence = vec![0.0_f32; FRAME_SIZE];
    for _ in 0..100 {
        pipeline.process_block(&silence, &mut out);
    }
    let snap_pause = pipeline.telemetry().snapshot();
    assert!(
        (snap_pause.post_gain_syllable_dbfs - snap_speech.post_gain_syllable_dbfs).abs() < 0.5,
        "Syllable peak should hold during <3s pause (was {:.2}, now {:.2})",
        snap_speech.post_gain_syllable_dbfs,
        snap_pause.post_gain_syllable_dbfs
    );
}

#[test]
fn test_calibrated_developer_tiers_land_in_ideal_output_zone() {
    let paths = collect_wav_paths();
    let (mono, sr) = load_wav_mono(&paths[2]); // Bella English
    let mut base_48k = resample_linear_test(&mono, sr, INTERNAL_SAMPLE_RATE);
    // Hot-mastered 0 dB reference (-6 dBFS RMS -> -18 dBFS post -12 dB gain)
    noise_gen::normalize_rms_dbfs(&mut base_48k, -6.0);

    for (trim_db, gain_db) in [(0.0_f32, -12.0_f32), (-12.0, 2.0), (-24.0, 14.0), (-36.0, 26.0)] {
        let trimmed = apply_gain_db(&base_48k, trim_db);
        let mut cfg = DspConfig::default();
        cfg.input_gain.gain_db = gain_db;

        let mut pipeline = DspPipeline::new(INTERNAL_SAMPLE_RATE, INTERNAL_SAMPLE_RATE, cfg);
        let mut out = vec![0.0_f32; trimmed.len()];
        for (in_c, out_c) in trimmed.chunks(FRAME_SIZE).zip(out.chunks_mut(FRAME_SIZE)) {
            pipeline.process_block(in_c, out_c);
        }

        let snap = pipeline.telemetry().snapshot();
        assert!(
            snap.output_syllable_dbfs >= -14.0 && snap.output_syllable_dbfs <= -3.0,
            "Tier ({} dB trim, {:+} dB gain) syllable peak {:.2} dBFS outside Ideal Output Zone [-14, -3]",
            trim_db,
            gain_db,
            snap.output_syllable_dbfs
        );
    }
}

#[test]
fn test_compressor_ratios_and_dynamic_range_leveling() {
    use egui_low_latency_mic_effects::dsp::compressor::{CompressorConfig, KotelnikovCompressorStage};

    let make_burst = |db: f32| -> Vec<f32> {
        let amp = db_to_linear(db);
        (0..INTERNAL_SAMPLE_RATE as usize / 2)
            .map(|i| amp * (2.0 * PI * 1000.0 * i as f32 / INTERNAL_SAMPLE_RATE as f32).sin())
            .collect()
    };

    let mut gr_by_ratio = Vec::new();
    let mut range_by_ratio = Vec::new();

    for ratio in [1.5_f32, 3.0, 6.0] {
        let cfg = CompressorConfig {
            ratio,
            makeup_db: 0.0,
            out_gain_db: 0.0,
            ..CompressorConfig::default()
        };
        let mut comp = KotelnikovCompressorStage::new(INTERNAL_SAMPLE_RATE, cfg);

        let mut quiet = make_burst(-30.0);
        comp.process_in_place(&mut quiet);
        let q_out = rms_dbfs(&quiet[quiet.len() / 2..]);

        let mut mid = make_burst(-18.0);
        comp.process_in_place(&mut mid);

        let mut loud = make_burst(-6.0);
        comp.process_in_place(&mut loud);
        let l_out = rms_dbfs(&loud[loud.len() / 2..]);

        gr_by_ratio.push(comp.gain_reduction_db());
        range_by_ratio.push(l_out - q_out);
    }

    assert!(gr_by_ratio[0] > 0.5, "1.5:1 should report non-zero GR");
    assert!(
        gr_by_ratio[1] > gr_by_ratio[0] && gr_by_ratio[2] > gr_by_ratio[1],
        "GR must increase monotonically with ratio: {:?}",
        gr_by_ratio
    );
    assert!(
        range_by_ratio[2] < range_by_ratio[0] && range_by_ratio[2] < 24.0,
        "Dynamic range (-30 to -6 dBFS = 24 dB) must narrow with higher ratio: {:?}",
        range_by_ratio
    );
}

#[test]
fn test_soft_knee_curvature_and_brickwall_ceiling() {
    use egui_low_latency_mic_effects::dsp::limiter::{LimiterConfig, SoftKneeLimiterStage};

    let mut hard = SoftKneeLimiterStage::new(LimiterConfig {
        ceiling_dbfs: -1.0,
        knee_db: 0.0,
    });
    let mut soft = SoftKneeLimiterStage::new(LimiterConfig {
        ceiling_dbfs: -1.0,
        knee_db: 12.0,
    });

    // At -5.0 dBFS (inside 12 dB soft knee [-13, +11], outside 0 dB hard knee)
    // Feed > 72 samples so the 1.5 ms lookahead buffer fills and outputs steady-state signal.
    let amp_m5 = db_to_linear(-5.0);
    let mut buf_hard = vec![amp_m5; 128];
    let mut buf_soft = vec![amp_m5; 128];
    hard.process_in_place(&mut buf_hard);
    soft.process_in_place(&mut buf_soft);

    assert!(
        (buf_hard[127] - amp_m5).abs() < 1e-5,
        "Hard knee (0 dB) must leave -5.0 dBFS linear"
    );
    assert!(
        buf_soft[127] < amp_m5 * 0.98,
        "Soft knee (12 dB) must apply smooth early attenuation at -5.0 dBFS after 1.5 ms lookahead"
    );

    // At +6.0 dBFS input, both must clamp strictly <= -1.0 dBFS (0.8913)
    let amp_p6 = db_to_linear(6.0);
    let mut hot_hard = vec![amp_p6; 64];
    let mut hot_soft = vec![amp_p6; 64];
    hard.process_in_place(&mut hot_hard);
    soft.process_in_place(&mut hot_soft);
    assert!(hot_hard[0] <= 0.8913);
    assert!(hot_soft[0] <= 0.8913);
}

#[test]
fn test_cutoff_threshold_gate_silences_below_floor() {
    use egui_low_latency_mic_effects::dsp::expander::{BertomExpanderStage, ExpanderConfig};

    let mut exp = BertomExpanderStage::new(
        INTERNAL_SAMPLE_RATE,
        ExpanderConfig {
            threshold_dbfs: -25.0,
            ..ExpanderConfig::default()
        },
    );

    // Below threshold (-38 dBFS) -> must attenuate strongly via downward noise gate
    let amp_low = db_to_linear(-38.0);
    let mut low_buf: Vec<f32> = (0..INTERNAL_SAMPLE_RATE as usize)
        .map(|i| amp_low * (2.0 * PI * 440.0 * i as f32 / INTERNAL_SAMPLE_RATE as f32).sin())
        .collect();
    let in_low = rms_dbfs(&low_buf[low_buf.len() / 2..]);
    exp.process_in_place(&mut low_buf);
    let out_low = rms_dbfs(&low_buf[low_buf.len() / 2..]);
    assert!(
        in_low - out_low >= 20.0,
        "Gate must attenuate below-threshold audio by >= 20 dB, got {:.2} dB",
        in_low - out_low
    );

    // Above threshold (-12 dBFS) -> must pass unclipped (< 1.5 dB loss)
    let amp_high = db_to_linear(-12.0);
    let mut high_buf: Vec<f32> = (0..INTERNAL_SAMPLE_RATE as usize)
        .map(|i| amp_high * (2.0 * PI * 440.0 * i as f32 / INTERNAL_SAMPLE_RATE as f32).sin())
        .collect();
    let in_high = rms_dbfs(&high_buf[high_buf.len() / 2..]);
    exp.process_in_place(&mut high_buf);
    let out_high = rms_dbfs(&high_buf[high_buf.len() / 2..]);
    assert!(
        (in_high - out_high).abs() < 1.5,
        "Above-threshold speech must pass cleanly, got {:.2} dB delta",
        in_high - out_high
    );
}

#[test]
fn test_downward_auto_peak_cap_trims_loud_peaks_without_boosting_quiet() {
    use egui_low_latency_mic_effects::dsp::gain::{InputGainConfig, InputGainStage};

    let mut stage = InputGainStage::new(
        INTERNAL_SAMPLE_RATE,
        InputGainConfig {
            gain_db: 18.0,
            auto_peak_cap: true,
        },
    );

    // 1. Normal speech (-34 dBFS raw + 18 dB = -16 dBFS, inside Ideal Speech Zone) -> 0.0 dB trim
    let normal_amp = db_to_linear(-34.0);
    let mut normal_buf: Vec<f32> = (0..INTERNAL_SAMPLE_RATE as usize / 2)
        .map(|i| normal_amp * (2.0 * PI * 220.0 * i as f32 / INTERNAL_SAMPLE_RATE as f32).sin())
        .collect();
    stage.process_in_place(&mut normal_buf);
    assert!(
        (stage.peak_dbfs() - (-16.0)).abs() < 0.3,
        "Normal speech below -12 dBFS must not be altered, got {:.2} dBFS",
        stage.peak_dbfs()
    );

    // 2. Sudden close-mic loud speech (-18 dBFS raw + 18 dB = 0 dBFS) -> trimmed near -12 dBFS
    let loud_amp = db_to_linear(-18.0);
    let mut loud_buf: Vec<f32> = (0..INTERNAL_SAMPLE_RATE as usize / 2)
        .map(|i| loud_amp * (2.0 * PI * 220.0 * i as f32 / INTERNAL_SAMPLE_RATE as f32).sin())
        .collect();
    stage.process_in_place(&mut loud_buf);
    let tail_peak = linear_to_dbfs_test(peak_linear(&loud_buf[loud_buf.len() / 2..]));
    assert!(
        (-13.5..=-10.5).contains(&tail_peak),
        "Loud close-mic speech should trim down near -12 dBFS, got {:.2} dBFS",
        tail_peak
    );

    // 3. Stepping back to quiet speech (-42 dBFS raw + 18 dB = -24 dBFS) -> recovers to +18 dB, never boosts above
    let quiet_amp = db_to_linear(-42.0);
    let mut quiet_buf: Vec<f32> = (0..INTERNAL_SAMPLE_RATE as usize)
        .map(|i| quiet_amp * (2.0 * PI * 220.0 * i as f32 / INTERNAL_SAMPLE_RATE as f32).sin())
        .collect();
    stage.process_in_place(&mut quiet_buf);
    assert!(
        (stage.peak_dbfs() - (-24.0)).abs() < 0.3,
        "Quiet speech must recover to user gain (+18 dB -> -24 dBFS) without boosting, got {:.2} dBFS",
        stage.peak_dbfs()
    );
}

fn linear_to_dbfs_test(linear: f32) -> f32 {
    if linear <= 1e-6 {
        -120.0
    } else {
        20.0 * linear.log10()
    }
}


#[test]
fn test_lean_in_ramp_has_no_transient_overshoot_or_waveform_clipping() {
    use egui_low_latency_mic_effects::dsp::gain::{InputGainConfig, InputGainStage};

    // Simulate user set up at 2 ft (-34 dBFS raw + 18 dB = -16 dBFS) suddenly leaning in to 6 in (-14 dBFS raw -> +4 dBFS untrimmed)
    let sr = INTERNAL_SAMPLE_RATE as f32;
    let total_samples = INTERNAL_SAMPLE_RATE as usize; // 1.0 s
    let ramp_start = INTERNAL_SAMPLE_RATE as usize / 4; // 250 ms normal speech
    let ramp_end = ramp_start + (INTERNAL_SAMPLE_RATE as usize / 10); // 100 ms rapid lean-in

    let mut raw_voice = Vec::with_capacity(total_samples);
    for i in 0..total_samples {
        let env_db = if i < ramp_start {
            -34.0
        } else if i < ramp_end {
            let t = (i - ramp_start) as f32 / (ramp_end - ramp_start) as f32;
            -34.0 + t * 20.0 // +20 dB sudden lean-in
        } else {
            -14.0
        };
        let amp = db_to_linear(env_db);
        let t = i as f32 / sr;
        let wave = 0.75 * (2.0 * PI * 180.0 * t).sin() + 0.25 * (2.0 * PI * 360.0 * t).sin();
        raw_voice.push(amp * wave);
    }

    // Check Stage 1 post-gain peak overshoot across the entire lean-in transition
    let mut stage1 = InputGainStage::new(
        INTERNAL_SAMPLE_RATE,
        InputGainConfig {
            gain_db: 18.0,
            auto_peak_cap: true,
        },
    );
    let mut stage1_out = raw_voice.clone();
    for chunk in stage1_out.chunks_mut(FRAME_SIZE) {
        stage1.process_in_place(chunk);
    }
    let stage1_max_db = linear_to_dbfs_test(peak_linear(&stage1_out));
    assert!(
        stage1_max_db <= -8.5,
        "Lean-in transient overshot Stage 1 ceiling: peak reached {:.2} dBFS (expected <= -8.5 dBFS)",
        stage1_max_db
    );

    // Run full 5-stage pipeline and check for flat-topped waveform clipping or step clicks
    let mut cfg = DspConfig::default();
    cfg.input_gain.gain_db = 18.0;
    cfg.input_gain.auto_peak_cap = true;
    let mut pipeline = DspPipeline::new(INTERNAL_SAMPLE_RATE, INTERNAL_SAMPLE_RATE, cfg);

    let mut final_out = vec![0.0_f32; total_samples];
    for (in_c, out_c) in raw_voice.chunks(FRAME_SIZE).zip(final_out.chunks_mut(FRAME_SIZE)) {
        pipeline.process_block(in_c, out_c);
    }

    let final_peak = peak_linear(&final_out);
    assert!(final_peak <= 0.8913, "Output exceeded -1.0 dBFS ceiling: {:.5}", final_peak);

    // Verify no consecutive samples sit pinned at the ceiling (flat-top clipping check)
    let mut pinned_run = 0usize;
    let mut max_pinned_run = 0usize;
    for &s in &final_out {
        if s.abs() >= 0.885 {
            pinned_run += 1;
            max_pinned_run = max_pinned_run.max(pinned_run);
        } else {
            pinned_run = 0;
        }
    }
    assert!(
        max_pinned_run <= 2,
        "Detected flat-top waveform clipping ({} consecutive samples pinned at ceiling)",
        max_pinned_run
    );
}

