use std::sync::{Arc, Mutex};

use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;

use egui_low_latency_mic_effects::app::{
    parse_slider_input, step_meter_ballistics, ActiveTab, MicCleanupApp,
};
use egui_low_latency_mic_effects::audio::{
    cap_ring_buffer_latency, AudioBackend, AudioDiagnostics, AudioSnapshot, RecorderState,
};
use egui_low_latency_mic_effects::config::{AppConfig, ConfigManager};
use egui_low_latency_mic_effects::dsp::limiter::LOOKAHEAD_MS;
use egui_low_latency_mic_effects::dsp::DspConfig;
use egui_low_latency_mic_effects::fonts::FontGroup;
use egui_low_latency_mic_effects::i18n::{strings_for, Language};
use egui_low_latency_mic_effects::icon::generate_icon_rgba;
use egui_low_latency_mic_effects::startup::{
    is_startup_enabled_at_key, set_startup_enabled_at_key,
};

#[derive(Default)]
struct MockAudioState {
    recorder_state: RecorderState,
    bypass_dsp: bool,
    last_config: DspConfig,
    dev_playing: bool,
    dev_play_processed: bool,
    selected_monitor: Option<String>,
    live_monitor_effective: bool,
    has_recording: bool,
}

struct MockAudioBackend {
    state: Arc<Mutex<MockAudioState>>,
}

impl MockAudioBackend {
    fn new() -> (Self, Arc<Mutex<MockAudioState>>) {
        let state = Arc::new(Mutex::new(MockAudioState::default()));
        (Self { state: Arc::clone(&state) }, state)
    }
}

impl AudioBackend for MockAudioBackend {
    fn list_input_devices(&self) -> Vec<String> {
        vec!["FIFINE AM8".to_string(), "Default Mic".to_string()]
    }

    fn list_output_devices(&self) -> Vec<String> {
        vec![
            "Hi-Fi Cable Input".to_string(),
            "CABLE Input".to_string(),
            "Headphones (Realtek)".to_string(),
        ]
    }

    fn select_devices(&mut self, _input: Option<&str>, _output: Option<&str>, monitor: Option<&str>) {
        if let Ok(mut s) = self.state.lock() {
            s.selected_monitor = monitor.map(str::to_string);
        }
    }

    fn update_dsp_config(&mut self, config: DspConfig) {
        if let Ok(mut s) = self.state.lock() {
            s.last_config = config;
        }
    }

    fn set_bypass_dsp(&mut self, bypass: bool) {
        if let Ok(mut s) = self.state.lock() {
            s.bypass_dsp = bypass;
        }
    }

    fn start_recording_5s(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.recorder_state = RecorderState::Recording;
            s.has_recording = true;
        }
    }

    fn stop_recorder(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.recorder_state = RecorderState::Idle;
        }
    }

    fn set_live_monitor(&mut self, enabled: bool) {
        if let Ok(mut s) = self.state.lock() {
            s.live_monitor_effective = enabled;
        }
    }

    fn clear_recorded_samples(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.has_recording = false;
            s.recorder_state = RecorderState::Idle;
            s.dev_playing = false;
        }
    }

    fn play_recorded_processed(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.recorder_state = RecorderState::PlayingProcessed;
        }
    }

    fn play_recorded_raw(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.recorder_state = RecorderState::PlayingRaw;
        }
    }

    fn play_developer_buffer(
        &mut self,
        _samples_48k: Vec<f32>,
        processed: bool,
        _dev_config: DspConfig,
    ) {
        if let Ok(mut s) = self.state.lock() {
            s.dev_playing = true;
            s.dev_play_processed = processed;
        }
    }

    fn stop_developer_playback(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.dev_playing = false;
        }
    }

    fn snapshot(&self) -> AudioSnapshot {
        let s = self.state.lock().unwrap();
        let dsp_latency_ms = if s.bypass_dsp {
            0.0
        } else if s.last_config.denoise.enabled {
            10.0 + LOOKAHEAD_MS
        } else {
            LOOKAHEAD_MS
        };
        AudioSnapshot {
            post_gain_peak_dbfs: -15.0,
            post_gain_rms_dbfs: -18.0,
            post_gain_syllable_dbfs: -16.5,
            output_peak_dbfs: -6.0,
            output_rms_dbfs: -9.0,
            output_syllable_dbfs: -7.5,
            total_gain_reduction_db: 2.5,
            recorder_state: s.recorder_state,
            recorder_progress: 0.4,
            has_recording: s.has_recording || true,
            diagnostics: AudioDiagnostics {
                input_device_name: "FIFINE AM8".to_string(),
                output_device_name: "Hi-Fi Cable Input".to_string(),
                input_sample_rate: 48_000,
                output_sample_rate: 48_000,
                input_bit_depth: 24,
                output_bit_depth: 16,
                input_buffer_frames: 256,
                output_buffer_frames: 256,
                input_buffer_ms: 5.33,
                dsp_latency_ms,
                output_buffer_ms: 5.33,
                stream_healthy: true,
            },
        }
    }
}

