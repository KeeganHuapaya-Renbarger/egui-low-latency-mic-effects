//! Real-time WASAPI audio engine, lock-free ringbuf bridge, and 5-second mic check recorder.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, SampleFormat, Stream, StreamConfig};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::HeapRb;

use crate::dsp::resampler::WindowedSincResampler;
use crate::dsp::{DspConfig, DspPipeline, INTERNAL_SAMPLE_RATE};

const FIVE_SEC_SAMPLES: usize = INTERNAL_SAMPLE_RATE as usize * 5;
const RING_CAP: usize = 32_768;

/// State of the 5-second Mic Check recorder / playback engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u32)]
pub enum RecorderState {
    #[default]
    Idle = 0,
    Recording = 1,
    PlayingProcessed = 2,
    PlayingRaw = 3,
}

impl RecorderState {
    fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Recording,
            2 => Self::PlayingProcessed,
            3 => Self::PlayingRaw,
            _ => Self::Idle,
        }
    }
}

/// Live audio hardware and latency diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AudioDiagnostics {
    pub input_sample_rate: u32,
    pub output_sample_rate: u32,
    pub input_buffer_frames: u32,
    pub output_buffer_frames: u32,
    pub input_buffer_ms: f32,
    pub dsp_latency_ms: f32,
    pub output_buffer_ms: f32,
    pub xrun_count: u64,
}

impl AudioDiagnostics {
    pub fn total_latency_ms(&self) -> f32 {
        self.input_buffer_ms + self.dsp_latency_ms + self.output_buffer_ms
    }
}

/// Non-blocking snapshot of audio levels, recorder progress, and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AudioSnapshot {
    pub post_gain_peak_dbfs: f32,
    pub post_gain_rms_dbfs: f32,
    pub output_peak_dbfs: f32,
    pub output_rms_dbfs: f32,
    pub total_gain_reduction_db: f32,
    pub recorder_state: RecorderState,
    pub recorder_progress: f32,
    pub has_recording: bool,
    pub diagnostics: AudioDiagnostics,
}

/// Pluggable audio backend trait for hardware WASAPI and headless `egui_kittest` UI tests.
pub trait AudioBackend {
    fn list_input_devices(&self) -> Vec<String>;
    fn list_output_devices(&self) -> Vec<String>;
    fn select_devices(&mut self, input: Option<&str>, output: Option<&str>);
    fn update_dsp_config(&mut self, config: DspConfig);
    fn set_bypass_dsp(&mut self, bypass: bool);
    fn start_recording_5s(&mut self);
    fn stop_recorder(&mut self);
    fn play_recorded_processed(&mut self);
    fn play_recorded_raw(&mut self);
    fn play_developer_buffer(&mut self, samples_48k: Vec<f32>, processed: bool);
    fn stop_developer_playback(&mut self);
    fn snapshot(&self) -> AudioSnapshot;
}

#[derive(Clone, Copy)]
enum ControlMsg {
    SetDsp(DspConfig),
    SetBypass(bool),
    StartRecord,
    StopRecorder,
    PlayProcessed,
    PlayRaw,
    StopDevPlay,
}

struct DevPlayMsg {
    samples_48k: Vec<f32>,
    processed: bool,
}

#[derive(Default)]
struct SharedTelemetry {
    post_gain_peak_bits: AtomicU32,
    post_gain_rms_bits: AtomicU32,
    output_peak_bits: AtomicU32,
    output_rms_bits: AtomicU32,
    total_gr_bits: AtomicU32,
    recorder_state: AtomicU32,
    recorder_progress_bits: AtomicU32,
    has_recording: AtomicBool,
    dsp_latency_bits: AtomicU32,
    xrun_count: AtomicU64,
}

