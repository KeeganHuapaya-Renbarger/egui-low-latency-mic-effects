# Privacy Policy — Low-Latency Mic Effects

**Effective Date:** December 16, 2026
**Publisher / Developer:** Keegan Huapaya-Renbarger
**Application:** Low-Latency Mic Effects (`egui-low-latency-mic-effects`)

## 1. Local On-Device Audio Processing
`Low-Latency Mic Effects` requests microphone access solely to perform real-time, on-device voice processing (input gain, downward peak cap, 6-band noise expansion/gating, RNNoise suppression, compression, and soft-knee limiting) and optional local monitor playback. All audio capture and DSP processing happen strictly in memory on your local device.

## 2. Zero Data Collection or Network Transmission
Keegan Huapaya-Renbarger does **not** collect, store, sell, or transmit any microphone audio, voice recordings, usage telemetry, crash analytics, or personal information over the internet. The application functions offline.

## 3. Local Configuration & Temporary Audio Checks
Your application preferences and device selections are stored exclusively on your local device under `%LOCALAPPDATA%\egui-low-latency-mic-effects\`. Temporary 5-second voice check recordings stay in memory only and are cleared when minimizing to the system tray or closing the app. You can delete the local config folder at any time to remove saved settings.

## 4. Contact
For privacy questions or support, please open an issue at:
https://github.com/KeeganHuapaya-Renbarger/egui-low-latency-mic-effects