#[test]
fn test_config_roundtrip_and_save_revert_reset() {
    let default_cfg = AppConfig::default();
    assert_eq!(default_cfg.window_size, [920.0, 640.0]);
    assert_eq!(default_cfg.language, Language::English);
    assert_eq!(default_cfg.dsp, DspConfig::default());

    let json = serde_json::to_string_pretty(&default_cfg).unwrap();
    let parsed = AppConfig::from_json_str(&json).unwrap();
    assert_eq!(parsed, default_cfg);

    // Corrupt JSON falls back gracefully
    assert!(AppConfig::from_json_str("{invalid json").is_err());

    let mut mgr = ConfigManager::from_config(default_cfg.clone());
    assert!(!mgr.is_dirty());

    mgr.active.dsp.input_gain.gain_db = 22.5;
    assert!(mgr.is_dirty());

    mgr.revert();
    assert!(!mgr.is_dirty());
    assert_eq!(mgr.active.dsp.input_gain.gain_db, 10.0);

    mgr.active.dsp.input_gain.gain_db = 18.0;
    mgr.mark_saved();
    assert!(!mgr.is_dirty());

    mgr.reset_to_default();
    assert!(mgr.is_dirty());
    assert_eq!(mgr.active.dsp, DspConfig::default());
}

#[test]
fn test_i18n_all_29_languages_complete_and_valid() {
    assert_eq!(Language::ALL.len(), 29);

    for &lang in &Language::ALL {
        assert!(!lang.native_name().trim().is_empty());
        let s = strings_for(lang);
        assert!(!s.tab_simple.trim().is_empty());
        assert!(!s.tab_developer.trim().is_empty());
        assert!(!s.save_settings.trim().is_empty());
        assert!(!s.revert.trim().is_empty());
        assert!(!s.reset_default.trim().is_empty());
        assert!(!s.minimize_to_tray.trim().is_empty());
        assert!(!s.record_5s.trim().is_empty());
        assert!(!s.play_processed.trim().is_empty());
        assert!(!s.play_raw.trim().is_empty());
        assert!(!s.gain_label.trim().is_empty());
        assert!(!s.noise_reduction_label.trim().is_empty());
        assert!(!s.ai_isolation_label.trim().is_empty());
        assert!(!s.compression_label.trim().is_empty());
        assert!(!s.limiter_label.trim().is_empty());
    }

    assert_eq!(Language::Japanese.font_group(), FontGroup::Japanese);
    assert_eq!(Language::Korean.font_group(), FontGroup::Korean);
    assert_eq!(
        Language::ChineseSimplified.font_group(),
        FontGroup::SimplifiedChinese
    );
    assert_eq!(
        Language::ChineseTraditional.font_group(),
        FontGroup::TraditionalChinese
    );
    assert_eq!(
        Language::English.font_group(),
        FontGroup::LatinCyrillicGreek
    );
}

