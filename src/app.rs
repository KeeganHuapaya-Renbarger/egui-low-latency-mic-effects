//! `eframe` / `egui` desktop UI for `egui-low-latency-mic-effects`.

use std::path::PathBuf;
use std::sync::mpsc::Receiver;

use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, Vec2};

use crate::audio::{AudioBackend, AudioSnapshot, RecorderState};
use crate::config::ConfigManager;
use crate::dsp::{DspConfig, INTERNAL_SAMPLE_RATE};
use crate::fonts::FontManager;
use crate::i18n::{strings_for, Language, Strings};
use crate::noise::{
    apply_gain_db, generate_electrical_hum_hiss, generate_pc_fan_ac, generate_traffic_rumble,
};
use crate::startup;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTab {
    Simple,
    Developer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditableSlider {
    Gain,
    NoiseThreshold,
    AiIsolation,
    Compression,
    LimiterKnee,
}

/// Interactive synthetic noise mixer state for Developer Mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DevNoiseState {
    pub pc_fan: bool,
    pub traffic_rumble: bool,
    pub hum_hiss: bool,
    /// Perceptual noise volume (`0.0` to `100.0`, default `20.0`).
    pub noise_percent: f32,
}

impl Default for DevNoiseState {
    fn default() -> Self {
        Self {
            pc_fan: false,
            traffic_rumble: false,
            hum_hiss: false,
            noise_percent: 20.0,
        }
    }
}

/// Tray events forwarded from `tray-icon` to the UI loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    Open,
    Quit,
}

/// Parse a user-typed numeric string and clamp to `[min, max]`. Returns `None` on empty/invalid text.
pub fn parse_slider_input(raw: &str, min: f32, max: f32) -> Option<f32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val: f32 = trimmed.parse().ok()?;
    if !val.is_finite() {
        return None;
    }
    Some(val.clamp(min, max))
}

/// Map perceptual `0%–100%` noise volume to dB relative to test speech RMS.
/// `0%` = silence (`-120 dB`), `20%` = `-14 dB` room background, `50%` = `-6 dB` loud ambient, `100%` = `0 dB` equal RMS.
pub fn perceptual_noise_offset_db(percent: f32) -> f32 {
    let p = (percent / 100.0).clamp(0.0, 1.0);
    if p <= 0.001 {
        -120.0
    } else {
        20.0 * p.log10()
    }
}

/// Smooth broadcast meter ballistics: ~5 ms fast attack, ~280 ms smooth exponential decay.
pub fn step_meter_ballistics(current_db: f32, target_db: f32, dt_sec: f32) -> f32 {
    let dt = dt_sec.clamp(0.001, 0.25);
    let tau = if target_db >= current_db { 0.005 } else { 0.280 };
    let alpha = 1.0 - (-dt / tau).exp();
    current_db + alpha * (target_db - current_db)
}

/// Main `eframe::App` state.
pub struct MicCleanupApp {
    pub config: ConfigManager,
    pub active_tab: ActiveTab,
    pub dev_noise: DevNoiseState,
    pub dev_dsp_config: DspConfig,
    audio: Box<dyn AudioBackend>,
    fonts: FontManager,
    input_devices: Vec<String>,
    output_devices: Vec<String>,
    wav_files: Vec<PathBuf>,
    selected_wav_idx: usize,
    dev_input_trim_db: f32,
    tray_rx: Option<Receiver<TrayEvent>>,
    pub is_hidden_in_tray: bool,
    startup_enabled: bool,
    quit_requested: bool,
    status_note: Option<String>,
    editing_slider: Option<EditableSlider>,
    edit_buf: String,
    display_in_peak_db: f32,
    display_out_peak_db: f32,
}

