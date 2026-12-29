# LAN Audio Cast — System Architecture

This document describes the complete architecture of **LAN Audio Cast (`v0.4.0`)**, covering the **Windows Desktop Host**, the **Native Android Receiver App**, the **Embedded Mobile Browser Fallback**, and the **Native iOS Receiver**, including technology stacks, data flow, wire protocols, pairing access control, audio codecs, threading models, and all user-facing features.

---

## 1. High-Level System Overview: Who Sends and Who Receives Audio

- **Audio Sender (Host — Windows 10/11 Desktop App):**
  - Captures system playback audio via **WASAPI Loopback** (or microphone audio via WASAPI Capture) on Windows.
  - Supports two primary capture topologies:
    1. **Silent Laptop Mode (Virtual Sink):** Switches Windows' default playback endpoint (Console, Multimedia, and Communications roles via COM `IPolicyConfig`) to a silent virtual render device (e.g., *Virtual Speakers for AudioRelay*, *VB-Cable*, *Voicemeeter VAIO*), captures its loopback stream, and automatically restores the user's physical speakers on stop, exit, `Ctrl+C`, or panic. Optionally runs a **Local Synced Monitor** (`src/audio/monitor.rs`) that renders the stream back to the laptop's physical speakers delayed by `sync_delay_ms - laptop_wasapi_latency` for `0.0 ms` laptop + phone acoustic lockstep.
    2. **Direct Loopback Mode (Auto-Follow or Fixed Device):** Captures the active physical Windows playback device directly without muting the laptop. In `FollowDefaultRender` mode (default), polls Windows' default playback endpoint every `250 ms` and seamlessly hot-swaps WASAPI capture when the user switches between Laptop Speakers, Wired Headphones, USB DACs, or Bluetooth headsets.
  - Applies **Analog Tape-Glide Master Delay (`0–5,000 ms`)**, **Master Gain (`0–200%`) / Mute**, optional **3-pulse Acoustic Calibration Chirps**, and **512-point FFT visualization**, then broadcasts timestamped `48 kHz` stereo PCM (and optional `192 kbps` MP3 via FFmpeg) over the local Wi-Fi/LAN.
- **Audio Receivers (Clients — Multiple Simultaneous Phones / Browsers):**
  - **Native Android App (`clients/android/`):** Primary low-latency receiver. Discovers the host via UDP `:48291`, synchronizes clocks via WebSocket `/ws/audio` NTP probes, receives `5 ms` MTU-safe PCM packets over **UDP `:48292`** (with automatic fallback to `10 ms` WebSocket binary PCM frames), compensates physical DAC/Bluetooth latency via `AudioTrack.getTimestamp(AudioTimestamp)`, phase-locks playback via a zero-deadband PI-PLL + 4-point Hermite cubic resampler, and reports `1 Hz` hardware telemetry back to the host.
  - **Native iOS App (`clients/ios/`):** SwiftUI + CoreAudio `AVAudioEngine` receiver implementing the same UDP discovery, WebSocket NTP control plane, UDP `:48292` fast-path, `AVAudioSession.outputLatency` compensation, and PI-PLL Hermite resampler.
  - **Browser Receiver Fallback (`web/listener.html`):** Zero-install HTML5/Web Audio API receiver served at `http://<HOST-LAN-IP>:8080/`, supporting both WebSocket NTP-synced PCM playback and unsynced HTTP `/stream.mp3` radio playback.