#[test]
fn test_egui_headless_tabs_rnnoise_latency_developer_noise_and_recorder() {
    let (backend, mock_state) = MockAudioBackend::new();
    let app = MicCleanupApp::new_for_test(Box::new(backend));
    let mut harness = Harness::new_ui_state(|ui, app| app.render_ui(ui), app);

    // 1. Default tab is Simple, RNNoise is ON (11.5 ms DSP + 10.67 ms buffers = 22.2 ms)
    harness.run();
    assert_eq!(harness.state().active_tab, ActiveTab::Simple);
    assert!(harness.state().config.active.dsp.denoise.enabled);
    harness.get_by_label("22.2 ms");

    // 2. Toggle AI Voice Isolation OFF -> DSP latency drops to 1.5 ms (12.2 ms total)
    harness.get_by_label("AI Isolation: ON").click();
    harness.run();
    assert!(!harness.state().config.active.dsp.denoise.enabled);
    harness.get_by_label("12.2 ms");

    // 3. Bottom Mic Check bar: Record Sample (5s) -> Stop, Play Processed Sample, Play Original Sample
    harness.get_by_label("Record Sample (5s)").click();
    harness.run();
    assert_eq!(
        mock_state.lock().unwrap().recorder_state,
        RecorderState::Recording
    );
    harness.get_by_label("Stop").click();
    harness.run();
    assert_eq!(
        mock_state.lock().unwrap().recorder_state,
        RecorderState::Idle
    );

    harness.get_by_label("Play Processed Sample").click();
    harness.run();
    assert_eq!(
        mock_state.lock().unwrap().recorder_state,
        RecorderState::PlayingProcessed
    );

    harness.get_by_label("Play Original Sample").click();
    harness.run();
    assert_eq!(
        mock_state.lock().unwrap().recorder_state,
        RecorderState::PlayingRaw
    );

    // 4. Switch to Developer tab and toggle all 4 synthetic noise sources ON
    harness.get_by_label("Developer").click();
    harness.run();
    assert_eq!(harness.state().active_tab, ActiveTab::Developer);

    harness.get_by_label("PC Fan").click();
    harness.get_by_label("Freeway Rumble").click();
    harness.get_by_label("60 Hz Hum + Hiss").click();
    harness.run();

    let noise = &harness.state().dev_noise;
    assert!(noise.pc_fan);
    assert!(noise.traffic_rumble);
    assert!(noise.hum_hiss);
}

#[test]
fn test_live_monitor_auto_saves_preserving_unsaved_audio_settings() {
    let tmp_path = std::env::temp_dir().join("egui_mic_cleanup_livemon_test.json");
    let _ = std::fs::remove_file(&tmp_path);

    let mut mgr = ConfigManager::from_path_for_test(tmp_path.clone(), AppConfig::default());
    assert!(mgr.active.live_monitor_enabled);
    mgr.active.dsp.input_gain.gain_db = 22.0; // Unsaved audio edit

    mgr.save_live_monitor_only(false).unwrap();
    assert!(!mgr.active.live_monitor_enabled);
    assert_eq!(mgr.active.dsp.input_gain.gain_db, 22.0);
    assert!(mgr.is_dirty());

    let reloaded = AppConfig::from_json_str(&std::fs::read_to_string(&tmp_path).unwrap()).unwrap();
    assert!(!reloaded.live_monitor_enabled);
    assert_eq!(reloaded.dsp.input_gain.gain_db, 10.0);
    let _ = std::fs::remove_file(&tmp_path);
}

#[test]
fn test_tray_state_mutes_monitor_and_clears_sample() {
    let (backend, mock) = MockAudioBackend::new();
    let app = MicCleanupApp::new_for_test(Box::new(backend));
    let mut harness = Harness::new_ui_state(|ui, app| app.render_ui(ui), app);

    harness.run();
    assert!(mock.lock().unwrap().live_monitor_effective);

    harness.get_by_label("Minimize to Tray").click();
    harness.run();

    let st = mock.lock().unwrap();
    assert!(!st.live_monitor_effective, "Tray must mute Monitor Output");
    assert!(!st.has_recording, "Tray must wipe 5s Mic Check sample");
}

#[test]
fn test_clickable_numeric_input_parsing_and_clamping() {
    assert_eq!(parse_slider_input("8", -12.0, 40.0), Some(8.0));
    assert_eq!(parse_slider_input("8.0", -12.0, 40.0), Some(8.0));
    assert_eq!(parse_slider_input(" 99.5 ", -12.0, 40.0), Some(40.0));
    assert_eq!(parse_slider_input("-100", -12.0, 40.0), Some(-12.0));
    assert_eq!(parse_slider_input("", -12.0, 40.0), None);
    assert_eq!(parse_slider_input("abc", -12.0, 40.0), None);
}