impl SharedTelemetry {
    fn new() -> Self {
        let neg_inf = (-120.0_f32).to_bits();
        Self {
            post_gain_peak_bits: AtomicU32::new(neg_inf),
            post_gain_rms_bits: AtomicU32::new(neg_inf),
            output_peak_bits: AtomicU32::new(neg_inf),
            output_rms_bits: AtomicU32::new(neg_inf),
            total_gr_bits: AtomicU32::new(0.0_f32.to_bits()),
            recorder_state: AtomicU32::new(RecorderState::Idle as u32),
            recorder_progress_bits: AtomicU32::new(0.0_f32.to_bits()),
            has_recording: AtomicBool::new(false),
            dsp_latency_bits: AtomicU32::new(10.0_f32.to_bits()),
            xrun_count: AtomicU64::new(0),
        }
    }
}

/// Real-time WASAPI audio engine using `cpal` + lock-free `ringbuf` SPSC queues.
pub struct WasapiAudioEngine {
    host: cpal::Host,
    input_stream: Option<Stream>,
    output_stream: Option<Stream>,
    ctrl_prod: Option<ringbuf::HeapProd<ControlMsg>>,
    dev_prod: Option<ringbuf::HeapProd<DevPlayMsg>>,
    telemetry: Arc<SharedTelemetry>,
    diagnostics: AudioDiagnostics,
    current_config: DspConfig,
    bypass_dsp: bool,
}

impl WasapiAudioEngine {
    /// Initialize WASAPI host and start streams for optional saved device names.
    pub fn new(input_name: Option<&str>, output_name: Option<&str>, config: DspConfig) -> Self {
        let host = cpal::default_host();
        let mut engine = Self {
            host,
            input_stream: None,
            output_stream: None,
            ctrl_prod: None,
            dev_prod: None,
            telemetry: Arc::new(SharedTelemetry::new()),
            diagnostics: AudioDiagnostics::default(),
            current_config: config,
            bypass_dsp: false,
        };
        engine.select_devices(input_name, output_name);
        engine
    }

    fn find_input_device(&self, name: Option<&str>) -> Option<cpal::Device> {
        if let Some(target) = name {
            if let Ok(mut devs) = self.host.input_devices() {
                if let Some(d) = devs.find(|d| device_name(d).as_deref() == Some(target)) {
                    return Some(d);
                }
            }
        }
        self.host.default_input_device()
    }

    fn find_output_device(&self, name: Option<&str>) -> Option<cpal::Device> {
        if let Some(target) = name {
            if let Ok(mut devs) = self.host.output_devices() {
                if let Some(d) = devs.find(|d| device_name(d).as_deref() == Some(target)) {
                    return Some(d);
                }
            }
        }
        self.host.default_output_device()
    }

    fn push_ctrl(&mut self, msg: ControlMsg) {
        if let Some(prod) = &mut self.ctrl_prod {
            let _ = prod.try_push(msg);
        }
    }
}

impl Drop for WasapiAudioEngine {
    fn drop(&mut self) {
        self.input_stream.take();
        self.output_stream.take();
    }
}

impl AudioBackend for WasapiAudioEngine {
    fn list_input_devices(&self) -> Vec<String> {
        let Ok(devs) = self.host.input_devices() else {
            return Vec::new();
        };
        devs.filter_map(|d| device_name(&d)).collect()
    }

    fn list_output_devices(&self) -> Vec<String> {
        let Ok(devs) = self.host.output_devices() else {
            return Vec::new();
        };
        devs.filter_map(|d| device_name(&d)).collect()
    }

