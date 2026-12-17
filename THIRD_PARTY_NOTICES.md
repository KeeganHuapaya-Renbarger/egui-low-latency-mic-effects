# Third-Party Notices & Attributions

This project (`egui-low-latency-mic-effects`) is licensed under the Apache License, Version 2.0 (`LICENSE`). It incorporates or depends on the following open-source models, audio fixtures, and libraries:

## Noise Suppression
- **`nnnoiseless` (Xiph RNNoise Rust Port)**
  - License: **BSD-3-Clause**
  - Used for real-time recurrent neural network noise suppression in Stage 3 (`RnNoiseStage`) of the DSP pipeline.

## Developer Diagnostics Test Audio
- **Kokoro TTS (`Kokoro-82M`, via [kokoroweb.app](https://kokoroweb.app/))**
  - License: **Apache-2.0**
  - The 41 multilingual `.wav` speech benchmark files bundled in `tests/audio/` were generated with Kokoro TTS (`Kokoro-82M`) across English, Spanish, Japanese, and French voices (`Bella`, `Emma`, `George`, `Heart`, `Michael`, `Onyx`, `Alex`, `Dora`, `Alpha`, `Kumo`, `Siwis`).

## Core Open-Source Libraries
- **`eframe` / `egui` / `egui_kittest`** (MIT OR Apache-2.0) — Immediate-mode GUI, desktop windowing (DX12 via `wgpu`), and headless UI testing.
- **`cpal`** (Apache-2.0) — Cross-platform low-latency WASAPI audio capture and dual output streams.
- **`ringbuf`** (MIT OR Apache-2.0) — Lock-free single-producer/single-consumer (SPSC) ring buffers for real-time audio routing.
- **`hound`** (Apache-2.0) — WAV reading/writing for test fixtures and audio benchmarks.
- **`serde` / `serde_json`** (MIT OR Apache-2.0) — Local JSON configuration serialization.
- **`tray-icon`** (MIT OR Apache-2.0) — Windows system tray icon and context menu integration.
- **`windows-sys`** (MIT OR Apache-2.0) — Win32 API bindings for working-set RAM trimming and Windows startup registry management.
- **`rustfft`** (MIT OR Apache-2.0) — Fast Fourier Transform used in automated DSP quality tests (dev dependency).