```mermaid
flowchart LR
    subgraph Desktop["Windows Desktop Host (Rust + WebView2)"]
        WASAPI["WASAPI Capture (10ms s16le 48kHz)"]
        DSP["Tape-Glide Delay + Gain/Soft-Clip + Chirp + 512-pt FFT"]
        HUB["AppState Broadcast Hub (pcm_tx / admin_tx / Fleet Sync)"]
        MON["WASAPI Local Synced Monitor (PI-PLL + Hermite)"]
        FFMPEG["Optional FFmpeg Subprocess (192k CBR MP3)"]
        AXUM["Axum HTTP + WS Server (TCP :8080)"]
        UDPDISC["UDP Discovery Service (UDP :48291)"]
        UDPAUDIO["UDP Audio Fast-Path (UDP :48292, 5ms / 976B)"]
        ADMINUI["Frameless WebView2 Studio (web/admin.html)"]

        WASAPI --> DSP --> HUB
        HUB --> MON
        HUB --> FFMPEG --> AXUM
        HUB --> AXUM
        HUB --> UDPAUDIO
        AXUM <-->|"127.0.0.1 + X-Desktop-Token"| ADMINUI
    end

    subgraph Android["Native Android Receiver (Kotlin + Compose)"]
        ADISC["LanDiscoveryClient (MulticastLock + UDP :48291)"]
        AWS["AudioWebSocketClient (NTP + Control + WS Fallback)"]
        AUDP["AudioUdpClient (LACU Heartbeat + 5ms PCM)"]
        ARING["RingPcmBuffer (PI-PLL + 4-pt Hermite Resampler)"]
        ATRACK["LowLatencyAudioPlayer (AudioTrack LOW_LATENCY + AudioTimestamp)"]
        ACAL["AcousticCalibrator (AudioRecord Matched-Filter Chirp)"]

        ADISC --> AWS
        AWS --> ARING
        AUDP --> ARING
        ARING --> ATRACK
        AWS --> ACAL
    end

    UDPDISC <-->|"JSON Beacon / LAN_AUDIO_CAST_DISCOVER"| ADISC
    AXUM <-->|"WS /ws/audio (NTP, Telemetry, SyncConfig, Kick)"| AWS
    UDPAUDIO -->|"Unicast 16B Header + 240 Stereo Frames"| AUDP
```

---

## 2. Technology Stack

### 2.1 Windows Desktop Host (`C:\dev\lan-audio-cast\`)
- **Language & Runtime:** Rust (Edition 2021), `tokio` `1.x` multi-threaded async runtime.
- **Audio & Windows OS Integration:** `windows` & `windows-core` `0.62` (`IMMDeviceEnumerator`, `IAudioClient`, `IAudioCaptureClient`, `IAudioRenderClient`, COM `IPolicyConfig` vtable for default endpoint switching, Win32 Clipboard & Console attach), `ctrlc` `3.x` signal handling.
- **Desktop Window & System Tray:** `tao` `0.38` native Win32 windowing (frameless custom titlebar with native shadow), `wry` `0.58` Edge WebView2 surface (`%LOCALAPPDATA%\lan-audio-cast\webview`), `tray-icon` `0.28` (`muda` context menu + procedurally rendered `32×32` RGBA status icons).
- **Networking & Serialization:** `axum` `0.8` (HTTP + WebSockets), `tokio::net::UdpSocket`, `local-ip-address` `0.6`, `qrcode` `0.14` (inline SVG generation), `serde` / `serde_json` `1.0`, `bytes` `1.10`, `uuid` `1.16`.
- **Frontend UI (`web/admin.html`, `web/listener.html`):** Zero-dependency single-file HTML5, CSS3 custom properties, 60fps HiDPI Canvas 2D oscilloscope/tape-reel/orb renderers, and Web Audio API (`listener.html`), compiled directly into the Rust binary via `include_str!`.
- **Optional Transcoder:** External `ffmpeg` CLI on `PATH` (`CREATE_NO_WINDOW`) for `192 kbps` CBR MP3 (`libmp3lame`) radio fallback.

### 2.2 Native Android App (`clients/android/`)
- **Build & SDK:** Gradle `9.1.0`, Android Gradle Plugin `9.0.1`, Kotlin `2.3.20` (JVM Toolchain 21), `minSdk = 26` (Android 8.0), `compileSdk = 36`, `targetSdk = 36`.
- **UI Framework:** Jetpack Compose (`compose-bom:2025.05.00`), Material 3, `activity-compose:1.10.1`, `lifecycle-runtime-compose:2.9.0`, custom **Tactile Obsidian Hardware** theme and spring-animated components.
- **Audio & Media:** Android `AudioTrack` (`PERFORMANCE_MODE_LOW_LATENCY`, `AudioTimestamp`), `AudioRecord` (`UNPROCESSED` / `VOICE_RECOGNITION` for 2s acoustic chirp calibration), `AudioManager.AudioDeviceCallback` (`HardwareRouteMonitor`), `AudioFocusRequest`, `MediaPlayer` (MP3 fallback), `androidx.media:media:1.7.0` (`MediaSessionCompat` + media notification), `mediaPlayback` Foreground Service with `PARTIAL_WAKE_LOCK` and `WIFI_MODE_FULL_LOW_LATENCY`.
- **Networking & Storage:** Square `okhttp:4.12.0` (HTTP + WebSocket + GitHub Releases APK download), `java.net.DatagramSocket` + `WifiManager.MulticastLock` (UDP `:48291` discovery and UDP `:48292` audio fast-path), `kotlinx-serialization-json:1.8.1`, `androidx.datastore:datastore-preferences:1.1.7`.
- **Offline QR Scanner & In-App Updater:** `androidx.camera:camera-{core,camera2,lifecycle,view}:1.4.2` + `com.google.zxing:core:3.5.3` (zero Google Play Services dependency); `androidx.core.content.FileProvider` + `REQUEST_INSTALL_PACKAGES` for GitHub Releases in-app updates.

