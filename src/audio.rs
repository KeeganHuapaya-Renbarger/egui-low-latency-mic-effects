//! Real-time WASAPI audio engine (16/24/32-bit), dual outputs (Virtual Cable + Monitor), and 5s recorder.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Sample, SampleFormat, SizedSample, Stream, StreamConfig};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::HeapRb;

use crate::dsp::limiter::LOOKAHEAD_MS;
use crate::dsp::resampler::WindowedSincResampler;
use crate::dsp::{DspConfig, DspPipeline, INTERNAL_SAMPLE_RATE};

/// Drop oldest excess samples from an SPSC consumer so standing backlog never exceeds `max_samples`.
pub fn cap_ring_buffer_latency(cons: &mut impl Consumer<Item = f32>, max_samples: usize) {
    while cons.occupied_len() > max_samples {
        let _ = cons.try_pop();
    }
}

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
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AudioDiagnostics {
    pub input_device_name: String,
    pub output_device_name: String,
    pub input_sample_rate: u32,
    pub output_sample_rate: u32,
    pub input_bit_depth: u16,
    pub output_bit_depth: u16,
    pub input_buffer_frames: u32,
    pub output_buffer_frames: u32,
    pub input_buffer_ms: f32,
    pub dsp_latency_ms: f32,
    pub output_buffer_ms: f32,
    pub stream_healthy: bool,
}

impl AudioDiagnostics {
    pub fn total_latency_ms(&self) -> f32 {
        self.input_buffer_ms + self.dsp_latency_ms + self.output_buffer_ms
    }
}

/// Non-blocking snapshot of audio levels, recorder progress, and diagnostics.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AudioSnapshot {
    pub post_gain_peak_dbfs: f32,
    pub post_gain_rms_dbfs: f32,
    pub post_gain_syllable_dbfs: f32,
    pub output_peak_dbfs: f32,
    pub output_rms_dbfs: f32,
    pub output_syllable_dbfs: f32,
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
    fn select_devices(&mut self, input: Option<&str>, output: Option<&str>, monitor: Option<&str>);
    fn update_dsp_config(&mut self, config: DspConfig);
    fn set_bypass_dsp(&mut self, bypass: bool);
    fn start_recording_5s(&mut self);
    fn stop_recorder(&mut self);
    fn play_recorded_processed(&mut self);
    fn play_recorded_raw(&mut self);
    fn play_developer_buffer(&mut self, samples_48k: Vec<f32>, processed: bool, dev_config: DspConfig);
    fn stop_developer_playback(&mut self);
    fn set_live_monitor(&mut self, enabled: bool);
    fn clear_recorded_samples(&mut self);
    fn snapshot(&self) -> AudioSnapshot;
}

#[derive(Clone, Copy)]
enum ControlMsg {
    SetDsp(DspConfig),
    SetBypass(bool),
    StartRecord,
    StopRecorder,
    ClearRecorded,
}

#[derive(Clone, Copy)]
enum MonitorMsg {
    SetDsp(DspConfig),
    SetBypass(bool),
    SetLiveMonitor(bool),
    PlayRecorded { processed: bool },
    Stop,
    ClearRecorded,
}

struct DevPlayMsg {
    samples_48k: Vec<f32>,
    processed: bool,
    dev_config: DspConfig,
}

struct SharedRecBuffer {
    raw_48k: Vec<f32>,
    proc_48k: Vec<f32>,
}

#[derive(Default)]
struct SharedTelemetry {
    post_gain_peak_bits: AtomicU32,
    post_gain_rms_bits: AtomicU32,
    post_gain_speaking_avg_bits: AtomicU32,
    output_peak_bits: AtomicU32,
    output_rms_bits: AtomicU32,
    output_speaking_avg_bits: AtomicU32,
    total_gr_bits: AtomicU32,
    recorder_state: AtomicU32,
    recorder_progress_bits: AtomicU32,
    has_recording: AtomicBool,
    recorded_len: AtomicU64,
    dsp_latency_bits: AtomicU32,
}