#[test]
fn test_language_auto_save_preserves_unsaved_audio_settings() {
    let tmp_path = std::env::temp_dir().join("egui_mic_cleanup_lang_autosave_test.json");
    let _ = std::fs::remove_file(&tmp_path);

    let mut mgr = ConfigManager::from_path_for_test(tmp_path.clone(), AppConfig::default());
    mgr.active.dsp.input_gain.gain_db = 24.0; // Unsaved audio edit
    assert!(mgr.is_dirty());

    mgr.save_language_only(Language::Japanese).unwrap();
    // Unsaved audio edit must remain active AND dirty!
    assert_eq!(mgr.active.dsp.input_gain.gain_db, 24.0);
    assert!(mgr.is_dirty());

    // Reloading from disk must have Japanese language + original +10.0 dB saved gain
    let reloaded = AppConfig::from_json_str(&std::fs::read_to_string(&tmp_path).unwrap()).unwrap();
    assert_eq!(reloaded.language, Language::Japanese);
    assert_eq!(reloaded.dsp.input_gain.gain_db, 10.0);
    let _ = std::fs::remove_file(&tmp_path);
}

#[test]
fn test_developer_tier_sandbox_does_not_dirty_simple_mode() {
    let (backend, _mock) = MockAudioBackend::new();
    let app = MicCleanupApp::new_for_test(Box::new(backend));
    let mut harness = Harness::new_ui_state(|ui, app| app.render_ui(ui), app);

    harness.get_by_label("Developer").click();
    harness.run();
    harness.get_by_label("-36 dB (SM58)").click();
    harness.run();

    // Developer sandbox changed to +26 dB, Simple Mode stayed at default +10 dB
    assert_eq!(harness.state().dev_dsp_config.input_gain.gain_db, 26.0);
    assert_eq!(harness.state().config.active.dsp.input_gain.gain_db, 10.0);
    assert!(!harness.state().config.is_dirty());
}

#[test]
fn test_i18n_no_english_fallback_on_non_english_gain_hint_and_diagnostics() {
    let en = strings_for(Language::English);
    assert_eq!(en.input_mic, "Input Mic");
    assert_eq!(en.output_cable, "Virtual Output");
    assert_eq!(en.monitor_output, "Monitor (Output Check)");
    for &lang in &Language::ALL {
        let s = strings_for(lang);
        assert!(!s.diag_input.trim().is_empty());
        assert!(!s.diag_output.trim().is_empty());
        assert!(!s.diag_dsp_latency.trim().is_empty());
        assert!(!s.diag_total_latency.trim().is_empty());
        assert!(!s.diag_stream_healthy.trim().is_empty());
        assert!(!s.start_with_windows.trim().is_empty());
        assert!(!s.monitor_muted_duplicate.trim().is_empty());
        if lang != Language::English {
            assert_ne!(
                s.gain_hint, en.gain_hint,
                "Language {:?} still falls back to English gain_hint",
                lang
            );
        } else {
            assert_eq!(s.speaking_avg, "Voice Volume Average");
        }
    }
}

#[test]
fn test_devices_and_smooth_meters_auto_save_preserving_unsaved_audio_settings() {
    let tmp_path = std::env::temp_dir().join("egui_mic_cleanup_devices_autosave_test.json");
    let _ = std::fs::remove_file(&tmp_path);

    let mut mgr = ConfigManager::from_path_for_test(tmp_path.clone(), AppConfig::default());
    assert!(mgr.active.smooth_meters);
    mgr.active.dsp.input_gain.gain_db = 28.0; // Unsaved DSP edit

    mgr.save_devices_only(
        Some("FIFINE AM8".to_string()),
        Some("Hi-Fi Cable Input".to_string()),
        Some("Headphones (Realtek)".to_string()),
    )
    .unwrap();
    mgr.save_smooth_meters_only(false).unwrap();

    assert_eq!(mgr.active.dsp.input_gain.gain_db, 28.0);
    assert!(mgr.is_dirty());

    let reloaded = AppConfig::from_json_str(&std::fs::read_to_string(&tmp_path).unwrap()).unwrap();
    assert_eq!(reloaded.input_device.as_deref(), Some("FIFINE AM8"));
    assert_eq!(reloaded.output_device.as_deref(), Some("Hi-Fi Cable Input"));
    assert_eq!(reloaded.monitor_device.as_deref(), Some("Headphones (Realtek)"));
    assert!(!reloaded.smooth_meters);
    assert_eq!(reloaded.dsp.input_gain.gain_db, 10.0);
    let _ = std::fs::remove_file(&tmp_path);
}