---

## 3. Discovery, Pairing & Connection Lifecycle

1. **Zero-Config UDP LAN Discovery (`UDP :48291`):**
   - **Host (`src/server/discovery.rs`):** Binds `0.0.0.0:48291` (`SO_BROADCAST = true`). Every `1,500 ms`, enumerates active IPv4 LAN interfaces (`score_interface` boosts `192.168.x.x`/`10.x.x.x` Wi-Fi & Ethernet while penalizing WSL, Hyper-V, VirtualBox, Docker, Tailscale, and VPN adapters) and broadcasts an interface-matched JSON beacon to `255.255.255.255:48291` and each interface's `/24` directed broadcast (`a.b.c.255:48291`):
     ```json
     {
       "app": "lan-audio-cast",
       "version": "0.4.0",
       "protocol_version": 2,
       "host_id": "<persistent-uuid>",
       "pin_required": true,
       "host_name": "STUDIO-PC",
       "ip": "192.168.1.14",
       "port": 8080,
       "live": true,
       "sample_rate": 48000,
       "channels": 2
     }
     ```
   - **Active Mobile Probe (`LanDiscoveryClient.kt`):** On the Discover screen, Android acquires `WifiManager.MulticastLock`, binds UDP `48291` (falling back to an ephemeral port), and sends `"LAN_AUDIO_CAST_DISCOVER"` every `1,800 ms` to `255.255.255.255:48291` and interface broadcast addresses. The host immediately replies via unicast with the host interface IP matching the phone's `/24` subnet. If `dto.ip` and UDP `senderIp` are on different `/24` subnets (multi-homed PC), the client prefers the directly routable `senderIp`. Hosts not seen for `> 6.5 s` are pruned.