impl SharedTelemetry {
    fn new() -> Self {
        let neg_inf = (-120.0_f32).to_bits();
        Self {
            post_gain_peak_bits: AtomicU32::new(neg_inf),
            post_gain_rms_bits: AtomicU32::new(neg_inf),
            post_gain_speaking_avg_bits: AtomicU32::new(neg_inf),
            output_peak_bits: AtomicU32::new(neg_inf),
            output_rms_bits: AtomicU32::new(neg_inf),
            output_speaking_avg_bits: AtomicU32::new(neg_inf),
            total_gr_bits: AtomicU32::new(0.0_f32.to_bits()),
            recorder_state: AtomicU32::new(RecorderState::Idle as u32),
            recorder_progress_bits: AtomicU32::new(0.0_f32.to_bits()),
            has_recording: AtomicBool::new(false),
            recorded_len: AtomicU64::new(0),
            dsp_latency_bits: AtomicU32::new(10.0_f32.to_bits()),
        }
    }
}

/// Real-time WASAPI audio engine using `cpal` + lock-free `ringbuf` SPSC queues.
pub struct WasapiAudioEngine {
    host: cpal::Host,
    input_stream: Option<Stream>,
    output_stream: Option<Stream>,
    monitor_stream: Option<Stream>,
    ctrl_prod: Option<ringbuf::HeapProd<ControlMsg>>,
    mon_prod: Option<ringbuf::HeapProd<MonitorMsg>>,
    dev_prod: Option<ringbuf::HeapProd<DevPlayMsg>>,
    rec_prod: Option<ringbuf::HeapProd<SharedRecBuffer>>,
    telemetry: Arc<SharedTelemetry>,
    diagnostics: AudioDiagnostics,
    current_config: DspConfig,
    bypass_dsp: bool,
    live_monitor_effective: bool,
}

