# Third-Party Notices

This project (`egui-low-latency-mic-effects`) is licensed under the Apache License, Version 2.0 (`LICENSE`). It incorporates or bundles the following third-party software and assets:

## 1. Kokoro TTS (`Kokoro-82M`) — Audio Test Fixtures
- **Source:** https://kokoroweb.app/
- **License:** Apache-2.0
- **Usage:** The 41 multilingual `.wav` speech benchmark files bundled in `tests/audio/` were generated with Kokoro TTS (`Kokoro-82M`) across English, Spanish, Japanese, and French voices (`Bella`, `Emma`, `George`, `Heart`, `Michael`, `Onyx`, `Alex`, `Dora`, `Alpha`, `Kumo`, `Siwis`).

## 2. `nnnoiseless` (Xiph RNNoise Rust Port)
- **License:** BSD-3-Clause
- **Usage:** Pure-Rust port of Xiph.Org's RNNoise recurrent neural network noise suppression algorithm, used in Stage 3 (`RnNoiseStage`) of the real-time DSP pipeline.
