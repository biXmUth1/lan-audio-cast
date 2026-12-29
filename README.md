# LAN Audio Cast

**Stream Windows laptop audio over local Wi-Fi to multiple Android, iOS, and browser devices in sub-millisecond NTP phase lock — with hardware latency compensation, seamless output hot-swap, and an analog tape-glide master delay console.**

[![Platform: Windows](https://img.shields.io/badge/Host-Windows%2010%2F11%20(Rust)-08090B?style=flat-square&logo=rust&logoColor=F56322)](#windows-desktop-host)
[![Android: Kotlin + Compose](https://img.shields.io/badge/Android-Kotlin%20%2B%20Compose-08090B?style=flat-square&logo=android&logoColor=F56322)](#android-app-native-low-latency)
[![iOS: SwiftUI + AVAudioEngine](https://img.shields.io/badge/iOS-SwiftUI%20%2B%20AVAudioEngine-08090B?style=flat-square&logo=apple&logoColor=F3F1EC)](#ios-app-native-coreaudio)
[![License: MIT](https://img.shields.io/badge/License-MIT-F56322?style=flat-square)](LICENSE)

---

## Credits & Maintainers

| Role | Developer | Contributions |
| :--- | :--- | :--- |
| **Owner & Main Developer** | **[@biXmUth1](https://github.com/biXmUth1)** | Project creator; Rust WASAPI loopback capture, analog tape-glide delay DSP (Hermite varispeed), 512-pt FFT spectrum analyzer, Axum HTTP/WebSocket streaming server, NTP sync protocol, FFmpeg MP3 encoder, native Windows WebView2 shell & System Tray |
| **Co-Developer** | **[@STJAMI](https://github.com/STJAMI)** | Native Android app (Kotlin, Jetpack Compose, low-latency `AudioTrack` + `AudioTimestamp`), native iOS app (SwiftUI + `AVAudioEngine`), Tactile Obsidian Hardware UI redesign (desktop & web), zero-config UDP LAN discovery, live client hardware telemetry, WASAPI output hot-swap, and 0 ms synced local laptop speaker monitor |

---

## Highlights

- **Native Android & iOS Apps for True Hardware Latency Removal:**
  - Measures real physical DAC & Bluetooth pipeline delay via Android `AudioTrack.getTimestamp(AudioTimestamp)` (`PERFORMANCE_MODE_LOW_LATENCY`) and iOS `AVAudioSession.outputLatency`.
  - Automatically detects output switches (`Speaker` / `Wired` / `USB DAC` / `Bluetooth`), re-anchors the clock, and remembers per-device fine-tune offsets.
  - Runs as a true background media service (`ForegroundService` + `PARTIAL_WAKE_LOCK` + `WIFI_MODE_FULL_LOW_LATENCY` on Android; `UIBackgroundModes: audio` on iOS) so screen-off playback stays rock-solid.
- **Zero-Config LAN Auto-Discovery + Pairing PIN & QR Access Control:**
  - Windows host broadcasts lightweight UDP beacons on port `48291` — native phones discover your laptop in `< 200 ms`.
  - **Require pairing PIN (ON by default):** Protects WebSocket `/ws/audio`, UDP `:48292`, HTTP `/stream.mp3`, and the browser receiver with a 6-digit desktop PIN (or one-tap QR `#pin=` scan), per-IP (`5/60s`) + global (`20/60s`) brute-force rate limits, persistent kicked-device blocking until allowed on desktop, secure per-host token storage (`AndroidKeyStore` AES-256-GCM / iOS Keychain / `HttpOnly; SameSite=Strict` cookie + `Origin` validation), and a **Forget all devices** reset button.
  - **Security Note:** Pairing PIN provides **LAN access control only — it does NOT encrypt audio or control traffic** (local Wi-Fi PCM/UDP/MP3 stays unencrypted for sub-millisecond low-latency playback; use on trusted local networks).
- **0.0 ms Laptop + Phone Sync & Seamless Output Hot-Swap:**
  - **Silent Laptop Mode + Sync Laptop Speakers:** Routes Windows audio through a virtual sink while playing a delayed local WASAPI monitor to your laptop's physical speakers so laptop and phones stay in exact acoustic lockstep with zero echo.
  - **Auto-Follow Output (Direct Loopback):** Switching Windows playback between Laptop Headphones ↔ Laptop Speakers seamlessly hot-swaps WASAPI capture without dropping phones.
  - **10 ms WASAPI Framing & Tunable Sync Buffer:** Configurable `25–800 ms` sync buffer with one-tap presets (`Ultra-low 40ms`, `Balanced 80ms`, `BT / Multi-room 220ms`).
- **Analog Tape-Glide Master Delay (`0–5,000 ms`):**
  - Click-free Hermite cubic varispeed delay line (`Fast`, `Classic`, `Slow`) synchronized across all connected monitors with a 60fps tape-reel & wave-propagation visualizer.
- **Tactile Obsidian Hardware UI:**
  - Unified studio hardware aesthetic across Windows WebView2, web fallback, Android, and iOS with spring-physics micro-interactions (Tap Pill Glide, Toggle Squash, Magnetic Actuator, Button-to-Progress, Velocity-Tilt Faders, Origin-Aware Popovers, Hold-to-Confirm destructive actions, and Liquid Sync Lock Orb).

---

## Architecture

```mermaid
flowchart LR
    subgraph Host["Windows Desktop Host (Rust + WebView2)"]
        WASAPI["WASAPI Capture (10ms PCM + Auto-Follow)"]
        DSP["Tape-Glide Delay + 512-pt FFT"]
        MON["Local Synced Monitor (0ms Laptop Sync)"]
        HTTP["Axum HTTP + WS Server (:8080)"]
        UDP["UDP Discovery Beacon (:48291)"]
        UI["Tactile Obsidian Studio (web/admin.html)"]
        WASAPI --> DSP --> HTTP
        DSP --> MON
        HTTP <--> UI
    end

    subgraph Android["Android App (Kotlin + Compose)"]
        AD["UDP Discovery + Offline QR"]
        AE["AudioTrack LOW_LATENCY + AudioTimestamp"]
        AD --> AE
    end

    subgraph IOS["iOS App (SwiftUI + AVAudioEngine)"]
        ID["UDP Discovery"]
        IE["AVAudioEngine + outputLatency"]
        ID --> IE
    end

    subgraph Web["Browser Fallback (web/listener.html)"]
        WE["Web Audio PLL + NTP + MP3 Fallback"]
    end

    UDP -. "UDP JSON Beacon" .-> AD
    UDP -. "UDP JSON Beacon" .-> ID
    HTTP <-- "16-byte Header + 48kHz PCM + NTP + Telemetry" --> AE
    HTTP <-- "16-byte Header + 48kHz PCM + NTP + Telemetry" --> IE
    HTTP <-- "WS PCM / HTTP MP3" --> WE
```

---

## Quick Start

### Windows Desktop Host

**Prerequisites:** Windows 10/11, [Rust toolchain](https://rustup.rs/) (Edition 2021), WebView2 Runtime (built into Windows 10/11). Optional: `ffmpeg` on `PATH` for MP3 Radio fallback, and a virtual audio output (e.g., *Virtual Speakers for AudioRelay* or *VB-Cable*) for Silent Laptop Mode / 0 ms Synced Laptop Speakers.

```powershell
# Run in development mode (opens native frameless desktop studio)
cargo run

# Build optimized release executable (target\release\lan-audio-cast.exe)
cargo build --release --locked

# Optional headless server mode (no desktop window)
cargo run -- --headless --port 8080 --print-token
```

**Windows Firewall (first-time setup):** If phones on your Wi-Fi cannot reach port `8080`, run the included helper script as Administrator:

```powershell
.\setup-firewall.ps1
```

### Android App (Native Low-Latency)

**Prerequisites:** JDK 21 and Android SDK 36 (`ANDROID_HOME` set).

```powershell
cd clients\android

# Run JVM unit tests & build installable debug APK
.\gradlew.bat testDebugUnitTest assembleDebug

# Install directly to a connected Android phone via USB debugging
adb install -r app\build\outputs\apk\debug\app-debug.apk
```

Open **LAN Audio Cast** on your phone while connected to the same Wi-Fi network — your Windows host appears automatically under **Nearby on Wi-Fi** (or tap **IP / QR** to scan the desktop **Pair phones** QR code).

> **Upgrading from `v0.3.0` on Android:** `v0.3.0` users must uninstall the old app once before installing `v0.4.0`, because `v0.4.0` switches to a permanent release signing key. Future updates from `v0.4.0` onward install in-place via the in-app updater.

### iOS App (Native CoreAudio)

**Prerequisites:** macOS with Xcode 16+ and [XcodeGen](https://github.com/yonaskolb/XcodeGen) (`brew install xcodegen`).

```bash
cd clients/ios
xcodegen generate
open LanAudioCast.xcodeproj
```

Select your physical iPhone or Simulator target and run. Every push touching `clients/ios/**` is also verified automatically via [.github/workflows/ios-build.yml](.github/workflows/ios-build.yml).

### Zero-Install Browser Fallback

Any phone or tablet browser on the same Wi-Fi can scan the QR code in the desktop **Pair phones** popover (or open `http://<LAPTOP-LAN-IP>:8080`) for instant Synced Mode or MP3 Radio playback without installing an app.

---

## Sync & Latency Tuning Guide

| Scenario | Recommended Host Settings |
| :--- | :--- |
| **Laptop speakers + Phone together (0 ms echo)** | Enable **Silent laptop mode** + **Sync laptop speakers (0 ms echo)** (uses a virtual sink + delayed local WASAPI monitor) |
| **Direct loopback without virtual sink** | Disable **Silent laptop mode** (defaults to **Auto-follow Windows default output**) + set **Settings → Ultra-low 40ms** |
| **Phone on Bluetooth earbuds / Multi-room Wi-Fi** | Set **Settings → BT / Multi-room 220ms** so Bluetooth A2DP latency stays inside the sync window; open **Hardware Latency Inspector `(i)`** on the phone to verify `AudioTimestamp` compensation |

---

## Repository Structure

```text
lan-audio-cast/
├── src/
│   ├── main.rs                 # CLI entrypoint, Tokio runtime, shutdown & restore hooks
│   ├── desktop.rs              # Native frameless tao + wry WebView2 shell
│   ├── tray.rs                 # Windows System Tray menu, clipboard & procedural icon
│   ├── audio/
│   │   ├── capture.rs          # 10ms WASAPI loopback/mic capture + default-output hot-swap
│   │   ├── monitor.rs          # Delayed local WASAPI render monitor (0ms laptop+phone sync)
│   │   ├── delay.rs            # Analog tape-glide circular delay line (0–5,000 ms)
│   │   ├── fft.rs              # 512-point Hann-windowed Radix-2 FFT spectrum analyzer
│   │   ├── devices.rs          # Windows Core Audio endpoint enumeration
│   │   └── policy.rs           # Safe default-endpoint switching & emergency speaker restore
│   ├── server/
│   │   ├── mod.rs              # Axum HTTP/WS router, pairing & Origin auth, NTP & kick codes
│   │   ├── auth.rs             # Pairing PIN manager, SHA-256 token hashes, rate limits & blocklist
│   │   ├── discovery.rs        # UDP port 48291 LAN auto-discovery beacon & probe responder
│   │   ├── udp_audio.rs        # UDP port 48292 low-latency 5ms PCM fast-path
│   │   └── network.rs          # LAN interface scoring & SVG QR code generator
│   └── stream/
│       ├── hub.rs              # AppState, broadcast lifecycle, client registry & telemetry
│       └── mp3_encoder.rs      # Shared FFmpeg low-buffer MP3 fallback encoder
├── web/
│   ├── admin.html              # Embedded Tactile Obsidian desktop studio UI
│   └── listener.html           # Embedded Tactile Obsidian mobile browser receiver fallback
├── clients/
│   ├── android/                # Native Kotlin + Jetpack Compose + low-latency AudioTrack app
│   └── ios/                    # Native SwiftUI + AVAudioEngine + XcodeGen iOS app
├── .github/workflows/          # CI checks for Rust (Windows), Android, and iOS (macOS)
└── setup-firewall.ps1          # One-click Windows Defender Firewall rule helper
```

---

## Running Tests

```powershell
# Rust backend, pairing auth, and audio DSP tests (40 tests)
cargo test --locked

# Android protocol, pairing, NTP sync, and ring-buffer unit tests
cd clients\android
.\gradlew.bat testDebugUnitTest
```

---

## License

Licensed under the [MIT License](LICENSE) — Copyright © 2026 **[@biXmUth1](https://github.com/biXmUth1)** and contributors.
