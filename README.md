<div align="center">
  <img src="./docs/media/icon.png" alt="Low-Latency Mic Effects Icon" width="128" height="128" />
  <h1>Low-Latency Mic Effects</h1>
  <p><strong>Low-latency, zero-allocation 5-stage real-time microphone DSP engine and desktop app for Windows.</strong></p>

  <p>
    <a href="https://apps.microsoft.com/detail/9P4G2DWS53HV"><img src="https://img.shields.io/badge/Microsoft%20Store-9P4G2DWS53HV-0078d4?style=for-the-badge&logo=microsoft" alt="Microsoft Store" /></a>
    <a href="https://github.com/KeeganHuapaya-Renbarger/egui-low-latency-mic-effects/releases/tag/v1.0.0"><img src="https://img.shields.io/badge/Release-v1.0.0-1f6aa5?style=for-the-badge" alt="Release v1.0.0" /></a>
    <a href="./LICENSE"><img src="https://img.shields.io/badge/License-Apache--2.0-2ea44f?style=for-the-badge" alt="License Apache-2.0" /></a>
    <img src="https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0078d4?style=for-the-badge" alt="Platform Windows 10/11 x64" />
    <img src="https://img.shields.io/badge/Languages-29-6f42c1?style=for-the-badge" alt="Languages 29" />
  </p>
</div>

---

## Mode Showcase

| **Simple Mode (Live Mic Processing)** | **Developer Mode (Diagnostics & Noise Mixer)** |
| :---: | :---: |
| ![Simple Mode](./docs/media/simple-mode.png) | ![Developer Mode](./docs/media/developer-mode.png) |
| 5-row streamlined controls, live input/output meters with Ideal target zones, draggable Noise Threshold handle, and 5-second voice check recorder. | Calibrated input tier presets, synthetic noise generators (`PC Fan`, `Freeway Rumble`, `60 Hz Hum + Hiss`), and pipeline telemetry. |

---

## Key Features

- **5-Stage Zero-Allocation 48 kHz DSP Pipeline:**
  1. **Input Gain & Downward Auto Peak Cap:** `-24.0` to `+40.0 dB` with ~`5 ms` zipper-free ramping and downward-only peak protection above `-12.0 dBFS` (`1.5 ms` attack, `120 ms` / `400 ms` dual release) so sudden close-mic peaks stay smooth without boosting quiet room noise.
  2. **6-Band Downward Expander & Cutoff Gate:** Zero-latency Linkwitz-Riley expander with adjustable Cutoff Threshold gate and deep-voice (`85–130 Hz`) protection.
  3. **RNNoise AI Voice Isolation:** Pure-Rust `nnnoiseless` (`BSD-3-Clause`) with energy-assisted VAD hold and optional zero-latency bypass.
  4. **Dual-Release Mastering Compressor:** Sidechain HPF, adjustable ratio (`1.5:1` to `6.0:1`), and smooth peak/RMS leveling.
  5. **Soft-Knee Brickwall Limiter:** `-1.0 dBFS` safety ceiling with adjustable knee softness.
- **Dual WASAPI Outputs with Backlog Protection:** Routes processed audio to a virtual cable (`Hi-Fi Cable Input` / `CABLE Input`) plus an optional **Live Monitor** output guarded by a `25 ms` SPSC ring-buffer water-level cap.
- **Windows System Tray & Optional Startup:** Includes `--tray` silent boot, working-set RAM trimming when minimized to tray, and an in-app **Start with Windows (Tray)** toggle (default OFF).
- **29-Language Native UI:** Localized across 29 languages with dynamic Windows system font loading.
- **Developer Mode Test Bench:** Includes 41 multilingual WAV test clips (`tests/audio/*.wav`) generated with Kokoro TTS (`Apache-2.0`) and synthetic noise generators for offline testing.
- **Offline & Private:** Local-only processing with configuration stored in `%LOCALAPPDATA%\egui-low-latency-mic-effects\config.json`.

---

## Quickstart

- **Microsoft Store:** [Get Low-Latency Mic Effects on the Microsoft Store](https://apps.microsoft.com/detail/9P4G2DWS53HV) *(goes live after Microsoft Store approval)*
- **Portable GitHub Release (No Install):** Download **`egui-low-latency-mic-effects-v1.0.0-windows-x64.zip`** from the [v1.0.0 Release](https://github.com/KeeganHuapaya-Renbarger/egui-low-latency-mic-effects/releases/tag/v1.0.0) page, extract anywhere on Windows 10/11 (x64), and run `egui-low-latency-mic-effects.exe`.

---

## Building From Source & Packaging

    cargo build --release
    cargo test --release

### Portable GitHub Release (`.zip`)

    powershell -ExecutionPolicy Bypass -File .\scripts\package_release.ps1

Outputs `dist/egui-low-latency-mic-effects-v1.0.0-windows-x64.zip`.

### Microsoft Store Package (`.msix`)

    powershell -ExecutionPolicy Bypass -File .\scripts\package_msix.ps1

Stages the binary, `tests/audio/*.wav`, `msix/AppxManifest.xml`, `msix/Assets/*.png`, `LICENSE`, `THIRD_PARTY_NOTICES.md`, `PRIVACY.md`, and `README.md` into `dist/msix-staging/` and packs `dist/egui-low-latency-mic-effects-v1.0.0-x64.msix` using Windows SDK `makeappx.exe`.

---

## Credits, Privacy & License
- **Creator & Copyright:** Copyright © 2026 **Keegan Huapaya-Renbarger**, licensed under [**Apache-2.0**](./LICENSE).
- **Privacy Policy:** See [**PRIVACY.md**](./PRIVACY.md).
- **RNNoise Port:** `nnnoiseless` (`BSD-3-Clause`).
- **Developer Test Bench Audio:** 41 multilingual WAV clips (`tests/audio/*.wav`) generated with **Kokoro TTS (`Kokoro-82M`)** via [kokoroweb.app](https://kokoroweb.app/) (`Apache-2.0`).
- **Third-Party Libraries:** See [**THIRD_PARTY_NOTICES.md**](./THIRD_PARTY_NOTICES.md).