impl MicCleanupApp {
    /// Production constructor with WASAPI backend and optional tray event receiver.
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        config: ConfigManager,
        audio: Box<dyn AudioBackend>,
        tray_rx: Option<Receiver<TrayEvent>>,
    ) -> Self {
        Self::new_with_tray(cc, config, audio, tray_rx, false)
    }

    /// Production constructor with explicit `--tray` silent-boot flag.
    pub fn new_with_tray(
        cc: &eframe::CreationContext<'_>,
        config: ConfigManager,
        mut audio: Box<dyn AudioBackend>,
        tray_rx: Option<Receiver<TrayEvent>>,
        start_in_tray: bool,
    ) -> Self {
        let mut fonts = FontManager::new();
        fonts.ensure_font_group(&cc.egui_ctx, config.active.language.font_group());
        cc.egui_ctx.set_visuals(egui::Visuals::dark());

        let has_dup = config.active.output_device.is_some()
            && config.active.output_device == config.active.monitor_device;
        audio.set_live_monitor(config.active.live_monitor_enabled && !start_in_tray && !has_dup);
        let input_devices = audio.list_input_devices();
        let output_devices = audio.list_output_devices();
        let wav_files = if start_in_tray {
            Vec::new()
        } else {
            discover_wav_files()
        };
        let mut dev_dsp_config = DspConfig::default();
        dev_dsp_config.input_gain.gain_db = 14.0;
        let startup_enabled = startup::is_startup_enabled();

        if start_in_tray {
            cc.egui_ctx
                .send_viewport_cmd(egui::ViewportCommand::Visible(false));
            trim_process_working_set();
        }

        Self {
            config,
            active_tab: ActiveTab::Simple,
            dev_noise: DevNoiseState::default(),
            dev_dsp_config,
            audio,
            fonts,
            input_devices,
            output_devices,
            wav_files,
            selected_wav_idx: 0,
            dev_input_trim_db: -24.0,
            tray_rx,
            is_hidden_in_tray: start_in_tray,
            startup_enabled,
            quit_requested: false,
            status_note: None,
            editing_slider: None,
            edit_buf: String::new(),
            display_in_peak_db: -60.0,
            display_out_peak_db: -60.0,
        }
    }

    /// Deterministic constructor for headless `egui_kittest` UI tests.
    pub fn new_for_test(audio: Box<dyn AudioBackend>) -> Self {
        Self::new_for_test_with_tray(audio, false)
    }

    /// Deterministic constructor for headless `egui_kittest` UI tests with `--tray` simulation.
    pub fn new_for_test_with_tray(mut audio: Box<dyn AudioBackend>, start_in_tray: bool) -> Self {
        let config = ConfigManager::from_config(crate::config::AppConfig::default());
        audio.set_live_monitor(config.active.live_monitor_enabled && !start_in_tray);
        let input_devices = audio.list_input_devices();
        let output_devices = audio.list_output_devices();
        let wav_files = discover_wav_files();
        let mut dev_dsp_config = DspConfig::default();
        dev_dsp_config.input_gain.gain_db = 14.0;

        Self {
            config,
            active_tab: ActiveTab::Simple,
            dev_noise: DevNoiseState::default(),
            dev_dsp_config,
            audio,
            fonts: FontManager::new(),
            input_devices,
            output_devices,
            wav_files,
            selected_wav_idx: 0,
            dev_input_trim_db: -24.0,
            tray_rx: None,
            is_hidden_in_tray: start_in_tray,
            startup_enabled: false,
            quit_requested: false,
            status_note: None,
            editing_slider: None,
            edit_buf: String::new(),
            display_in_peak_db: -60.0,
            display_out_peak_db: -60.0,
        }
    }

    fn has_duplicate_output(&self) -> bool {
        self.config.active.output_device.is_some()
            && self.config.active.output_device == self.config.active.monitor_device
    }

    fn effective_monitor_enabled(&self) -> bool {
        self.config.active.live_monitor_enabled
            && !self.is_hidden_in_tray
            && !self.has_duplicate_output()
    }

    fn sync_dsp_to_audio(&mut self) {
        self.audio.update_dsp_config(self.config.active.dsp);
    }

    fn build_dev_mixed_buffer(&self) -> Option<Vec<f32>> {
        let path = self.wav_files.get(self.selected_wav_idx)?;
        let (mono, sr) = load_wav_mono_app(path)?;
        let mut buf = resample_linear_app(&mono, sr, INTERNAL_SAMPLE_RATE);
        if self.dev_input_trim_db.abs() > 0.01 {
            buf = apply_gain_db(&buf, self.dev_input_trim_db);
        }

        // Compute test clip speech RMS so perceptual 0-100% noise scales relative to speech
        let speech_rms_db = buffer_rms_dbfs(&buf);
        let noise_offset = perceptual_noise_offset_db(self.dev_noise.noise_percent);
        let target_noise_db = (speech_rms_db + noise_offset).clamp(-120.0, -3.0);

        let len = buf.len();
        if self.dev_noise.noise_percent > 0.1 {
            if self.dev_noise.pc_fan {
                let n = generate_pc_fan_ac(len, INTERNAL_SAMPLE_RATE, target_noise_db, 101);
                for (s, x) in buf.iter_mut().zip(n.iter()) {
                    *s += *x;
                }
            }
            if self.dev_noise.traffic_rumble {
                let n = generate_traffic_rumble(len, INTERNAL_SAMPLE_RATE, target_noise_db, 202);
                for (s, x) in buf.iter_mut().zip(n.iter()) {
                    *s += *x;
                }
            }
            if self.dev_noise.hum_hiss {
                let n =
                    generate_electrical_hum_hiss(len, INTERNAL_SAMPLE_RATE, target_noise_db, 303);
                for (s, x) in buf.iter_mut().zip(n.iter()) {
                    *s += *x;
                }
            }
        }

        Some(buf)
    }

    fn enter_tray(&mut self, ctx: &egui::Context) {
        self.is_hidden_in_tray = true;
        // Silence Monitor Output and wipe 5-second Mic Check sample buffer from memory
        self.audio.set_live_monitor(false);
        self.audio.clear_recorded_samples();
        self.wav_files.clear();
        self.wav_files.shrink_to_fit();
        self.fonts
            .trim_unused(ctx, self.config.active.language.font_group());
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        trim_process_working_set();
    }

    fn restore_from_tray(&mut self, ctx: &egui::Context) {
        self.is_hidden_in_tray = false;
        self.audio.set_live_monitor(self.effective_monitor_enabled());
        if self.wav_files.is_empty() {
            self.wav_files = discover_wav_files();
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn handle_tray_events(&mut self, ctx: &egui::Context) {
        let mut open = false;
        let mut quit = false;
        if let Some(rx) = &self.tray_rx {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    TrayEvent::Open => open = true,
                    TrayEvent::Quit => quit = true,
                }
            }
        }
        if open {
            self.restore_from_tray(ctx);
        }
        if quit {
            self.quit_requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn clickable_numeric_value(
        &mut self,
        ui: &mut egui::Ui,
        kind: EditableSlider,
        value: &mut f32,
        min: f32,
        max: f32,
        formatted: String,
    ) -> bool {
        let mut changed = false;
        if self.editing_slider == Some(kind) {
            let te = ui.add(
                egui::TextEdit::singleline(&mut self.edit_buf)
                    .desired_width(64.0)
                    .hint_text(formatted),
            );
            te.request_focus();
            let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
            if enter || te.lost_focus() {
                if let Some(parsed) = parse_slider_input(&self.edit_buf, min, max) {
                    *value = parsed;
                    changed = true;
                }
                self.editing_slider = None;
                self.edit_buf.clear();
            }
        } else if ui.selectable_label(false, formatted).clicked() {
            self.editing_slider = Some(kind);
            self.edit_buf = format!("{:.1}", *value);
        }
        changed
    }

    fn draw_header(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, s: &Strings, snap: &AudioSnapshot) {
        let mut changed_dev = false;

        // Header Row 1: Input Mic + Virtual Output
        ui.horizontal(|ui| {
            let in_lbl = ui.label(s.input_mic);
            let cur_in = self
                .config
                .active
                .input_device
                .clone()
                .unwrap_or_else(|| "Default".to_string());
            let in_combo = egui::ComboBox::from_id_salt("input_mic_combo")
                .selected_text(&cur_in)
                .width(220.0)
                .show_ui(ui, |ui| {
                    for dev in &self.input_devices {
                        let selected = self.config.active.input_device.as_deref() == Some(dev.as_str());
                        if ui.selectable_label(selected, dev).clicked() {
                            self.config.active.input_device = Some(dev.clone());
                            changed_dev = true;
                        }
                    }
                });
            in_combo.response.labelled_by(in_lbl.id);

            ui.add_space(8.0);

            let out_lbl = ui.label(s.output_cable);
            let cur_out = self
                .config
                .active
                .output_device
                .clone()
                .unwrap_or_else(|| "Default".to_string());
            let out_combo = egui::ComboBox::from_id_salt("output_cable_combo")
                .selected_text(&cur_out)
                .width(220.0)
                .show_ui(ui, |ui| {
                    for dev in &self.output_devices {
                        let selected = self.config.active.output_device.as_deref() == Some(dev.as_str());
                        if ui.selectable_label(selected, dev).clicked() {
                            self.config.active.output_device = Some(dev.clone());
                            changed_dev = true;
                        }
                    }
                });
            out_combo.response.labelled_by(out_lbl.id);
        });

        ui.add_space(2.0);

        // Header Row 2: Monitor (Output Check) + [Live Monitor] toggle + Language
        ui.horizontal(|ui| {
            let mon_lbl = ui.label(s.monitor_output);
            let cur_mon = self
                .config
                .active
                .monitor_device
                .clone()
                .unwrap_or_else(|| "Default".to_string());
            let mon_combo = egui::ComboBox::from_id_salt("monitor_output_combo")
                .selected_text(&cur_mon)
                .width(200.0)
                .show_ui(ui, |ui| {
                    for dev in &self.output_devices {
                        let selected = self.config.active.monitor_device.as_deref() == Some(dev.as_str());
                        if ui.selectable_label(selected, dev).clicked() {
                            self.config.active.monitor_device = Some(dev.clone());
                            changed_dev = true;
                        }
                    }
                });
            mon_combo.response.labelled_by(mon_lbl.id);

            let mut mon_on = self.config.active.live_monitor_enabled;
            if ui.toggle_value(&mut mon_on, s.live_monitor).changed() {
                let _ = self.config.save_live_monitor_only(mon_on);
                self.audio.set_live_monitor(self.effective_monitor_enabled());
            }

            if self.has_duplicate_output() {
                ui.colored_label(Color32::from_rgb(245, 185, 65), s.monitor_muted_duplicate);
            }

            ui.add_space(6.0);

            let lang_lbl = ui.label(s.language);
            let mut picked_lang = None;
            let lang_resp = egui::ComboBox::from_id_salt("language_combo")
                .selected_text(self.config.active.language.native_name())
                .width(130.0)
                .show_ui(ui, |ui| {
                    self.fonts.ensure_cjk_for_dropdown(ctx);
                    for &lang in &Language::ALL {
                        let selected = self.config.active.language == lang;
                        if ui.selectable_label(selected, lang.native_name()).clicked() {
                            picked_lang = Some(lang);
                        }
                    }
                });
            if lang_resp.response.labelled_by(lang_lbl.id).clicked() {
                self.fonts.ensure_cjk_for_dropdown(ctx);
            }
            if let Some(lang) = picked_lang {
                self.fonts.ensure_font_group(ctx, lang.font_group());
                let _ = self.config.save_language_only(lang);
            }
        });

        if changed_dev {
            let _ = self.config.save_devices_only(
                self.config.active.input_device.clone(),
                self.config.active.output_device.clone(),
                self.config.active.monitor_device.clone(),
            );
            self.audio.select_devices(
                self.config.active.input_device.as_deref(),
                self.config.active.output_device.as_deref(),
                self.config.active.monitor_device.as_deref(),
            );
            self.audio.set_live_monitor(self.effective_monitor_enabled());
        }

        ui.add_space(2.0);

        // Header Row 3: Tabs + Save / Revert / Reset / Minimize to Tray + Latency
        ui.horizontal(|ui| {
            if ui
                .selectable_label(self.active_tab == ActiveTab::Simple, s.tab_simple)
                .clicked()
            {
                self.active_tab = ActiveTab::Simple;
            }
            if ui
                .selectable_label(self.active_tab == ActiveTab::Developer, s.tab_developer)
                .clicked()
            {
                self.active_tab = ActiveTab::Developer;
            }

            ui.separator();

            if ui.button(s.save_settings).clicked() {
                if let Err(err) = self.config.save() {
                    self.status_note = Some(err);
                } else {
                    self.status_note = None;
                }
            }
            if ui.button(s.revert).clicked() {
                self.config.revert();
                self.sync_dsp_to_audio();
            }
            if ui.button(s.reset_default).clicked() {
                self.config.reset_to_default();
                self.sync_dsp_to_audio();
            }

            if self.config.is_dirty() {
                ui.colored_label(Color32::from_rgb(245, 185, 65), s.unsaved_changes);
            }

            if ui
                .toggle_value(&mut self.startup_enabled, s.start_with_windows)
                .changed()
            {
                if let Err(err) = startup::set_startup_enabled(self.startup_enabled) {
                    self.status_note = Some(err);
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(s.minimize_to_tray).clicked() {
                    self.enter_tray(ctx);
                }
                let total_ms = snap.diagnostics.total_latency_ms();
                ui.label(format!("{total_ms:.1} ms"));
            });
        });
    }

    fn draw_input_meter_card(&mut self, ui: &mut egui::Ui, s: &Strings, snap: &AudioSnapshot) -> bool {
        let mut changed = false;
        ui.group(|ui| {
            ui.horizontal(|ui| {
                ui.strong(s.meter_input_title);
                ui.label(format!("{:.1} dBFS", snap.post_gain_peak_dbfs.max(-60.0)));
                let syl_txt = if snap.post_gain_syllable_dbfs > -100.0 {
                    format!("{}: {:.1} dB", s.speaking_avg, snap.post_gain_syllable_dbfs)
                } else {
                    format!("{}: --", s.speaking_avg)
                };
                ui.label(syl_txt);
                ui.colored_label(Color32::from_rgb(100, 210, 120), s.ideal_speech_zone);
            });
            if draw_input_meter_with_threshold(
                ui,
                self.display_in_peak_db,
                snap.post_gain_syllable_dbfs,
                &mut self.config.active.dsp.expander.threshold_dbfs,
            ) {
                changed = true;
            }
        });
        changed
    }

    fn draw_output_meter_card(&self, ui: &mut egui::Ui, s: &Strings, snap: &AudioSnapshot) {
        ui.group(|ui| {
            ui.horizontal(|ui| {
                ui.strong(s.meter_output_title);
                ui.label(format!("{:.1} dBFS", snap.output_peak_dbfs.max(-60.0)));
                let syl_txt = if snap.output_syllable_dbfs > -100.0 {
                    format!("{}: {:.1} dB", s.speaking_avg, snap.output_syllable_dbfs)
                } else {
                    format!("{}: --", s.speaking_avg)
                };
                ui.label(syl_txt);
                ui.colored_label(Color32::from_rgb(100, 210, 120), s.ideal_output_zone);
                ui.colored_label(Color32::from_rgb(230, 85, 85), s.peak_cap_marker);
                ui.label(format!("{}: {:.1} dB", s.gain_reduction, snap.total_gain_reduction_db));
            });
            draw_output_meter(ui, self.display_out_peak_db, snap.output_syllable_dbfs);
        });
    }

    fn draw_simple_tab(&mut self, ui: &mut egui::Ui, s: &Strings, snap: &AudioSnapshot) {
        // 1. Top Full-Width Bar — Mic Input Level (Post-Gain)
        let mut dsp_changed = self.draw_input_meter_card(ui, s, snap);
        ui.add_space(6.0);

        // 2. Row 2 (50% / 50% Two-Column Split): Left = Gain, Right = Noise Threshold
        ui.columns(2, |cols| {
            // Left Half: Gain (-24.0 to +40.0 dB)
            cols[0].group(|ui| {
                let mut gain_val = self.config.active.dsp.input_gain.gain_db;
                let lbl = ui
                    .horizontal(|ui| {
                        let l = ui.strong(s.gain_label);
                        let formatted = format!("{:+.1} dB", gain_val);
                        if self.clickable_numeric_value(
                            ui,
                            EditableSlider::Gain,
                            &mut gain_val,
                            -24.0,
                            40.0,
                            formatted,
                        ) {
                            self.config.active.dsp.input_gain.gain_db = gain_val;
                            dsp_changed = true;
                        }
                        l
                    })
                    .inner;
                ui.spacing_mut().slider_width = (ui.available_width() - 8.0).max(60.0);
                let resp = ui
                    .add(
                        egui::Slider::new(&mut self.config.active.dsp.input_gain.gain_db, -24.0..=40.0)
                            .show_value(false),
                    )
                    .labelled_by(lbl.id);
                if resp.changed() {
                    dsp_changed = true;
                }
                ui.small(s.gain_hint);
            });

            // Right Half: Noise Threshold (-60.0 to 0.0 dBFS)
            cols[1].group(|ui| {
                let mut thresh_val = self.config.active.dsp.expander.threshold_dbfs;
                let lbl = ui
                    .horizontal(|ui| {
                        let l = ui.strong(s.noise_threshold);
                        let formatted = format!("{:.1} dBFS", thresh_val);
                        if self.clickable_numeric_value(
                            ui,
                            EditableSlider::NoiseThreshold,
                            &mut thresh_val,
                            -60.0,
                            0.0,
                            formatted,
                        ) {
                            self.config.active.dsp.expander.threshold_dbfs = thresh_val;
                            dsp_changed = true;
                        }
                        l
                    })
                    .inner;
                ui.spacing_mut().slider_width = (ui.available_width() - 8.0).max(60.0);
                let resp = ui
                    .add(
                        egui::Slider::new(
                            &mut self.config.active.dsp.expander.threshold_dbfs,
                            -60.0..=0.0,
                        )
                        .show_value(false),
                    )
                    .labelled_by(lbl.id);
                if resp.changed() {
                    dsp_changed = true;
                }
                ui.small(s.noise_threshold_hint);
            });
        });

        ui.add_space(4.0);

        // 3. Row 3 (100% Full Window Width): AI Voice Isolation (0% to 85%) + [ON / OFF] toggle
        ui.group(|ui| {
            let mut vad_pct = self.config.active.dsp.denoise.vad_threshold * 100.0;
            let lbl = ui
                .horizontal(|ui| {
                    let l = ui.strong(s.ai_isolation_label);
                    let formatted = format!("{:.0}%", vad_pct);
                    if self.clickable_numeric_value(
                        ui,
                        EditableSlider::AiIsolation,
                        &mut vad_pct,
                        0.0,
                        85.0,
                        formatted,
                    ) {
                        self.config.active.dsp.denoise.vad_threshold =
                            (vad_pct / 100.0).clamp(0.0, 0.85);
                        dsp_changed = true;
                    }

                    let on = self.config.active.dsp.denoise.enabled;
                    let toggle_label = if on {
                        "AI Isolation: ON"
                    } else {
                        "AI Isolation: OFF"
                    };
                    if ui.selectable_label(on, toggle_label).clicked() {
                        self.config.active.dsp.denoise.enabled = !on;
                        dsp_changed = true;
                    }
                    let lat_text = if self.config.active.dsp.denoise.enabled {
                        "+10.0 ms"
                    } else {
                        "0.0 ms"
                    };
                    ui.label(lat_text);
                    l
                })
                .inner;
            ui.spacing_mut().slider_width = (ui.available_width() - 8.0).max(120.0);
            let resp = ui
                .add(egui::Slider::new(&mut vad_pct, 0.0..=85.0).show_value(false))
                .labelled_by(lbl.id);
            if resp.changed() {
                self.config.active.dsp.denoise.vad_threshold = (vad_pct / 100.0).clamp(0.0, 0.85);
                dsp_changed = true;
            }
            ui.small(s.ai_isolation_hint);
        });

        // 4. Row 4 (100% Full Window Width): Compression (1.5:1 to 6.0:1)
        ui.group(|ui| {
            let mut ratio_val = self.config.active.dsp.compressor.ratio;
            let lbl = ui
                .horizontal(|ui| {
                    let l = ui.strong(s.compression_label);
                    let formatted = format!("{:.1}:1", ratio_val);
                    if self.clickable_numeric_value(
                        ui,
                        EditableSlider::Compression,
                        &mut ratio_val,
                        1.5,
                        6.0,
                        formatted,
                    ) {
                        self.config.active.dsp.compressor.ratio = ratio_val;
                        dsp_changed = true;
                    }
                    l
                })
                .inner;
            ui.spacing_mut().slider_width = (ui.available_width() - 8.0).max(120.0);
            let resp = ui
                .add(
                    egui::Slider::new(&mut self.config.active.dsp.compressor.ratio, 1.5..=6.0)
                        .show_value(false),
                )
                .labelled_by(lbl.id);
            if resp.changed() {
                dsp_changed = true;
            }
            ui.small(s.compression_hint);
        });

        // 5. Row 5 (100% Full Window Width): Soft Knee & Peak Cap (0.0 to 12.0 dB | -1.0 dBFS)
        ui.group(|ui| {
            let mut knee_val = self.config.active.dsp.limiter.knee_db;
            let lbl = ui
                .horizontal(|ui| {
                    let l = ui.strong(s.limiter_label);
                    let formatted = format!("{:.1} dB", knee_val);
                    if self.clickable_numeric_value(
                        ui,
                        EditableSlider::LimiterKnee,
                        &mut knee_val,
                        0.0,
                        12.0,
                        formatted,
                    ) {
                        self.config.active.dsp.limiter.knee_db = knee_val;
                        self.config.active.dsp.compressor.knee_db = knee_val;
                        dsp_changed = true;
                    }
                    ui.label(format!("| {:.1} dBFS", self.config.active.dsp.limiter.ceiling_dbfs));
                    l
                })
                .inner;
            ui.spacing_mut().slider_width = (ui.available_width() - 8.0).max(120.0);
            let resp = ui
                .add(
                    egui::Slider::new(&mut self.config.active.dsp.limiter.knee_db, 0.0..=12.0)
                        .show_value(false),
                )
                .labelled_by(lbl.id);
            if resp.changed() {
                self.config.active.dsp.compressor.knee_db = self.config.active.dsp.limiter.knee_db;
                dsp_changed = true;
            }
            ui.small(s.limiter_hint);
        });

        ui.add_space(6.0);

        // 6. Bottom Full-Width Bar — Final Processed Output
        self.draw_output_meter_card(ui, s, snap);

        if dsp_changed {
            self.sync_dsp_to_audio();
        }
    }

    fn draw_developer_tab(&mut self, ui: &mut egui::Ui, s: &Strings, snap: &AudioSnapshot) {
        // 1. Synthetic Noise Mixer (individual On/Off toggles + perceptual 0-100% slider)
        ui.group(|ui| {
            let mix_lbl = ui.strong(s.dev_noise_mixer);
            ui.horizontal(|ui| {
                ui.toggle_value(&mut self.dev_noise.pc_fan, "PC Fan");
                ui.toggle_value(&mut self.dev_noise.traffic_rumble, "Freeway Rumble");
                ui.toggle_value(&mut self.dev_noise.hum_hiss, "60 Hz Hum + Hiss");
            });
            ui.horizontal(|ui| {
                ui.label(s.dev_noise_volume);
                ui.label(format!("{:.0}%", self.dev_noise.noise_percent));
            });
            ui.spacing_mut().slider_width = (ui.available_width() - 8.0).max(120.0);
            ui.add(
                egui::Slider::new(&mut self.dev_noise.noise_percent, 0.0..=100.0).show_value(false),
            )
            .labelled_by(mix_lbl.id);
        });

        ui.add_space(6.0);

        // 2. WAV Test Bench Deck + Calibrated Tiers (isolated dev_dsp_config)
        ui.group(|ui| {
            let bench_lbl = ui.strong(s.dev_wav_bench);
            ui.horizontal_wrapped(|ui| {
                let selected_name = self
                    .wav_files
                    .get(self.selected_wav_idx)
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("No WAVs found");
                let wav_combo = egui::ComboBox::from_id_salt("dev_wav_combo")
                    .selected_text(selected_name)
                    .width(280.0)
                    .show_ui(ui, |ui| {
                        for (idx, p) in self.wav_files.iter().enumerate() {
                            let label = p
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("clip.wav");
                            if ui.selectable_label(self.selected_wav_idx == idx, label).clicked() {
                                self.selected_wav_idx = idx;
                            }
                        }
                    });
                wav_combo.response.labelled_by(bench_lbl.id);

                for (trim, gain, label) in [
                    (0.0_f32, -12.0_f32, "0 dB (Hot)"),
                    (-12.0, 2.0, "-12 dB (Headset)"),
                    (-24.0, 14.0, "-24 dB (Normal)"),
                    (-36.0, 26.0, "-36 dB (SM58)"),
                ] {
                    if ui
                        .selectable_label((self.dev_input_trim_db - trim).abs() < 0.1, label)
                        .clicked()
                    {
                        self.dev_input_trim_db = trim;
                        self.dev_dsp_config.input_gain.gain_db = gain;
                    }
                }
            });
        });

        ui.add_space(6.0);

        // 3. Test Audio Playback Controls
        ui.group(|ui| {
            ui.horizontal(|ui| {
                if ui.button(s.dev_play_processed).clicked() {
                    if let Some(buf) = self.build_dev_mixed_buffer() {
                        self.audio.play_developer_buffer(buf, true, self.dev_dsp_config);
                    }
                }
                if ui.button(s.dev_play_original).clicked() {
                    if let Some(buf) = self.build_dev_mixed_buffer() {
                        self.audio.play_developer_buffer(buf, false, self.dev_dsp_config);
                    }
                }
                if ui.button(s.dev_stop_test).clicked() {
                    self.audio.stop_developer_playback();
                }
            });
        });

        ui.add_space(6.0);

        // 4. Diagnostics Grid (zero xruns)
        ui.group(|ui| {
            ui.strong(s.dev_diagnostics);
            let d = &snap.diagnostics;
            ui.label(format!(
                "{}: {} — {} Hz / {}-bit ({} {} / {:.2} ms)",
                s.diag_input,
                d.input_device_name,
                d.input_sample_rate,
                d.input_bit_depth,
                d.input_buffer_frames,
                s.diag_frames,
                d.input_buffer_ms,
            ));
            ui.label(format!(
                "{}: {} — {} Hz / {}-bit ({} {} / {:.2} ms)",
                s.diag_output,
                d.output_device_name,
                d.output_sample_rate,
                d.output_bit_depth,
                d.output_buffer_frames,
                s.diag_frames,
                d.output_buffer_ms
            ));
            ui.horizontal(|ui| {
                ui.label(format!(
                    "{}: {:.1} ms | {}: {:.1} ms",
                    s.diag_dsp_latency,
                    d.dsp_latency_ms,
                    s.diag_total_latency,
                    d.total_latency_ms(),
                ));
                ui.colored_label(Color32::from_rgb(100, 210, 120), s.diag_stream_healthy);
            });
        });
    }

    fn draw_bottom_bar(&mut self, ui: &mut egui::Ui, s: &Strings, snap: &AudioSnapshot) {
        ui.horizontal(|ui| {
            let is_rec = snap.recorder_state == RecorderState::Recording;
            let rec_label = if is_rec { s.stop } else { s.record_5s };
            if ui.button(rec_label).clicked() {
                if is_rec {
                    self.audio.stop_recorder();
                } else {
                    self.audio.start_recording_5s();
                }
            }

            let play_enabled = snap.has_recording && !is_rec;
            if ui
                .add_enabled(play_enabled, egui::Button::new(s.play_processed))
                .clicked()
            {
                self.audio.play_recorded_processed();
            }
            if ui
                .add_enabled(play_enabled, egui::Button::new(s.play_raw))
                .clicked()
            {
                self.audio.play_recorded_raw();
            }

            if snap.recorder_state != RecorderState::Idle {
                ui.add(
                    egui::ProgressBar::new(snap.recorder_progress.clamp(0.0, 1.0))
                        .desired_width(220.0)
                        .show_percentage(),
                );
            }
        });
    }

    /// Render the full application UI into `ui` (shared by `eframe::App` and `egui_kittest`).
    pub fn render_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.fonts
            .ensure_font_group(&ctx, self.config.active.language.font_group());
        self.handle_tray_events(&ctx);

        if self.is_hidden_in_tray {
            return;
        }

        self.audio.set_live_monitor(self.effective_monitor_enabled());
        let snap = self.audio.snapshot();
        let dt = ctx.input(|i| i.stable_dt);
        self.display_in_peak_db =
            step_meter_ballistics(self.display_in_peak_db, snap.post_gain_peak_dbfs.max(-60.0), dt);
        self.display_out_peak_db =
            step_meter_ballistics(self.display_out_peak_db, snap.output_peak_dbfs.max(-60.0), dt);
        let s = strings_for(self.config.active.language);

        egui::Panel::top("header_bar").show(ui, |ui| {
            ui.add_space(4.0);
            self.draw_header(ui, &ctx, &s, &snap);
            ui.add_space(4.0);
        });

        egui::Panel::bottom("mic_check_bar").show(ui, |ui| {
            ui.add_space(4.0);
            self.draw_bottom_bar(ui, &s, &snap);
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| match self.active_tab {
                ActiveTab::Simple => self.draw_simple_tab(ui, &s, &snap),
                ActiveTab::Developer => self.draw_developer_tab(ui, &s, &snap),
            });
        });

        // Keep meters smooth at ~30 Hz only while window is visible
        ctx.request_repaint_after(std::time::Duration::from_millis(33));
    }
}