2. **Pairing PIN, QR Code & Manual IP Pairing:**
   - **Require pairing PIN (ON by default):** Controlled by `PairingManager` (`src/server/auth.rs`) and persisted in `%LOCALAPPDATA%\lan-audio-cast\pairing_state.json`. Generates a fresh 6-digit PIN per session (or on regenerate / Forget All) and stores only SHA-256 `token_hash` digests of issued 256-bit tokens (never plaintext).
   - **QR Code `#pin=` Fragment:** Desktop **Pair phones** popover renders an offline SVG QR code encoding `http://<selected_lan_ip>:<port>/#pin=<6digits>` when PIN mode is ON (or `http://<selected_lan_ip>:<port>` when OFF). The `#pin=` fragment is parsed client-side by `HostUrlParser` / `listener.html` and immediately stripped/kept transient so it never appears in HTTP request lines or saved recent-host lists.
   - **Rate Limits & Persistent Kick-Block:** `POST /api/pair` enforces both a **per-IP failed-attempt limit (`5 / 60s`)** and a **global failed-attempt limit (`20 / 60s`)** across all IPs (`429 Too Many Requests` + `Retry-After`). Kicking a connected monitor revokes its token and adds its `device_id` and canonical IP to the persisted `blocked_devices` list so it cannot reconnect or re-pair until explicitly **Allowed** on the desktop app.
   - **Secure Client Token Storage:** Android encrypts per-`host_id` tokens with `AndroidKeyStore` (`AES/GCM/NoPadding`, 256-bit key, excluded from cloud/device backup); iOS stores tokens in Keychain (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`); Web listener relies exclusively on an `HttpOnly; SameSite=Strict` cookie (`lac_session`). Because tokens are indexed by persistent `host_id` and validated on the host by `token_hash` (updating `last_ip`), paired devices stay remembered across restarts and DHCP/LAN IP changes until **Forget all devices** is triggered.
   - **Cookie `Origin` Validation:** Cookie-authenticated `/ws/audio` requires `Origin` present and matching `Host`; cookie-authenticated `/stream.mp3` validates `Origin`, `Sec-Fetch-Site`, and `Referer` against `Host`; cross-origin `POST /api/pair` requests are rejected (`403 Forbidden`).
   - **Legacy Client Handling (`v0.3.0` and older):** Unauthenticated `/ws/audio` requests from `LanAudioCast-Android/0.[1-3]` or `LanAudioCast-iOS/0.[1-3]` receive a single `{"type":"kicked","code":"update_required","reason":"This host requires a pairing PIN. Please update LAN Audio Cast to v0.4.0+."}` frame + Close `4000` and disconnect immediately with zero audio or UDP access; all other unauthorized requests receive HTTP `401 Unauthorized` before upgrade.
   - **Important Security Boundary — Access Control Only, NOT Encryption:** Pairing PIN prevents unauthorized LAN devices from connecting, listening, or hijacking streams, **but audio and control payloads remain unencrypted (`HTTP`/`WS`/`UDP`)** to preserve sub-millisecond latency and zero TLS certificate friction on home/studio Wi-Fi networks.
3. **Pre-Flight Check, Streaming & Reconnection:**
   - Tapping **Listen** starts `AudioCastService` as a `mediaPlayback` Foreground Service and calls `GET /api/status` (or `/api/status?check_kick=1` on retries).
   - If the host is unreachable or `live == false`, the service enters `PlaybackPhase.RECONNECTING` with exponential backoff (`1.0 s × 1.6^attempt`, capped at `5.0 s`), unless `autoReconnect` is disabled or the host explicitly kicked the client.
   - While live, a `4.0 s` PCM stall watchdog monitors incoming audio frames and triggers clean reconnection if Wi-Fi drops silently without closing the TCP socket.

---

## 4. Wire Protocols, Ports & Audio Codecs

### 4.1 Port Allocation

| Port | Transport | Direction | Purpose |
| :--- | :--- | :--- | :--- |
| **`8080`** *(default, `--port`)* | TCP (HTTP + WS) | Host listens (`0.0.0.0`) | Public `/`, `/api/status`, `/ws/audio`, `/stream.mp3`; loopback-only `/admin`, `/api/admin/*`, `/ws/admin` |
| **`48291`** | UDP | Broadcast & Unicast | Zero-config LAN discovery beacons and `"LAN_AUDIO_CAST_DISCOVER"` probe replies |
| **`48292`** | UDP | Client ↔ Host Unicast | Low-latency `5 ms` MTU-safe PCM fast-path (`LACU` heartbeat / `LACA` ACK / binary PCM frames) |

### 4.2 Audio Codecs & Framing

1. **Primary Synced Codec — Raw Uncompressed PCM (`s16le`):**
   - **Sample Rate:** `48,000 Hz` (`TARGET_SAMPLE_RATE`)
   - **Channels:** `2` (Interleaved Stereo: Left `i16`, Right `i16`)
   - **Bit Depth & Byte Order:** `16-bit` signed integer, **Little-Endian** (`4 bytes` per stereo frame)
   - **Host Capture Chunk:** `10 ms` = `480` stereo frames = `960` `i16` samples = `1,920 bytes` (`1,936 bytes` with 16-byte header over WebSocket `/ws/audio`).
   - **UDP `:48292` Sub-Packet Framing:** Each `10 ms` chunk is split into two `5 ms` datagrams (`240` stereo frames = `960` PCM bytes + `16`-byte header = **`976 bytes`**), staying strictly under standard `1,500`-byte Ethernet/Wi-Fi MTU so zero IP fragmentation occurs.
2. **Binary Audio Frame Layout (Identical on WebSocket Binary & UDP `:48292`):**

   | Byte Offset | Type (Endianness) | Field | Description |
   | :--- | :--- | :--- | :--- |
   | `0..4` | `u32` (LE) | `seq` | Monotonic packet sequence number (wraps `u32`; on UDP `:48292`, `sub_seq = chunk.seq * 2 + {0,1}`) |
   | `4..8` | `u32` (LE) | `sample_rate` | Stream sample rate in Hz (`48000`) |
   | `8..16` | `i64` (LE) | `capture_ts_us` | Host monotonic capture timestamp in microseconds since `server_epoch()` |
   | `16..N` | `[i16; 2 * frames]` (LE) | `pcm_bytes` | Interleaved stereo PCM samples (`L0, R0, L1, R1, ...`) |

3. **Fallback Radio Codec — HTTP MP3 (`GET /stream.mp3`):**
   - `192 kbps` Constant Bitrate (CBR) MPEG-1 Audio Layer III (`audio/mpeg`), encoded by a single shared `ffmpeg` subprocess (`-reservoir 0 -flush_packets 1`) fed from `pcm_tx`. Unsynced high-compatibility fallback.

### 4.3 WebSocket `/ws/audio` Control & Sync Protocol (JSON Text Frames)

- **Client → Host:**
  - `{"type":"sync_ping","t1":<client_monotonic_ms_f64>}` — Sent in a rapid `12 × 60 ms` startup burst, then every `1,000 ms` (plus immediately on route changes).
  - `{"type":"client_telemetry","client_kind":"android_native"|"ios_native"|"web_sync","device_name":"...","output_route":"speaker"|"wired"|"usb"|"bluetooth","output_name":"...","hw_latency_ms":<f32>,"sync_error_ms":<f32>,"rtt_ms":<f32>}` — Sent every `1,000 ms`.
  - `{"type":"udp_fallback"}` — Instructs host to immediately resume WebSocket binary PCM frames if UDP `:48292` fails probe or stalls.
  - `{"type":"request_acoustic_chirp"}` — Requests a 3-pulse calibration sweep on the live broadcast stream.
- **Host → Client:**
  - `{"type":"sync_config","sync_delay_ms":<u32>,"auto_sync_delay":<bool>,"udp_audio_port":48292,"udp_token":"<16-char-hex>"}` — Sent on connect and whenever manual or Auto Fleet Sync updates `sync_delay_ms`.
  - `{"type":"sync_pong","t1":<f64>,"t2":<server_rx_ms_f64>,"t3":<server_tx_ms_f64>,"sync_delay_ms":<u32>}` — Immediate NTP timestamp reply.
  - `{"type":"acoustic_chirp_schedule","request_id":<u64>,"chirp_ts_us":[t0,t1,t2],"sample_rate":48000,"duration_ms":18,"f0_hz":1800,"f1_hz":6200}` (or `{"type":"acoustic_chirp_busy"}`).
  - `{"type":"kicked","reason":"Disconnected by host"}` followed by WebSocket Close frame **`4000` (`kicked_by_host`)** — Stops client playback immediately without auto-reconnecting.

### 4.4 UDP `:48292` Fast-Path Handshake

- Client parses `udp_audio_port` and 64-bit hex `udp_token` from `sync_config`, then sends a `12`-byte Little-Endian registration heartbeat (`"LACU"` + `u64_le(token)`) every `120 ms` until acknowledged, then every `1,500 ms`.
- Host validates `token` against active `/ws/audio` clients, records the client's `SocketAddr`, replies with `"LACA"` + `u64_le(token)` (`12 bytes`), suppresses duplicate binary PCM frames on that client's WebSocket, and unicasts `5 ms` UDP PCM packets while the lease is fresh (`<= 5 s`).
- If the client receives neither `LACA` nor UDP PCM within `650 ms` (or experiences a `> 700 ms` mid-stream UDP gap), it closes the UDP socket and sends `{"type":"udp_fallback"}` over WebSocket.

### 4.5 Desktop Admin Security Boundary

- All `/admin`, `/api/admin/*`, and `/ws/admin` routes sit behind `desktop_only_middleware` (`src/server/mod.rs`), which enforces **both**:
  1. Loopback socket peer IP (`addr.ip().to_canonical().is_loopback()`), blocking all LAN devices from accessing host controls.
  2. Per-process random UUIDv4 token (`X-Desktop-Token` header or `?token=` query string), blocking arbitrary local browser tabs or CSRF attempts from controlling the host.

---

## 5. Multi-Phone Synchronization & Audio DSP Architecture

1. **Clock Synchronization (`NtpClockSync`):**
   - Computes round-trip time $\text{RTT} = (t_4 - t_1) - (t_3 - t_2)$ and clock offset $\theta = \frac{(t_2 - t_1) + (t_3 - t_4)}{2}$ in a rolling 20-sample window (45s expiry).
   - Selects the lowest-RTT cluster (`ceil(N/3)`, up to 6 samples), computes the cluster median to reject asymmetric Wi-Fi spikes, and applies inverse-jitter weighting $w_i = \frac{1}{\text{RTT}_i - \text{RTT}_{\min} + 0.5}$ around the median, locking after 3 valid samples.
2. **Host Auto Fleet Sync Coordinator (`AppState::recompute_fleet_sync_delay`):**
   - Aggregates `hw_latency_ms` and `rtt_ms` across all active synced clients and computes:
     $$\text{fleet\_sync\_delay\_ms} = \text{clamp}\!\left(\max\!\left(\text{floor\_ms},\; \max_{c}\lceil c.\text{hw\_latency\_ms} + 0.5 \cdot c.\text{rtt\_ms} + 22\,\text{ms}\rceil\right),\; 25,\; 800\right)$$
   - Steps up **immediately** when a higher-latency phone or Bluetooth headset joins (so zero devices clamp ahead of the fleet), and uses a **3-second hold + 10 ms deadband** before stepping down.
3. **Hardware Output Timestamping & Zero-Deadband PI-PLL (`LowLatencyAudioPlayer.kt` + `RingPcmBuffer.kt`):**
   - `LowLatencyAudioPlayer` writes `5 ms` (`240`-frame) blocks to a `PERFORMANCE_MODE_LOW_LATENCY` `AudioTrack` on `THREAD_PRIORITY_URGENT_AUDIO` and queries `AudioTrack.getTimestamp(AudioTimestamp)` to measure true frames-in-flight + DAC/Bluetooth presentation delay (`speakerOutputTimeMs = nowMs + hwLatencyMs`).
   - `RingPcmBuffer` computes the exact fractional frame index matching `targetCaptureMs = speakerOutputTimeMs + clockOffsetMs - syncDelayMs - manualOffsetMs`.
   - Hard-snaps with a `3 ms` anti-click linear ramp only on initial lock or `> 26 ms` discontinuity; otherwise tracks continuously via a **zero-deadband Proportional-Integral (PI) controller** (`Kp = 0.0012`, `Ki = 0.00055/s`, integral clamped to `±4000 ppm`, rate clamped to `0.985x..1.015x`) and **4-point Catmull-Rom / Hermite cubic interpolation**, cancelling `±50 ppm` crystal drift to `< 0.2 ms` steady-state error.
4. **2-Second Acoustic Mic Chirp Auto-Calibration (`chirp.rs` + `AcousticCalibrator.kt`):**
   - Injects 3 Hann-windowed logarithmic sweeps (`1.8 kHz → 6.2 kHz`, `18 ms` duration, `220 ms` spacing) with program-audio ducking while Android records `~1.55 s` via `AudioRecord` (`UNPROCESSED` / `VOICE_RECOGNITION`).
   - `ChirpMatchedFilter` runs normalized cross-correlation around the predicted emission times, verifies `SNR` and inter-pulse consistency (`<= 4 ms` spread), and saves the cancelling offset per `route.deviceKey` (`speaker:builtin`, `wired:jack`, `usb:<name>`, `bt:<name>`).

---

## 6. Threading & Concurrency Model

### 6.1 Windows Desktop Host Threads
1. **Main UI Thread (`tao` Event Loop + `wry` WebView2):** Owns the native Win32 window, WebView2 controller, and `TrayIcon`; processes `DesktopEvent` messages (`Ipc`, `TrayClick`, `TrayMenu`, `StatusTick`, `Shutdown`) without blocking.
2. **`desktop-event-bridge` OS Thread (`src/desktop.rs`):** Polls `TrayIconEvent` and `MenuEvent` receivers every `30 ms` and dispatches `StatusTick` every `240 ms` to synchronize tray tooltips/icons and smart-idle visibility flags.
3. **`wasapi-capture` Real-Time OS Thread (`src/audio/capture.rs`):** Initializes MTA COM, drains WASAPI capture packets, runs format conversion, `TapeDelayLine`, gain/soft-clip, chirp mixing, and conditional 50 Hz `AudioAnalyzer` FFT, and publishes `10 ms` `PcmChunk`s into `tokio::sync::broadcast::Sender<PcmChunk>` (`128` slots).
4. **`wasapi-local-monitor` OS Thread (`src/audio/monitor.rs`, optional):** Initializes MTA COM on the physical render endpoint, drains `pcm_tx`, and renders phase-locked audio through `MonitorSyncRing` every `3 ms`.
5. **Tokio Multi-Thread Worker Pool:**
   - Axum HTTP server + per-client `handle_ws_audio`, `stream_mp3_handler`, and `handle_admin_ws` tasks.
   - `spawn_discovery_service` task (UDP `:48291` 1.5s beacon + probe responder).
   - `spawn_udp_audio_service` task (UDP `:48292` heartbeat registry + 5ms sub-packet broadcaster).
   - `spawn_mp3_encoder` tasks (shared `ffmpeg` stdin writer + stdout chunk broadcaster, when `ffmpeg` is available).
   - `spawn_blocking` tasks for COM device enumeration and broadcast start/stop transitions.

### 6.2 Android App Threads & Dispatchers
1. **Main / UI Thread (`Dispatchers.Main.immediate`):** Jetpack Compose UI (`MainActivity`), `AudioCastController` `StateFlow`, `HardwareRouteMonitor` `AudioDeviceCallback`, and `AudioCastService` lifecycle/state machine (`MediaPlayer`, `MediaSessionCompat`, locks, reconnect & 4s stall watchdog timers).
2. **`lan-audio-render` High-Priority Thread (`LowLatencyAudioPlayer.kt`):** Dedicated native Java thread elevated to `Process.THREAD_PRIORITY_URGENT_AUDIO`, executing blocking `5 ms` `AudioTrack.write` calls, `AudioTimestamp` tracking, and `RingPcmBuffer.renderBlock` (lock-guarded microsecond critical section, zero heap allocations in loop).
3. **OkHttp WebSocket Reader & Coroutine IO Pool (`Dispatchers.IO`):**
   - OkHttp reader thread parses binary WebSocket PCM frames and NTP/control JSON frames (`NtpClockSync` is `@Synchronized`).
   - `pingJob` (12-burst + 1s NTP pings) and `telemetryJob` (1s hardware telemetry).
   - `AudioUdpClient` coroutine (blocking `DatagramSocket.receive` with `250 ms` timeout + `LACU` heartbeat child coroutine).
   - `LanDiscoveryClient` coroutine (`MulticastLock` + UDP `48291` receive/probe loop, active only on `DiscoverScreen`).
   - `AcousticCalibrator` (`AudioRecord` 1.55s capture + matched-filter correlation) and `AppUpdateManager` (GitHub API check + streaming `.apk` download).
4. **CameraX Analyzer Single-Thread Executor (`QrScannerSheet.kt`):** Processes `ImageProxy` frames off-main-thread through `YuvLuminanceExtractor` and ZXing `MultiFormatReader`, shut down in `DisposableEffect.onDispose`.

---

## 7. Complete User-Facing Feature Inventory

### 7.1 Windows Desktop Studio (`web/admin.html` + System Tray)
- **Custom Frameless Titlebar:** Drag-to-move, double-click maximize/restore, Minimize, Maximize, Close (hide to tray or quit), live status LED pill (`Standby` / `Live`), and three Origin-Aware Popover triggers (`Audio routing`, `Pair phones`, `Settings`).
- **Live Stage Console:** 60fps Canvas visualizer with **Tap Pill Glide** mode selector (`Both`, `Spectrum`, `Waveform`), L/R stereo RMS + peak-hold VU bars, Master `Mute` toggle, `0–200%` Velocity-Tilt Gain fader, and `100%` unity reset button.
- **Analog Tape-Glide Master Delay (`0–5,000 ms`):** Animated dual tape-reel + wave-pulse propagation canvas, `Fast` / `Classic` / `Slow` glide speed selector, direct numeric `ms` input, live varispeed rate pill (`1.00x Locked` / `Gliding` / `Catching up`), `-10 / -1 / +1 / +10 ms` nudge keycaps, `Reset`, `0–5000 ms` Velocity-Tilt fader, and `0 ms .. 5.0 s` preset pills.
- **Broadcast & Routing Controls:** Magnetic + Button-to-Progress `Start broadcast` / `Stop broadcast` actuator, **Silent laptop mode** Squash Toggle, **Sync laptop speakers (0 ms echo)** Squash Toggle, virtual sink selector, manual loopback/mic device selector (with `Auto-follow Windows default output`), `Refresh devices`, and live active-device / FFmpeg / error status banners.
- **Connected Monitors Panel:** Keyed flicker-free live client cards displaying device name, client badge (`Android App`, `iOS App`, `Web Sync`, `MP3`), active output route (`Speaker`, `Wired`, `USB DAC`, `Bluetooth`), hardware latency (`ms`), phase error (`ms`), and **600 ms Hold-to-Confirm `Hold kick`**.
- **Pair Phones & Studio Settings Popovers:** Adapter-selectable SVG QR code, one-click URL copy, **Minimize to tray on close** toggle, **Auto fleet sync (0 ms multi-phone)** toggle, manual `25–800 ms` Sync Buffer fader + `40ms / 80ms / 220ms` presets, copyable PowerShell Firewall rule command (TCP + UDP `48291,48292`), and **Hold to exit app**.
- **Windows System Tray & CLI:** Left-click to restore/focus window; right-click menu for `Show/Focus`, `Start/Stop Broadcast`, `Copy Phone Listener URL`, and `Quit`; smart-idle mode disables 50 Hz FFT when minimized/hidden; CLI flags `--port <PORT>`, `--headless`, `--print-token`, `--help`.

### 7.2 Native Android App (`clients/android/`)
- **Discover Screen:** Automatic Wi-Fi host radar with machined **Skeleton Handoff** cards, live host status badge, manual refresh button, expandable **IP / QR** manual address bar, offline **CameraX + ZXing QR Scanner** bottom sheet, **Recent hosts** list with **Hold to forget** (swipe tilt micro-interaction), top-bar **Update available** badge, and footer version/update card.
- **Receiver Screen:** Audio-reactive 60fps **Liquid Sync Lock Orb** + morphing **Button-to-Progress** `Listen` / `Lock X/12` / `Stop` hero button, live phase-lock top pill (`Locked ±X.X ms`), **Tap Pill Glide** mode switcher (`Synced native` vs `MP3 radio`), active audio output route card (`Phone speaker`, `Wired headphones`, `USB audio DAC`, `Bluetooth` device name) with live `AudioTimestamp` latency readout, `-150..+150 ms` per-device **Velocity-Tilt Fine-Tune Fader** + `Reset`, **2-second Acoustic Auto-Calibrate** mic sweep button, and phone Volume fader + `Mute` button.
- **Hardware Latency Inspector Sheet:** Live `2×3` telemetry grid (`Hardware sink delay`, `Wi-Fi min RTT`, `Phase error`, `PLL slew rate`, `Fleet/Manual sync buffer`, `UDP/WS transport & underruns`), **Auto hardware latency compensation** Squash Toggle, **Auto-reconnect on Wi-Fi drop** Squash Toggle, **Allow unrestricted background audio** battery optimization exemption card, **Check for app updates** row, and **Hold to reset** saved device calibrations.
- **In-App GitHub Releases Updater Sheet:** Semantic version comparison against `biXmUth1/lan-audio-cast` releases, release notes viewer, **Button-to-Progress** streaming APK download, package archive verification, `ACTION_MANAGE_UNKNOWN_APP_SOURCES` permission round-trip, `FileProvider` native installer launch, and `Skip version` persistence.
- **Background & Lock-Screen Playback:** Persistent media notification with `Stop` action and `MediaSession` lock-screen/headset transport controls, `PARTIAL_WAKE_LOCK`, and `WIFI_MODE_FULL_LOW_LATENCY`.

### 7.3 Browser Fallback (`web/listener.html`) & Native iOS (`clients/ios/`)
- **Browser Receiver (`http://<HOST-IP>:8080`):** Liquid Sync Lock Orb, `Listen`/`Stop` Button-to-Progress, `Synced mode` (Web Audio PLL + NTP + min-latency clamp + 1 Hz telemetry) vs `MP3 radio` Tap Pill Glide switcher, volume/mute fader, `-150..+150 ms` speaker fine-tune fader, live Phase Error / RTT / Sync Buffer grid, silent WAV background keepalive, and `navigator.mediaSession` controls.
- **iOS Receiver (`clients/ios/`):** Discover screen (UDP `:48291` radar + manual IP + Recent hosts with Hold to forget), Receiver screen (Liquid Sync Orb, CoreAudio `Synced native` vs `MP3 radio`, per-route fine-tune fader, volume/mute), Hardware Latency Inspector sheet, UDP `:48292` fast-path, and `MPNowPlayingInfoCenter` background audio.