#[test]
fn test_smooth_meter_ballistics_fast_attack_and_smooth_decay() {
    // Attack from -60 to -10 in 33 ms should rise quickly
    let attacked = step_meter_ballistics(-60.0, -10.0, 0.033);
    assert!(attacked > -15.0, "Expected fast attack, got {}", attacked);

    // Decay from -10 to -60 in 33 ms should decay smoothly (~280 ms time constant)
    let decayed = step_meter_ballistics(-10.0, -60.0, 0.033);
    assert!(
        decayed > -25.0 && decayed < -10.5,
        "Expected smooth 280 ms decay, got {}",
        decayed
    );
}

#[test]
fn test_duplicate_output_mutes_monitor_and_shows_badge() {
    let (backend, mock) = MockAudioBackend::new();
    let mut app = MicCleanupApp::new_for_test(Box::new(backend));
    app.config.active.output_device = Some("Hi-Fi Cable Input".to_string());
    app.config.active.monitor_device = Some("Hi-Fi Cable Input".to_string());

    let mut harness = Harness::new_ui_state(|ui, app| app.render_ui(ui), app);
    harness.run();

    assert!(
        !mock.lock().unwrap().live_monitor_effective,
        "Duplicate output device must mute monitor output"
    );
    harness.get_by_label("Monitor Muted: Same as Virtual Output");
}

#[test]
fn test_icon_generator_valid_rgba_all_sizes() {
    for size in [16_u32, 32, 48, 256] {
        let rgba = generate_icon_rgba(size);
        assert_eq!(rgba.len(), (size * size * 4) as usize);
        let non_zero_alpha = rgba.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
        assert!(non_zero_alpha > (size * size / 4) as usize);
    }
    let ico = egui_low_latency_mic_effects::icon::generate_multi_size_ico();
    assert!(ico.len() > 1000);
    let ico_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join("app.ico");
    std::fs::write(&ico_path, &ico).unwrap();
}

#[test]
fn test_output_ring_buffer_prevents_standing_backlog_delay() {
    use ringbuf::traits::{Observer, Producer, Split};
    use ringbuf::HeapRb;

    let (mut prod, mut cons) = HeapRb::<f32>::new(32_768).split();
    // Push 500 ms @ 48 kHz (24,000 samples) without draining
    for i in 0..24_000 {
        let _ = prod.try_push(i as f32);
    }
    let cap_25ms = 48_000 / 40; // 1,200 samples = 25 ms
    cap_ring_buffer_latency(&mut cons, cap_25ms);
    assert!(
        cons.occupied_len() <= cap_25ms,
        "Expected <= {} samples (25 ms), got {}",
        cap_25ms,
        cons.occupied_len()
    );
}

#[test]
fn test_windows_startup_registry_toggle_writes_and_removes_tray_flag() {
    const TEST_SUBKEY: &str = r"Software\egui-low-latency-mic-effects-test\Run";
    let _ = set_startup_enabled_at_key(TEST_SUBKEY, false);
    assert!(!is_startup_enabled_at_key(TEST_SUBKEY));

    set_startup_enabled_at_key(TEST_SUBKEY, true).unwrap();
    assert!(is_startup_enabled_at_key(TEST_SUBKEY));

    set_startup_enabled_at_key(TEST_SUBKEY, false).unwrap();
    assert!(!is_startup_enabled_at_key(TEST_SUBKEY));
}

#[test]
fn test_tray_cli_flag_boots_hidden_with_monitor_muted() {
    let (backend, mock) = MockAudioBackend::new();
    let app = MicCleanupApp::new_for_test_with_tray(Box::new(backend), true);
    let mut harness = Harness::new_ui_state(|ui, app| app.render_ui(ui), app);

    harness.run();
    assert!(harness.state().is_hidden_in_tray);
    assert!(
        !mock.lock().unwrap().live_monitor_effective,
        "--tray boot must mute Monitor Output even when live_monitor_enabled is true"
    );
}