impl eframe::App for MicCleanupApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.render_ui(ui);
    }
}

#[cfg(windows)]
fn trim_process_working_set() {
    use windows_sys::Win32::System::ProcessStatus::EmptyWorkingSet;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    // SAFETY: GetCurrentProcess returns a pseudo-handle valid for the calling process.
    unsafe {
        let proc = GetCurrentProcess();
        let _ = SetProcessWorkingSetSize(proc, usize::MAX, usize::MAX);
        let _ = EmptyWorkingSet(proc);
    }
}

#[cfg(not(windows))]
fn trim_process_working_set() {}

fn buffer_rms_dbfs(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return -120.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let rms = (sum_sq / samples.len() as f64).sqrt() as f32;
    20.0 * rms.max(1e-6).log10()
}

fn db_to_norm(db: f32) -> f32 {
    ((db.clamp(-60.0, 0.0) + 60.0) / 60.0).clamp(0.0, 1.0)
}

fn norm_to_db(norm: f32) -> f32 {
    (norm.clamp(0.0, 1.0) * 60.0) - 60.0
}

fn draw_input_meter_with_threshold(
    ui: &mut egui::Ui,
    peak_dbfs: f32,
    syllable_dbfs: f32,
    threshold_dbfs: &mut f32,
) -> bool {
    let desired = Vec2::new(ui.available_width(), 22.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    painter.rect_filled(rect, 4.0, Color32::from_rgb(28, 30, 36));

    // Green Ideal Speech Zone (-24 to -12 dBFS)
    let x_ideal_l = rect.left() + rect.width() * db_to_norm(-24.0);
    let x_ideal_r = rect.left() + rect.width() * db_to_norm(-12.0);
    painter.rect_filled(
        Rect::from_min_max(Pos2::new(x_ideal_l, rect.top()), Pos2::new(x_ideal_r, rect.bottom())),
        2.0,
        Color32::from_rgba_unmultiplied(60, 180, 90, 65),
    );

    // Live level bar
    let fill_x = rect.left() + rect.width() * db_to_norm(peak_dbfs);
    painter.rect_filled(
        Rect::from_min_max(rect.min, Pos2::new(fill_x, rect.bottom())),
        3.0,
        Color32::from_rgb(80, 200, 120),
    );

    // Thick (4 px) Speech Syllable Level vertical marker
    if syllable_dbfs > -100.0 {
        let syl_x = rect.left() + rect.width() * db_to_norm(syllable_dbfs);
        painter.line_segment(
            [Pos2::new(syl_x, rect.top()), Pos2::new(syl_x, rect.bottom())],
            Stroke::new(4.0, Color32::from_rgb(245, 250, 255)),
        );
    }

    // Thick (4 px) Draggable Noise Threshold handle
    let thresh_x = rect.left() + rect.width() * db_to_norm(*threshold_dbfs);
    painter.line_segment(
        [Pos2::new(thresh_x, rect.top()), Pos2::new(thresh_x, rect.bottom())],
        Stroke::new(4.0, Color32::from_rgb(255, 200, 70)),
    );

    if resp.dragged() || resp.clicked() {
        if let Some(pos) = resp.interact_pointer_pos() {
            let norm = (pos.x - rect.left()) / rect.width().max(1.0);
            *threshold_dbfs = norm_to_db(norm);
            return true;
        }
    }
    false
}

fn draw_output_meter(ui: &mut egui::Ui, peak_dbfs: f32, syllable_dbfs: f32) {
    let desired = Vec2::new(ui.available_width(), 22.0);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter_at(rect);

    painter.rect_filled(rect, 4.0, Color32::from_rgb(28, 30, 36));

    // Green Ideal Output Zone (-12 to -3 dBFS)
    let x_ideal_l = rect.left() + rect.width() * db_to_norm(-12.0);
    let x_ideal_r = rect.left() + rect.width() * db_to_norm(-3.0);
    painter.rect_filled(
        Rect::from_min_max(Pos2::new(x_ideal_l, rect.top()), Pos2::new(x_ideal_r, rect.bottom())),
        2.0,
        Color32::from_rgba_unmultiplied(60, 180, 90, 65),
    );

    // Live output level bar
    let fill_x = rect.left() + rect.width() * db_to_norm(peak_dbfs);
    painter.rect_filled(
        Rect::from_min_max(rect.min, Pos2::new(fill_x, rect.bottom())),
        3.0,
        Color32::from_rgb(95, 175, 240),
    );

    // Thick (4 px) Speech Syllable Level vertical marker
    if syllable_dbfs > -100.0 {
        let syl_x = rect.left() + rect.width() * db_to_norm(syllable_dbfs);
        painter.line_segment(
            [Pos2::new(syl_x, rect.top()), Pos2::new(syl_x, rect.bottom())],
            Stroke::new(4.0, Color32::from_rgb(245, 250, 255)),
        );
    }

    // Red -1.0 dBFS Peak Cap marker
    let cap_x = rect.left() + rect.width() * db_to_norm(-1.0);
    painter.line_segment(
        [Pos2::new(cap_x, rect.top()), Pos2::new(cap_x, rect.bottom())],
        Stroke::new(3.0, Color32::from_rgb(235, 70, 70)),
    );
}

fn discover_wav_files() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("tests").join("audio"));
        }
    }
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("audio"));

    for dir in candidates {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let mut wavs: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("wav"))
                .collect();
            if !wavs.is_empty() {
                wavs.sort();
                return wavs;
            }
        }
    }
    Vec::new()
}

fn load_wav_mono_app(path: &PathBuf) -> Option<(Vec<f32>, u32)> {
    let mut reader = hound::WavReader::open(path).ok()?;
    let spec = reader.spec();
    let channels = spec.channels.max(1) as usize;

    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().filter_map(Result::ok).collect(),
        hound::SampleFormat::Int => {
            let max_val = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .filter_map(Result::ok)
                .map(|s| s as f32 / max_val)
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

    Some((mono, spec.sample_rate))
}

fn resample_linear_app(input: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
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

