# Changelog

All notable changes to **LAN Audio Cast** are documented in this file.

## [0.3.0] — 2026-12-17

### Added
- **Native Android App (`clients/android/`):** Built with Kotlin, Jetpack Compose, `AudioTrack` (`PERFORMANCE_MODE_LOW_LATENCY`), hardware `AudioTimestamp` latency compensation, `AudioDeviceCallback` per-device calibration profiles, `ForegroundService` (`PARTIAL_WAKE_LOCK` + `WIFI_MODE_FULL_LOW_LATENCY` + `MediaSession`), `WifiManager.MulticastLock` UDP LAN discovery, and offline CameraX + ZXing QR scanner.
- **Native iOS App (`clients/ios/`):** Built with SwiftUI, `AVAudioEngine` + `AVAudioSourceNode`, `AVAudioSession.outputLatency` compensation, BSD UDP LAN discovery, `MPNowPlayingInfoCenter` background audio, XcodeGen manifest, and GitHub Actions macOS build workflow.
- **Zero-Config UDP LAN Discovery (`src/server/discovery.rs`):** Host broadcasts JSON beacons on UDP port `48291` and responds immediately to mobile discovery probes.
- **Client Hardware Telemetry (`src/stream/hub.rs`, `src/server/mod.rs`):** Native Android and iOS clients report device model, active audio route (`Speaker`, `Wired`, `USB DAC`, `Bluetooth`), measured hardware latency, and live phase error to the desktop studio.
- **0.0 ms Synced Local Laptop Monitor (`src/audio/monitor.rs`):** Plays delayed WASAPI audio back to physical laptop speakers while using a virtual sink so laptop and phones stay in exact acoustic lockstep.
- **WASAPI Default-Output Auto-Follow (`src/audio/capture.rs`):** Seamlessly hot-swaps capture when switching Windows playback between headphones, speakers, or Bluetooth without dropping mobile clients.
- **Documentation & CI:** Added `README.md`, `LICENSE` (MIT), `CHANGELOG.md`, `CONTRIBUTING.md`, SHA-256 GitHub Actions CI (`ci.yml`, `ios-build.yml`), and automated GitHub Releases workflow (`release.yml`).
- **In-App Android Auto-Updater (`UpdateSheet.kt`, `AppUpdateManager.kt`):** Checks GitHub Releases API, downloads & verifies APK assets with Button-to-Progress UI, and launches native Android Package Installer via `FileProvider`.
- **4-Layer ~0 ms Multi-Phone Sync Suite:** Added Host Auto Fleet Sync Coordinator (`hub.rs`), zero-deadband PI-PLL + 4-point Hermite cubic resampler (Windows monitor, Android, iOS, Web), UDP `:48292` MTU-safe 5 ms audio fast-path with automatic WebSocket fallback (`udp_audio.rs`), and 2-second opt-in Acoustic Mic Chirp Auto-Calibration (`chirp.rs`, `AcousticCalibrator.kt`).

### Changed
- **Tactile Obsidian Hardware UI Redesign (`web/admin.html`, `web/listener.html`, Android, iOS):** Unified studio hardware visual language with origin-aware popovers, Tap Pill Glide, Toggle Squash, Magnetic Actuator, Button-to-Progress, Velocity-Tilt Faders, Hold-to-Confirm destructive controls, and Liquid Sync Lock Orb.
- **Lower Latency Audio Framing:** Reduced WASAPI chunk duration from `20 ms` to `10 ms`, tightened capture queue cap to `30 ms` with queue-age-compensated timestamps, and lowered sync buffer floor from `120 ms` to `25 ms` (default `80 ms`).

### Fixed
- Fixed GitHub Actions `actions/checkout@v4` failure on SHA-256 Git object repositories via explicit `git init --object-format=sha256` checkout.
- Fixed Android Camera2 padded `rowStride` / `pixelStride` handling in `QrScannerSheet.kt`, exponential reconnect backoff & Main-thread confinement in `AudioCastService.kt` / `CastViewModel.swift`, multi-homed subnet-aware LAN discovery (`discovery.rs`), Web receiver min-latency clamping (`web/listener.html`), MP3 fallback kick cooldown, and all 18 Clippy warnings.
- Eliminated Connected Monitors list flickering in `web/admin.html` via keyed in-place DOM reconciliation.
- Fixed permanent audio freeze on laptop output device switches (`AUDCLNT_E_DEVICE_INVALIDATED`) and cleared zombie sessions cleanly on capture exit.
- Fixed Android/iOS ring buffer silencing when device/Bluetooth hardware latency exceeded host Sync Buffer by clamping gracefully to minimum playable latency.
- Added explicit `{"type":"kicked"}` control message + WebSocket close code `4000` so kicked clients stay disconnected instead of auto-reconnecting.
- Fixed Android battery-exemption banner not dismissing immediately after granting permission by refreshing on `ActivityResult` and `ON_RESUME`.

## [0.2.0] — 2026-12-17

- Initial native Windows desktop application (`tao` + `wry` WebView2 + Windows System Tray), WASAPI loopback capture, Silent Laptop Mode with automatic speaker restoration, analog tape-glide delay DSP, 512-pt FFT 60fps visualizer, multi-phone NTP WebSocket sync, and monochrome theme by `@biXmUth1`.