impl WasapiAudioEngine {
    /// Initialize WASAPI host and start streams for optional saved device names.
    pub fn new(
        input_name: Option<&str>,
        output_name: Option<&str>,
        monitor_name: Option<&str>,
        config: DspConfig,
    ) -> Self {
        let host = cpal::default_host();
        let mut engine = Self {
            host,
            input_stream: None,
            output_stream: None,
            monitor_stream: None,
            ctrl_prod: None,
            mon_prod: None,
            dev_prod: None,
            rec_prod: None,
            telemetry: Arc::new(SharedTelemetry::new()),
            diagnostics: AudioDiagnostics::default(),
            current_config: config,
            bypass_dsp: false,
            live_monitor_effective: true,
        };
        engine.select_devices(input_name, output_name, monitor_name);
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

    fn find_virtual_cable_or_default(&self, name: Option<&str>) -> Option<cpal::Device> {
        if let Some(target) = name {
            if let Ok(mut devs) = self.host.output_devices() {
                if let Some(d) = devs.find(|d| device_name(d).as_deref() == Some(target)) {
                    return Some(d);
                }
            }
        } else if let Ok(devs) = self.host.output_devices() {
            // Prefer detected virtual audio cable on first launch
            for d in devs {
                if let Some(n) = device_name(&d) {
                    let lower = n.to_lowercase();
                    if lower.contains("hi-fi cable input") || lower.contains("cable input") {
                        return Some(d);
                    }
                }
            }
        }
        self.host.default_output_device()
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

    fn push_mon(&mut self, msg: MonitorMsg) {
        if let Some(prod) = &mut self.mon_prod {
            let _ = prod.try_push(msg);
        }
    }
}

impl Drop for WasapiAudioEngine {
    fn drop(&mut self) {
        self.input_stream.take();
        self.output_stream.take();
        self.monitor_stream.take();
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

    fn select_devices(&mut self, input: Option<&str>, output: Option<&str>, monitor: Option<&str>) {
        self.input_stream.take();
        self.output_stream.take();
        self.monitor_stream.take();

        let Some(in_dev) = self.find_input_device(input) else {
            return;
        };
        let Some(out_dev) = self.find_virtual_cable_or_default(output) else {
            return;
        };
        let mon_dev = self.find_output_device(monitor);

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

        let in_frames = (in_rate / 100).max(128);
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
            input_device_name: device_name(&in_dev).unwrap_or_else(|| "Default".to_string()),
            output_device_name: device_name(&out_dev).unwrap_or_else(|| "Default".to_string()),
            input_sample_rate: in_rate,
            output_sample_rate: out_rate,
            input_bit_depth: sample_format_bits(in_def.sample_format()),
            output_bit_depth: sample_format_bits(out_def.sample_format()),
            input_buffer_frames: in_frames,
            output_buffer_frames: out_frames,
            input_buffer_ms: (in_frames as f32 / in_rate as f32) * 1000.0,
            dsp_latency_ms: if self.bypass_dsp {
                0.0
            } else if self.current_config.denoise.enabled {
                10.0 + LOOKAHEAD_MS
            } else {
                LOOKAHEAD_MS
            },
            output_buffer_ms: (out_frames as f32 / out_rate as f32) * 1000.0,
            stream_healthy: true,
        };

        let (audio_prod, mut audio_cons) = HeapRb::<f32>::new(RING_CAP).split();
        let (mut mon_live_prod, mut mon_live_cons) = HeapRb::<f32>::new(RING_CAP).split();
        let (ctrl_prod, mut ctrl_cons) = HeapRb::<ControlMsg>::new(64).split();
        let (mon_prod, mut mon_cons) = HeapRb::<MonitorMsg>::new(64).split();
        let (dev_prod, mut dev_cons) = HeapRb::<DevPlayMsg>::new(8).split();
        let (mut rec_prod_to_mon, mut rec_cons_mon) = HeapRb::<SharedRecBuffer>::new(2).split();
        let (rec_prod, _) = HeapRb::<SharedRecBuffer>::new(1).split();

        self.ctrl_prod = Some(ctrl_prod);
        self.mon_prod = Some(mon_prod);
        self.dev_prod = Some(dev_prod);
        self.rec_prod = Some(rec_prod);

        let input_stream = build_input_for_format(
            &in_dev,
            in_def.sample_format(),
            in_cfg,
            in_channels,
            audio_prod,
        );

        // Virtual Cable Output stream: continuous low-latency processed mic audio ONLY
        let mut dsp = DspPipeline::new(in_rate, out_rate, self.current_config);
        let mut raw_resampler = WindowedSincResampler::new(in_rate, INTERNAL_SAMPLE_RATE);
        let mut proc_resampler = WindowedSincResampler::new(out_rate, INTERNAL_SAMPLE_RATE);
        let mut in_scratch = vec![0.0_f32; 8192];
        let mut out_scratch = vec![0.0_f32; 8192];
        let mut rec_raw_scratch = vec![0.0_f32; 8192];
        let mut rec_proc_scratch = vec![0.0_f32; 8192];
        let mut rec_raw_48k = vec![0.0_f32; FIVE_SEC_SAMPLES];
        let mut rec_proc_48k = vec![0.0_f32; FIVE_SEC_SAMPLES];
        let mut rec_len: usize = 0;
        let mut rec_active = false;
        let mut bypass_dsp = self.bypass_dsp;
        let telem_out = Arc::clone(&self.telemetry);

        let mut cable_cb = move |out_buf: &mut [f32]| {
            while let Some(msg) = ctrl_cons.try_pop() {
                match msg {
                    ControlMsg::SetDsp(c) => {
                        dsp.set_config(c);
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
                        rec_active = true;
                        telem_out.has_recording.store(false, Ordering::Relaxed);
                        telem_out.recorded_len.store(0, Ordering::Relaxed);
                        telem_out
                            .recorder_state
                            .store(RecorderState::Recording as u32, Ordering::Relaxed);
                    }
                    ControlMsg::StopRecorder => {
                        if rec_active {
                            rec_active = false;
                            if rec_len > 0 {
                                let _ = rec_prod_to_mon.try_push(SharedRecBuffer {
                                    raw_48k: rec_raw_48k[..rec_len].to_vec(),
                                    proc_48k: rec_proc_48k[..rec_len].to_vec(),
                                });
                                telem_out.recorded_len.store(rec_len as u64, Ordering::Relaxed);
                                telem_out.has_recording.store(true, Ordering::Relaxed);
                            }
                            telem_out
                                .recorder_state
                                .store(RecorderState::Idle as u32, Ordering::Relaxed);
                        }
                    }
                    ControlMsg::ClearRecorded => {
                        rec_active = false;
                        rec_len = 0;
                        rec_raw_48k.fill(0.0);
                        rec_proc_48k.fill(0.0);
                        telem_out.recorded_len.store(0, Ordering::Relaxed);
                        telem_out.has_recording.store(false, Ordering::Relaxed);
                        telem_out
                            .recorder_state
                            .store(RecorderState::Idle as u32, Ordering::Relaxed);
                    }
                }
            }

            let frames_needed = out_buf.len() / out_channels.max(1);
            let max_backlog_in = ((in_rate as usize) / 40).max(frames_needed * 2); // ~25 ms cap
            cap_ring_buffer_latency(&mut audio_cons, max_backlog_in);
            let expected_in = ((frames_needed as f64 * in_rate as f64 / out_rate as f64).ceil()
                as usize)
                .min(in_scratch.len());
            let available = audio_cons.occupied_len();
            let read_n = expected_in.min(available);
            for s in in_scratch[..read_n].iter_mut() {
                *s = audio_cons.try_pop().unwrap_or(0.0);
            }
            if read_n < expected_in {
                in_scratch[read_n..expected_in].fill(0.0);
            }

            let out_cap = frames_needed.min(out_scratch.len());
            let out_n = if bypass_dsp {
                let n = read_n.min(out_cap);
                out_scratch[..n].copy_from_slice(&in_scratch[..n]);
                n
            } else {
                dsp.process_resampled(&in_scratch[..expected_in], &mut out_scratch[..out_cap])
            };

            if rec_active {
                let n_raw = raw_resampler.process(&in_scratch[..expected_in], &mut rec_raw_scratch);
                let n_proc = proc_resampler.process(&out_scratch[..out_n], &mut rec_proc_scratch);
                let space = FIVE_SEC_SAMPLES.saturating_sub(rec_len);
                let copy_n = n_raw.min(space);
                if copy_n > 0 {
                    rec_raw_48k[rec_len..rec_len + copy_n].copy_from_slice(&rec_raw_scratch[..copy_n]);
                    let p_copy = copy_n.min(n_proc);
                    rec_proc_48k[rec_len..rec_len + p_copy]
                        .copy_from_slice(&rec_proc_scratch[..p_copy]);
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
                    rec_active = false;
                    let _ = rec_prod_to_mon.try_push(SharedRecBuffer {
                        raw_48k: rec_raw_48k[..rec_len].to_vec(),
                        proc_48k: rec_proc_48k[..rec_len].to_vec(),
                    });
                    telem_out.recorded_len.store(rec_len as u64, Ordering::Relaxed);
                    telem_out.has_recording.store(true, Ordering::Relaxed);
                    telem_out
                        .recorder_state
                        .store(RecorderState::Idle as u32, Ordering::Relaxed);
                }
            }

            let snap = dsp.telemetry().snapshot();
            telem_out
                .post_gain_peak_bits
                .store(snap.post_gain_peak_dbfs.to_bits(), Ordering::Relaxed);
            telem_out
                .post_gain_rms_bits
                .store(snap.post_gain_rms_dbfs.to_bits(), Ordering::Relaxed);
            telem_out
                .post_gain_speaking_avg_bits
                .store(snap.post_gain_syllable_dbfs.to_bits(), Ordering::Relaxed);
            telem_out
                .output_peak_bits
                .store(snap.output_peak_dbfs.to_bits(), Ordering::Relaxed);
            telem_out
                .output_rms_bits
                .store(snap.output_rms_dbfs.to_bits(), Ordering::Relaxed);
            telem_out
                .output_speaking_avg_bits
                .store(snap.output_syllable_dbfs.to_bits(), Ordering::Relaxed);
            telem_out
                .total_gr_bits
                .store(snap.total_gain_reduction_db.to_bits(), Ordering::Relaxed);

            let copy_len = out_n.min(frames_needed);
            for &sample in out_scratch[..copy_len].iter() {
                let _ = mon_live_prod.try_push(sample);
            }
            out_buf[..copy_len * out_channels].fill(0.0);
            for (i, &sample) in out_scratch[..copy_len].iter().enumerate() {
                for ch in 0..out_channels {
                    out_buf[i * out_channels + ch] = sample;
                }
            }
            if copy_len < frames_needed {
                out_buf[copy_len * out_channels..].fill(0.0);
            }
        };

        let output_stream =
            build_output_for_format(&out_dev, out_def.sample_format(), out_cfg, move |buf| {
                cable_cb(buf);
            });

        // Monitor Output stream: auditions 5s Mic Check & Developer Test Audio ONLY
        let monitor_stream = if let Some(m_dev) = mon_dev {
            if let Ok(m_def) = m_dev.default_output_config() {
                let m_rate = m_def.sample_rate();
                let m_channels = m_def.channels() as usize;
                let m_frames = (m_rate / 100).max(128);
                let m_cfg = StreamConfig {
                    channels: m_def.channels(),
                    sample_rate: m_def.sample_rate(),
                    buffer_size: BufferSize::Fixed(m_frames),
                };

                let mut mon_dsp = DspPipeline::new(INTERNAL_SAMPLE_RATE, m_rate, self.current_config);
                let mut mon_resampler = WindowedSincResampler::new(INTERNAL_SAMPLE_RATE, m_rate);
                let mut mon_scratch = vec![0.0_f32; 8192];
                let mut mon_rec: Option<SharedRecBuffer> = None;
                let mut mon_play_processed = true;
                let mut mon_play_active = false;
                let mut mon_pos: usize = 0;
                let mut mon_dev_buf: Option<DevPlayMsg> = None;
                let mut mon_dev_pos: usize = 0;
                let mut mon_bypass = self.bypass_dsp;
                let mut mon_live_enabled = self.live_monitor_effective;
                let telem_mon = Arc::clone(&self.telemetry);

                let mon_cb = move |out_buf: &mut [f32]| {
                    while let Some(new_rec) = rec_cons_mon.try_pop() {
                        mon_rec = Some(new_rec);
                    }
                    while let Some(msg) = mon_cons.try_pop() {
                        match msg {
                            MonitorMsg::SetDsp(c) => mon_dsp.set_config(c),
                            MonitorMsg::SetBypass(b) => mon_bypass = b,
                            MonitorMsg::SetLiveMonitor(en) => mon_live_enabled = en,
                            MonitorMsg::PlayRecorded { processed } => {
                                if mon_rec.is_some() {
                                    mon_play_processed = processed;
                                    mon_pos = 0;
                                    mon_play_active = true;
                                    mon_dev_buf = None;
                                    let st = if processed {
                                        RecorderState::PlayingProcessed
                                    } else {
                                        RecorderState::PlayingRaw
                                    };
                                    telem_mon.recorder_state.store(st as u32, Ordering::Relaxed);
                                }
                            }
                            MonitorMsg::Stop => {
                                mon_play_active = false;
                                mon_dev_buf = None;
                                mon_pos = 0;
                                mon_dev_pos = 0;
                                if telem_mon.recorder_state.load(Ordering::Relaxed)
                                    != RecorderState::Recording as u32
                                {
                                    telem_mon
                                        .recorder_state
                                        .store(RecorderState::Idle as u32, Ordering::Relaxed);
                                }
                            }
                            MonitorMsg::ClearRecorded => {
                                mon_play_active = false;
                                mon_dev_buf = None;
                                mon_pos = 0;
                                mon_dev_pos = 0;
                                mon_rec = None;
                                telem_mon
                                    .recorder_state
                                    .store(RecorderState::Idle as u32, Ordering::Relaxed);
                            }
                        }
                    }

                    if let Some(new_dev) = dev_cons.try_pop() {
                        mon_dsp.set_config(new_dev.dev_config);
                        mon_dev_buf = Some(new_dev);
                        mon_dev_pos = 0;
                        mon_play_active = false;
                    }

                    let frames_needed = out_buf.len() / m_channels.max(1);
                    let out_cap = frames_needed.min(mon_scratch.len());
                    let mut out_n = 0usize;

                    if let Some(ref db) = mon_dev_buf {
                        let remaining = db.samples_48k.len().saturating_sub(mon_dev_pos);
                        let take_48k = ((frames_needed as f64 * INTERNAL_SAMPLE_RATE as f64
                            / m_rate as f64)
                            .ceil() as usize)
                            .min(remaining)
                            .min(8192);
                        out_n = if db.processed && !mon_bypass {
                            mon_dsp.process_resampled(
                                &db.samples_48k[mon_dev_pos..mon_dev_pos + take_48k],
                                &mut mon_scratch[..out_cap],
                            )
                        } else {
                            mon_resampler.process(
                                &db.samples_48k[mon_dev_pos..mon_dev_pos + take_48k],
                                &mut mon_scratch[..out_cap],
                            )
                        };
                        mon_dev_pos += take_48k;
                        if mon_dev_pos >= db.samples_48k.len() {
                            mon_dev_buf = None;
                            mon_dev_pos = 0;
                        }
                    } else if mon_play_active {
                        if let Some(ref rec) = mon_rec {
                            let src = if mon_play_processed {
                                &rec.proc_48k
                            } else {
                                &rec.raw_48k
                            };
                            let take_48k = ((frames_needed as f64 * INTERNAL_SAMPLE_RATE as f64
                                / m_rate as f64)
                                .ceil() as usize)
                                .min(src.len().saturating_sub(mon_pos));
                            out_n = mon_resampler.process(
                                &src[mon_pos..mon_pos + take_48k],
                                &mut mon_scratch[..out_cap],
                            );
                            mon_pos += take_48k;
                            let prog = if !src.is_empty() {
                                mon_pos as f32 / src.len() as f32
                            } else {
                                0.0
                            };
                            telem_mon
                                .recorder_progress_bits
                                .store(prog.to_bits(), Ordering::Relaxed);
                            if mon_pos >= src.len() {
                                mon_play_active = false;
                                telem_mon
                                    .recorder_state
                                    .store(RecorderState::Idle as u32, Ordering::Relaxed);
                            }
                        }
                    } else if mon_live_enabled {
                        let max_backlog_mon = ((m_rate as usize) / 40).max(out_cap * 2); // ~25 ms cap
                        cap_ring_buffer_latency(&mut mon_live_cons, max_backlog_mon);
                        let avail = mon_live_cons.occupied_len().min(out_cap);
                        for s in mon_scratch[..avail].iter_mut() {
                            *s = mon_live_cons.try_pop().unwrap_or(0.0);
                        }
                        out_n = avail;
                    } else {
                        while mon_live_cons.try_pop().is_some() {}
                    }

                    let copy_len = out_n.min(frames_needed);
                    for (i, &sample) in mon_scratch[..copy_len].iter().enumerate() {
                        for ch in 0..m_channels {
                            out_buf[i * m_channels + ch] = sample;
                        }
                    }
                    if copy_len < frames_needed {
                        out_buf[copy_len * m_channels..].fill(0.0);
                    }
                };

                build_output_for_format(&m_dev, m_def.sample_format(), m_cfg, mon_cb)
            } else {
                None
            }
        } else {
            None
        };

        if let (Some(in_s), Some(out_s)) = (input_stream, output_stream) {
            let _ = in_s.play();
            let _ = out_s.play();
            self.input_stream = Some(in_s);
            self.output_stream = Some(out_s);
        }
        if let Some(mon_s) = monitor_stream {
            let _ = mon_s.play();
            self.monitor_stream = Some(mon_s);
        }
    }

    fn update_dsp_config(&mut self, config: DspConfig) {
        self.current_config = config;
        self.diagnostics.dsp_latency_ms = if self.bypass_dsp {
            0.0
        } else if config.denoise.enabled {
            10.0 + LOOKAHEAD_MS
        } else {
            LOOKAHEAD_MS
        };
        self.push_ctrl(ControlMsg::SetDsp(config));
        self.push_mon(MonitorMsg::SetDsp(config));
    }

    fn set_bypass_dsp(&mut self, bypass: bool) {
        self.bypass_dsp = bypass;
        self.diagnostics.dsp_latency_ms = if self.bypass_dsp {
            0.0
        } else if self.current_config.denoise.enabled {
            10.0 + LOOKAHEAD_MS
        } else {
            LOOKAHEAD_MS
        };
        self.push_ctrl(ControlMsg::SetBypass(bypass));
        self.push_mon(MonitorMsg::SetBypass(bypass));
    }

    fn start_recording_5s(&mut self) {
        self.push_mon(MonitorMsg::Stop);
        self.push_ctrl(ControlMsg::StartRecord);
    }

    fn stop_recorder(&mut self) {
        self.push_ctrl(ControlMsg::StopRecorder);
        self.push_mon(MonitorMsg::Stop);
    }

    fn play_recorded_processed(&mut self) {
        self.push_mon(MonitorMsg::PlayRecorded { processed: true });
    }

    fn play_recorded_raw(&mut self) {
        self.push_mon(MonitorMsg::PlayRecorded { processed: false });
    }

    fn play_developer_buffer(
        &mut self,
        samples_48k: Vec<f32>,
        processed: bool,
        dev_config: DspConfig,
    ) {
        if let Some(prod) = &mut self.dev_prod {
            let _ = prod.try_push(DevPlayMsg {
                samples_48k,
                processed,
                dev_config,
            });
        }
    }

    fn stop_developer_playback(&mut self) {
        self.push_mon(MonitorMsg::Stop);
    }

    fn set_live_monitor(&mut self, enabled: bool) {
        self.live_monitor_effective = enabled;
        self.push_mon(MonitorMsg::SetLiveMonitor(enabled));
    }

    fn clear_recorded_samples(&mut self) {
        self.push_ctrl(ControlMsg::ClearRecorded);
        self.push_mon(MonitorMsg::ClearRecorded);
    }

    fn snapshot(&self) -> AudioSnapshot {
        let mut diag = self.diagnostics.clone();
        diag.stream_healthy = self.input_stream.is_some() && self.output_stream.is_some();
        AudioSnapshot {
            post_gain_peak_dbfs: f32::from_bits(
                self.telemetry.post_gain_peak_bits.load(Ordering::Relaxed),
            ),
            post_gain_rms_dbfs: f32::from_bits(
                self.telemetry.post_gain_rms_bits.load(Ordering::Relaxed),
            ),
            post_gain_syllable_dbfs: f32::from_bits(
                self.telemetry
                    .post_gain_speaking_avg_bits
                    .load(Ordering::Relaxed),
            ),
            output_peak_dbfs: f32::from_bits(
                self.telemetry.output_peak_bits.load(Ordering::Relaxed),
            ),
            output_rms_dbfs: f32::from_bits(
                self.telemetry.output_rms_bits.load(Ordering::Relaxed),
            ),
            output_syllable_dbfs: f32::from_bits(
                self.telemetry
                    .output_speaking_avg_bits
                    .load(Ordering::Relaxed),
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

fn sample_format_bits(fmt: SampleFormat) -> u16 {
    match fmt {
        SampleFormat::I16 => 16,
        SampleFormat::I24 => 24,
        SampleFormat::I32 | SampleFormat::F32 => 32,
        _ => 16,
    }
}

fn device_name(dev: &cpal::Device) -> Option<String> {
    dev.description().ok().map(|d| d.name().to_string())
}

fn build_input_for_format(
    dev: &cpal::Device,
    fmt: SampleFormat,
    cfg: StreamConfig,
    channels: usize,
    mut prod: ringbuf::HeapProd<f32>,
) -> Option<Stream> {
    match fmt {
        SampleFormat::F32 => dev
            .build_input_stream(
                cfg,
                move |data: &[f32], _| {
                    push_mono_samples(data, channels, &mut prod, |s| s);
                },
                |_| {},
                None,
            )
            .ok(),
        SampleFormat::I16 => dev
            .build_input_stream(
                cfg,
                move |data: &[i16], _| {
                    push_mono_samples(data, channels, &mut prod, |s| s.to_sample::<f32>());
                },
                |_| {},
                None,
            )
            .ok(),
        SampleFormat::I24 => dev
            .build_input_stream(
                cfg,
                move |data: &[cpal::I24], _| {
                    push_mono_samples(data, channels, &mut prod, |s| s.to_sample::<f32>());
                },
                |_| {},
                None,
            )
            .ok(),
        SampleFormat::I32 => dev
            .build_input_stream(
                cfg,
                move |data: &[i32], _| {
                    push_mono_samples(data, channels, &mut prod, |s| s.to_sample::<f32>());
                },
                |_| {},
                None,
            )
            .ok(),
        _ => None,
    }
}

fn build_output_for_format<F>(
    dev: &cpal::Device,
    fmt: SampleFormat,
    cfg: StreamConfig,
    mut cb_f32: F,
) -> Option<Stream>
where
    F: FnMut(&mut [f32]) + Send + 'static,
{
    match fmt {
        SampleFormat::F32 => dev
            .build_output_stream(cfg, move |data: &mut [f32], _| cb_f32(data), |_| {}, None)
            .ok(),
        SampleFormat::I16 => {
            let mut scratch = vec![0.0_f32; 8192];
            dev.build_output_stream(
                cfg,
                move |data: &mut [i16], _| {
                    let n = data.len().min(scratch.len());
                    cb_f32(&mut scratch[..n]);
                    for (dst, &src) in data[..n].iter_mut().zip(scratch[..n].iter()) {
                        *dst = i16::from_sample(src);
                    }
                },
                |_| {},
                None,
            )
            .ok()
        }
        SampleFormat::I24 => {
            let mut scratch = vec![0.0_f32; 8192];
            dev.build_output_stream(
                cfg,
                move |data: &mut [cpal::I24], _| {
                    let n = data.len().min(scratch.len());
                    cb_f32(&mut scratch[..n]);
                    for (dst, &src) in data[..n].iter_mut().zip(scratch[..n].iter()) {
                        *dst = cpal::I24::from_sample(src);
                    }
                },
                |_| {},
                None,
            )
            .ok()
        }
        SampleFormat::I32 => {
            let mut scratch = vec![0.0_f32; 8192];
            dev.build_output_stream(
                cfg,
                move |data: &mut [i32], _| {
                    let n = data.len().min(scratch.len());
                    cb_f32(&mut scratch[..n]);
                    for (dst, &src) in data[..n].iter_mut().zip(scratch[..n].iter()) {
                        *dst = i32::from_sample(src);
                    }
                },
                |_| {},
                None,
            )
            .ok()
        }
        _ => None,
    }
}

fn push_mono_samples<T: SizedSample, F: Fn(T) -> f32>(
    data: &[T],
    channels: usize,
    prod: &mut ringbuf::HeapProd<f32>,
    to_f32: F,
) {
    let ch = channels.max(1);
    for frame in data.chunks(ch) {
        let mut sum = 0.0_f32;
        for &s in frame {
            sum += to_f32(s);
        }
        if prod.try_push(sum / frame.len().max(1) as f32).is_err() {
            break;
        }
    }
}
