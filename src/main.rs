#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::{mpsc, Arc, Mutex};

use eframe::egui;
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon as TrayIconImage, MouseButton, TrayIconBuilder, TrayIconEvent};

use egui_low_latency_mic_effects::app::{MicCleanupApp, TrayEvent};
use egui_low_latency_mic_effects::audio::WasapiAudioEngine;
use egui_low_latency_mic_effects::config::ConfigManager;
use egui_low_latency_mic_effects::icon::generate_icon_rgba;

fn main() -> eframe::Result<()> {
    let start_in_tray = std::env::args().any(|a| a == "--tray");
    let cfg_mgr = ConfigManager::load_or_default();
    let win_rgba = generate_icon_rgba(256);
    let tray_rgba = generate_icon_rgba(32);

    // System tray with ONLY two items: Open and Quit
    let tray_menu = Menu::new();
    let open_item = MenuItem::new("Open", true, None);
    let quit_item = MenuItem::new("Quit", true, None);
    let _ = tray_menu.append(&open_item);
    let _ = tray_menu.append(&quit_item);

    let open_id = open_item.id().clone();
    let quit_id = quit_item.id().clone();

    let tray_icon = TrayIconImage::from_rgba(tray_rgba, 32, 32)
        .ok()
        .and_then(|icon| {
            TrayIconBuilder::new()
                .with_menu(Box::new(tray_menu))
                .with_tooltip("egui-low-latency-mic-effects")
                .with_icon(icon)
                .build()
                .ok()
        });

    let (tray_tx, tray_rx) = mpsc::channel();
    let ctx_slot: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));

    // Immediate event-driven tray wake-up so Open & Quit respond instantaneously even when hidden
    {
        let tx = tray_tx.clone();
        let slot = Arc::clone(&ctx_slot);
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            if event.id == open_id {
                let _ = tx.send(TrayEvent::Open);
            } else if event.id == quit_id {
                let _ = tx.send(TrayEvent::Quit);
            }
            if let Ok(guard) = slot.lock() {
                if let Some(ctx) = &*guard {
                    ctx.request_repaint();
                }
            }
        })));
    }
    {
        let tx = tray_tx;
        let slot = Arc::clone(&ctx_slot);
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if matches!(
                event,
                TrayIconEvent::DoubleClick { .. }
                    | TrayIconEvent::Click {
                        button: MouseButton::Left,
                        ..
                    }
            ) {
                let _ = tx.send(TrayEvent::Open);
                if let Ok(guard) = slot.lock() {
                    if let Some(ctx) = &*guard {
                        ctx.request_repaint();
                    }
                }
            }
        }));
    }

    let audio = WasapiAudioEngine::new(
        cfg_mgr.active.input_device.as_deref(),
        cfg_mgr.active.output_device.as_deref(),
        cfg_mgr.active.monitor_device.as_deref(),
        cfg_mgr.active.dsp,
    );

    let win_size = cfg_mgr.active.window_size;
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size(win_size)
        .with_min_inner_size([760.0, 520.0])
        .with_icon(egui::IconData {
            rgba: win_rgba,
            width: 256,
            height: 256,
        });
    if start_in_tray {
        viewport = viewport.with_visible(false);
    }

    let native_options = build_native_options(viewport);

    let res = eframe::run_native(
        "egui-low-latency-mic-effects",
        native_options,
        Box::new(move |cc| {
            if let Ok(mut guard) = ctx_slot.lock() {
                *guard = Some(cc.egui_ctx.clone());
            }
            Ok(Box::new(MicCleanupApp::new_with_tray(
                cc,
                cfg_mgr,
                Box::new(audio),
                Some(tray_rx),
                start_in_tray,
            )))
        }),
    );

    // Clicking X cleanly stops audio streams (via Drop), removes tray icon, and exits completely
    drop(tray_icon);
    res
}

fn build_native_options(viewport: egui::ViewportBuilder) -> eframe::NativeOptions {
    let mut wgpu_options = eframe::egui_wgpu::WgpuConfiguration::default();
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(ref mut setup) = wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12;
    }
    eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        wgpu_options,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_native_options_forces_wgpu_dx12_dx11_without_opengl() {
        let opts = build_native_options(egui::ViewportBuilder::default());
        assert_eq!(opts.renderer, eframe::Renderer::Wgpu);
        match opts.wgpu_options.wgpu_setup {
            eframe::egui_wgpu::WgpuSetup::CreateNew(ref setup) => {
                assert_eq!(
                    setup.instance_descriptor.backends,
                    eframe::wgpu::Backends::DX12
                );
            }
            _ => panic!("expected WgpuSetup::CreateNew"),
        }
    }
}