    fn select_devices(&mut self, input: Option<&str>, output: Option<&str>) {
        // Stop existing streams cleanly before re-opening
        self.input_stream.take();
        self.output_stream.take();

        let Some(in_dev) = self.find_input_device(input) else {
            return;
        };
        let Some(out_dev) = self.find_output_device(output) else {
            return;
        };

        let Ok(in_def) = in_dev.default_input_config() else {
            return;
        };
        let Ok(out_def) = out_dev.default_output_config() else {
            return;
        };

        let in_rate = in_def.sample_rate();
        let out_rate = out_def.sample_rate();
        let in_channels = in_def.channels() as usize;
        let out_channels = out_def.channels() as usize;

        let in_frames = (in_rate / 100).max(128); // ~10 ms target
        let out_frames = (out_rate / 100).max(128);

        let in_cfg = StreamConfig {
            channels: in_def.channels(),
            sample_rate: in_def.sample_rate(),
            buffer_size: BufferSize::Fixed(in_frames),
        };
        let out_cfg = StreamConfig {
            channels: out_def.channels(),
            sample_rate: out_def.sample_rate(),
            buffer_size: BufferSize::Fixed(out_frames),
        };

        self.diagnostics = AudioDiagnostics {
            input_sample_rate: in_rate,
            output_sample_rate: out_rate,
            input_buffer_frames: in_frames,
            output_buffer_frames: out_frames,
            input_buffer_ms: (in_frames as f32 / in_rate as f32) * 1000.0,
            dsp_latency_ms: if self.current_config.denoise.enabled && !self.bypass_dsp {
                10.0
            } else {
                0.0
            },
            output_buffer_ms: (out_frames as f32 / out_rate as f32) * 1000.0,
            xrun_count: 0,
        };

        let (mut audio_prod, mut audio_cons) = HeapRb::<f32>::new(RING_CAP).split();
        let (ctrl_prod, mut ctrl_cons) = HeapRb::<ControlMsg>::new(64).split();
        let (dev_prod, mut dev_cons) = HeapRb::<DevPlayMsg>::new(8).split();
        self.ctrl_prod = Some(ctrl_prod);
        self.dev_prod = Some(dev_prod);

        let telem_in = Arc::clone(&self.telemetry);
        let in_fmt = in_def.sample_format();
        let input_stream = match in_fmt {
            SampleFormat::F32 => in_dev.build_input_stream(
                in_cfg,
                move |data: &[f32], _| {
                    push_mono_f32(data, in_channels, &mut audio_prod, &telem_in);
                },
                move |_| {},
                None,
            ),
            SampleFormat::I16 => in_dev.build_input_stream(
                in_cfg,
                move |data: &[i16], _| {
                    for frame in data.chunks(in_channels.max(1)) {
                        let sum: f32 = frame.iter().map(|&s| s as f32 / 32768.0).sum();
                        if audio_prod.try_push(sum / frame.len().max(1) as f32).is_err() {
                            telem_in.xrun_count.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                    }
                },
                move |_| {},
                None,
            ),
            _ => return,
        };

        let mut dsp = DspPipeline::new(in_rate, out_rate, self.current_config);
        let mut raw_resampler = WindowedSincResampler::new(in_rate, INTERNAL_SAMPLE_RATE);
        let mut play_resampler = WindowedSincResampler::new(INTERNAL_SAMPLE_RATE, out_rate);

        // Pre-allocate all callback buffers upfront (0 heap allocations in callback)
        let mut in_scratch = vec![0.0_f32; 8192];
        let mut out_scratch = vec![0.0_f32; 8192];
        let mut rec_raw_scratch = vec![0.0_f32; 8192];
        let mut rec_proc_48k = vec![0.0_f32; FIVE_SEC_SAMPLES];
        let mut rec_raw_48k = vec![0.0_f32; FIVE_SEC_SAMPLES];
        let mut rec_len: usize = 0;
        let mut play_pos: usize = 0;
        let mut rec_state = RecorderState::Idle;
        let mut bypass_dsp = self.bypass_dsp;

        let mut dev_buf: Option<DevPlayMsg> = None;
        let mut dev_pos: usize = 0;
        let mut dev_dsp = DspPipeline::new(INTERNAL_SAMPLE_RATE, out_rate, self.current_config);
        let mut dev_play_resampler = WindowedSincResampler::new(INTERNAL_SAMPLE_RATE, out_rate);

        let telem_out = Arc::clone(&self.telemetry);
        let out_fmt = out_def.sample_format();
        let output_stream = match out_fmt {
            SampleFormat::F32 => out_dev.build_output_stream(
                out_cfg,
                move |data: &mut [f32], _| {
                    while let Some(msg) = ctrl_cons.try_pop() {
                        match msg {
                            ControlMsg::SetDsp(c) => {
                                dsp.set_config(c);
                                dev_dsp.set_config(c);
                                let ms: f32 = if c.denoise.enabled && !bypass_dsp {
                                    10.0
                                } else {
                                    0.0
                                };
                                telem_out.dsp_latency_bits.store(ms.to_bits(), Ordering::Relaxed);
                            }
                            ControlMsg::SetBypass(b) => {
                                bypass_dsp = b;
                            }
                            ControlMsg::StartRecord => {
                                rec_len = 0;
                                play_pos = 0;
                                rec_state = RecorderState::Recording;
                                telem_out.has_recording.store(false, Ordering::Relaxed);
                            }
                            ControlMsg::StopRecorder => {
                                rec_state = RecorderState::Idle;
                                play_pos = 0;
                            }
                            ControlMsg::PlayProcessed => {
                                if rec_len > 0 {
                                    play_pos = 0;
                                    rec_state = RecorderState::PlayingProcessed;
                                }
                            }
                            ControlMsg::PlayRaw => {
                                if rec_len > 0 {
                                    play_pos = 0;
                                    rec_state = RecorderState::PlayingRaw;
                                }
                            }
                            ControlMsg::StopDevPlay => {
                                dev_buf = None;
                                dev_pos = 0;
                            }
                        }
                    }

                    if let Some(new_dev) = dev_cons.try_pop() {
                        dev_buf = Some(new_dev);
                        dev_pos = 0;
                    }

                    let frames_needed = data.len() / out_channels.max(1);
                    let expected_in = ((frames_needed as f64 * in_rate as f64 / out_rate as f64)
                        .ceil() as usize)
                        .min(in_scratch.len());

                    let available = audio_cons.occupied_len();
                    let read_n = expected_in.min(available);
                    for s in in_scratch[..read_n].iter_mut() {
                        *s = audio_cons.try_pop().unwrap_or(0.0);
                    }
                    if read_n < expected_in {
                        for s in in_scratch[read_n..expected_in].iter_mut() {
                            *s = 0.0;
                        }
                    }

                    let out_cap = frames_needed.min(out_scratch.len());

                    // Developer Mode audition playback overrides live mic output
                    if let Some(ref db) = dev_buf {
                        let remaining = db.samples_48k.len().saturating_sub(dev_pos);
                        let take_48k = ((frames_needed as f64 * INTERNAL_SAMPLE_RATE as f64
                            / out_rate as f64)
                            .ceil() as usize)
                            .min(remaining)
                            .min(8192);
                        let out_n = if db.processed && !bypass_dsp {
                            dev_dsp.process_resampled(
                                &db.samples_48k[dev_pos..dev_pos + take_48k],
                                &mut out_scratch[..out_cap],
                            )
                        } else {
                            dev_play_resampler.process(
                                &db.samples_48k[dev_pos..dev_pos + take_48k],
                                &mut out_scratch[..out_cap],
                            )
                        };
                        dev_pos += take_48k;
                        write_mono_to_interleaved(data, out_channels, &out_scratch[..out_n]);
                        if dev_pos >= db.samples_48k.len() {
                            dev_buf = None;
                            dev_pos = 0;
                        }
                        return;
                    }

                    // Mic Check playback (Processed or Raw)
                    if matches!(
                        rec_state,
                        RecorderState::PlayingProcessed | RecorderState::PlayingRaw
                    ) {
                        let src = if rec_state == RecorderState::PlayingProcessed {
                            &rec_proc_48k[..rec_len]
                        } else {
                            &rec_raw_48k[..rec_len]
                        };
                        let take_48k = ((frames_needed as f64 * INTERNAL_SAMPLE_RATE as f64
                            / out_rate as f64)
                            .ceil() as usize)
                            .min(src.len().saturating_sub(play_pos));
                        let out_n = play_resampler.process(
                            &src[play_pos..play_pos + take_48k],
                            &mut out_scratch[..out_cap],
                        );
                        play_pos += take_48k;
                        write_mono_to_interleaved(data, out_channels, &out_scratch[..out_n]);

                        let prog = if rec_len > 0 {
                            play_pos as f32 / rec_len as f32
                        } else {
                            0.0
                        };
                        telem_out
                            .recorder_progress_bits
                            .store(prog.to_bits(), Ordering::Relaxed);
                        if play_pos >= rec_len {
                            rec_state = RecorderState::Idle;
                        }
                        telem_out
                            .recorder_state
                            .store(rec_state as u32, Ordering::Relaxed);
                        return;
                    }

                    // Normal live DSP processing
                    let out_n = if bypass_dsp {
                        let n = read_n.min(out_cap);
                        out_scratch[..n].copy_from_slice(&in_scratch[..n]);
                        n
                    } else {
                        dsp.process_resampled(
                            &in_scratch[..expected_in],
                            &mut out_scratch[..out_cap],
                        )
                    };

                    if rec_state == RecorderState::Recording {
                        let n48 = raw_resampler.process(
                            &in_scratch[..expected_in],
                            &mut rec_raw_scratch,
                        );
                        let space = FIVE_SEC_SAMPLES.saturating_sub(rec_len);
                        let copy_n = n48.min(space);
                        if copy_n > 0 {
                            rec_raw_48k[rec_len..rec_len + copy_n]
                                .copy_from_slice(&rec_raw_scratch[..copy_n]);
                            // Store processed audio in rec_proc_48k (using out_scratch scaled/copied)
                            let p_copy = copy_n.min(out_n);
                            rec_proc_48k[rec_len..rec_len + p_copy]
                                .copy_from_slice(&out_scratch[..p_copy]);
                            if p_copy < copy_n {
                                rec_proc_48k[rec_len + p_copy..rec_len + copy_n].fill(0.0);
                            }
                            rec_len += copy_n;
                        }
                        let prog = rec_len as f32 / FIVE_SEC_SAMPLES as f32;
                        telem_out
                            .recorder_progress_bits
                            .store(prog.to_bits(), Ordering::Relaxed);
                        if rec_len >= FIVE_SEC_SAMPLES {
                            rec_state = RecorderState::Idle;
                            telem_out.has_recording.store(true, Ordering::Relaxed);
                        }
                    }

                    telem_out
                        .recorder_state
                        .store(rec_state as u32, Ordering::Relaxed);

                    let snap = dsp.telemetry().snapshot();
                    telem_out
                        .post_gain_peak_bits
                        .store(snap.post_gain_peak_dbfs.to_bits(), Ordering::Relaxed);
                    telem_out
                        .post_gain_rms_bits
                        .store(snap.post_gain_rms_dbfs.to_bits(), Ordering::Relaxed);
                    telem_out
                        .output_peak_bits
                        .store(snap.output_peak_dbfs.to_bits(), Ordering::Relaxed);
                    telem_out
                        .output_rms_bits
                        .store(snap.output_rms_dbfs.to_bits(), Ordering::Relaxed);
                    telem_out
                        .total_gr_bits
                        .store(snap.total_gain_reduction_db.to_bits(), Ordering::Relaxed);

                    write_mono_to_interleaved(data, out_channels, &out_scratch[..out_n]);
                },
                move |_| {},
                None,
            ),
            _ => return,
        };

        if let (Ok(in_s), Ok(out_s)) = (input_stream, output_stream) {
            let _ = in_s.play();
            let _ = out_s.play();
            self.input_stream = Some(in_s);
            self.output_stream = Some(out_s);
        }
    }

    fn update_dsp_config(&mut self, config: DspConfig) {
        self.current_config = config;
        self.diagnostics.dsp_latency_ms = if config.denoise.enabled && !self.bypass_dsp {
            10.0
        } else {
            0.0
        };
        self.push_ctrl(ControlMsg::SetDsp(config));
    }

    fn set_bypass_dsp(&mut self, bypass: bool) {
        self.bypass_dsp = bypass;
        self.diagnostics.dsp_latency_ms =
            if self.current_config.denoise.enabled && !self.bypass_dsp {
                10.0
            } else {
                0.0
            };
        self.push_ctrl(ControlMsg::SetBypass(bypass));
    }

    fn start_recording_5s(&mut self) {
        self.push_ctrl(ControlMsg::StartRecord);
    }

    fn stop_recorder(&mut self) {
        self.push_ctrl(ControlMsg::StopRecorder);
    }

    fn play_recorded_processed(&mut self) {
        self.push_ctrl(ControlMsg::PlayProcessed);
    }

    fn play_recorded_raw(&mut self) {
        self.push_ctrl(ControlMsg::PlayRaw);
    }

    fn play_developer_buffer(&mut self, samples_48k: Vec<f32>, processed: bool) {
        if let Some(prod) = &mut self.dev_prod {
            let _ = prod.try_push(DevPlayMsg {
                samples_48k,
                processed,
            });
        }
    }

    fn stop_developer_playback(&mut self) {
        self.push_ctrl(ControlMsg::StopDevPlay);
    }

    fn snapshot(&self) -> AudioSnapshot {
        let mut diag = self.diagnostics;
        diag.xrun_count = self.telemetry.xrun_count.load(Ordering::Relaxed);
        AudioSnapshot {
            post_gain_peak_dbfs: f32::from_bits(
                self.telemetry.post_gain_peak_bits.load(Ordering::Relaxed),
            ),
            post_gain_rms_dbfs: f32::from_bits(
                self.telemetry.post_gain_rms_bits.load(Ordering::Relaxed),
            ),
            output_peak_dbfs: f32::from_bits(
                self.telemetry.output_peak_bits.load(Ordering::Relaxed),
            ),
            output_rms_dbfs: f32::from_bits(
                self.telemetry.output_rms_bits.load(Ordering::Relaxed),
            ),
            total_gain_reduction_db: f32::from_bits(
                self.telemetry.total_gr_bits.load(Ordering::Relaxed),
            ),
            recorder_state: RecorderState::from_u32(
                self.telemetry.recorder_state.load(Ordering::Relaxed),
            ),
            recorder_progress: f32::from_bits(
                self.telemetry.recorder_progress_bits.load(Ordering::Relaxed),
            ),
            has_recording: self.telemetry.has_recording.load(Ordering::Relaxed),
            diagnostics: diag,
        }
    }
}

fn device_name(dev: &cpal::Device) -> Option<String> {
    dev.description().ok().map(|d| d.name().to_string())
}

fn push_mono_f32(
    data: &[f32],
    channels: usize,
    prod: &mut ringbuf::HeapProd<f32>,
    telem: &SharedTelemetry,
) {
    let ch = channels.max(1);
    for frame in data.chunks(ch) {
        let sum: f32 = frame.iter().sum();
        if prod.try_push(sum / frame.len() as f32).is_err() {
            telem.xrun_count.fetch_add(1, Ordering::Relaxed);
            break;
        }
    }
}

fn write_mono_to_interleaved(data: &mut [f32], channels: usize, mono: &[f32]) {
    let ch = channels.max(1);
    for (i, frame) in data.chunks_mut(ch).enumerate() {
        let sample = mono.get(i).copied().unwrap_or(0.0);
        for out in frame.iter_mut() {
            *out = sample;
        }
    }
}
