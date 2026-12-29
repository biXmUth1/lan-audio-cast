# Changelog

All notable changes to **LAN Audio Cast** are documented in this file.

## [0.4.2] — 2026-12-29

> **Update Note:** **`v0.4.0` and `v0.4.1` Android users can 1-tap update in-place** via **Check for updates** inside the app (or install the APK directly — no uninstall needed). Users still on `v0.3.0` or older must uninstall the old debug-signed app once first.

### Fixed
- **Eliminated `soft_clip(x)` Peak Fold-Back Cliff (`src/audio/capture.rs`):** Replaced the discontinuous `x.tanh()` drop (`0.95 → 0.7398`, `-2.2 dB` rectangular notch on loud peaks above `-0.45 dBFS`) with a strictly monotonic, C¹-continuous soft-knee limiter (`0.95 + 0.05 * ((|x| - 0.95) / 0.05).tanh()`) across UDP, WebSocket, MP3, and local monitor outputs.
- **Eliminated Host Capture Timestamp Wakeup Jitter & Idle-Resume Compression (`src/audio/capture.rs`):** Added a sample-clocked `SampleClockStamper` (`10,000 µs` step per 480-frame chunk with slow `alpha = 0.002` wall-clock discipline clamped to `±50 µs`/chunk and re-anchoring on `|drift| > 40 ms` or device/queue resets), captured a single `Instant::now()` per WASAPI drain pass, and kept idle silence keepalive chunks on the same contiguous timeline.
- **Eliminated Continuous UDP Waveform Chopping on Android & iOS (`RingPcmBuffer.kt`, `AudioSyncEngine.swift`):** Gated packet overlap-trimming behind a sticky `transportHandoffActive` flag so deduplication runs only across actual WebSocket↔UDP transport handoffs (including multi-packet `10 ms → 2×5 ms` transitions) instead of slicing sequential 5 ms UDP packets under minor timestamp jitter.

## [0.4.1] — 2026-12-29

> **Update Note:** **`v0.4.0` Android users can update directly in-place** (tap **Check for updates** inside the app, or install the APK directly — no uninstall needed). Users still on `v0.3.0` or older must uninstall the old debug-signed app once first.

### Fixed
- **Eliminated `200 Hz` "Beep" Stutter During Min-Latency Clamping (`RingPcmBuffer.kt`, `AudioSyncEngine.swift`):** Expanded the adaptive min-latency Wi-Fi jitter cushion from `7.5 ms` to `32 ms`, prevented backward grain-replay snaps across Wi-Fi packet bursts, and replaced the `0 → 1` snap mute-notch with a click-free `4 ms` stereo crossfade.
- **Eliminated Hard-Zero Underrun & UDP Packet-Loss Clicks (`RingPcmBuffer.kt`, `monitor.rs`):** Added smooth exponential underrun decay (`0.98×`) with `4 ms` crossfade recovery (preserving sync lock across brief `<125 ms` Wi-Fi hiccups), `3 ms` packet-loss concealment on dropped UDP packets, and soft-knee limiting above `±30,000` to prevent Hermite cubic inter-sample peak clipping.
- **Eliminated Pixel 8 Pro / Tensor AoC `AudioTimestamp` FM Pitch Warble & FastTrack Underruns (`LowLatencyAudioPlayer.kt`):** Added a 7-sample sliding median + `0.992 / 0.008` locked EMA hardware-latency filter (`HwLatencyFilter`), tightened PI-PLL slew bounds (`0.992×..1.008×`), and increased `AudioTrack` FIFO capacity from `25 ms` to `48 ms` with zero sync penalty.
- **Eliminated Windows Host WASAPI Partial-Chunk Zero-Padding (`src/audio/capture.rs`, `src/audio/mod.rs`):** Enabled `1 ms` Windows multimedia timer resolution (`timeBeginPeriod(1)`) and switched WASAPI capture from wall-clock partial pops to sample-driven contiguous `10 ms` framing with `64`-frame crossfaded overrun protection.
- **Expanded Auto Fleet Sync Wi-Fi/5G Coexistence Cushion (`src/stream/hub.rs`):** Raised automatic fleet sync headroom from `+22 ms` to `+45 ms` (`hw_latency_ms + 0.5*rtt_ms + 45 ms`).

## [0.4.0] — 2026-12-29

> **Important Notice:** **`v0.3.0` Android users must uninstall the old app once before installing `v0.4.0`**, and **real-device testing is still in progress**. Starting with `v0.4.0`, Android release APKs are signed with a permanent release key (previous `v0.3.0` builds used an ephemeral debug key, so Android blocks in-place signature changes). All future updates from `v0.4.0` onward will install in-place via the in-app updater.

### Added
- **Pairing PIN Access Control Across Every Listener Path (`src/server/auth.rs`, `src/server/mod.rs`, `web/`, Android, iOS):**
  - **Require pairing PIN (ON by default):** Protects `/ws/audio`, UDP `:48292`, `/stream.mp3`, and the browser receiver. Note: access control only — LAN audio traffic remains unencrypted for sub-millisecond Wi-Fi sync.
  - **Dual Brute-Force Rate Limiting:** Per-IP (`5` failed attempts / `60 s`) AND global (`20` failed attempts / `60 s` across all IPs) rate limits on `POST /api/pair` returning `429 Too Many Requests` + `Retry-After`.
  - **Persistent Kicked-Device Blocking & Desktop Allow:** Kicking a device revokes its token and blocks both its `device_id` and IP from reconnecting or re-pairing until explicitly **Allowed** on the desktop app (`POST /api/admin/pairing/allow/{id}`).
  - **Remembered Paired Devices + Forget All:** Host persists SHA-256 token hashes (never plaintext) and `host_id` across restarts and IP changes; Android encrypts per-host tokens via `AndroidKeyStore` (`AES/GCM/NoPadding`, 256-bit); iOS uses Keychain (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`); Web listener uses `HttpOnly; SameSite=Strict` cookies (`lac_session`). Desktop **Hold to forget all** revokes all paired devices and rotates the PIN while keeping kicked devices blocked.
  - **QR `#pin=` Auto-Pairing:** Desktop QR codes embed `/#pin=<6digits>` when PIN mode is active so mobile apps and browsers pair automatically without exposing the PIN in HTTP request lines or saved recent-host lists.
  - **Strict `Origin` Header Enforcement on Cookie Auth:** Rejects missing or cross-origin `Origin` / `Sec-Fetch-Site` / `Referer` on cookie-authenticated `/ws/audio`, `/stream.mp3`, and `POST /api/pair` requests (`403 Forbidden`).
  - **Clean Legacy Client Handling (`v0.3.0` and older):** Legacy mobile apps connecting to `/ws/audio` without a token receive an explicit `"please update LAN Audio Cast to v0.4.0+"` notice and disconnect cleanly without receiving audio or UDP access.
- **Full Audit & Hardening (`AUD-01`–`AUD-29`):** Enabled Android R8 code & resource shrinking (`isMinifyEnabled = true`, `isShrinkResources = true`, `proguard-rules.pro`), stateful exact-rational WASAPI resampler, crash-safe virtual-sink speaker restoration marker, ephemeral UDP fallback, WebSocket send timeouts & half-open eviction, HTTPS-only in-app updater checks, Android `AudioFocusRequest` handling, and comprehensive automated tests across Rust and Android.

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
