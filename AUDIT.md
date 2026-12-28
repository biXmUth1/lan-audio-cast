# LAN Audio Cast — Full System Audit (`AUDIT.md`)

## Baseline Clean Build & Static Analysis Evidence (Phase 2)

- **Rust Desktop Host (`v0.3.0`, Windows x64):**
  - `cargo clean && cargo build --locked`: **Passed** (`8m 54s`, 0 errors, 0 warnings)
  - `cargo build --release --locked`: **Passed** (`8m 21s`, 0 errors, 0 warnings)
  - `cargo clippy --all-targets --locked -- -W clippy::suspicious -W clippy::perf -W clippy::correctness`: **Passed** (0 warnings)
  - `cargo tree -d`: **Flagged duplicate Windows SDK trees** (`windows`/`windows-core` `0.58.0` vs `0.62.2` pulled by `tao`/`wry`, plus unused `axum-macros`)
- **Android Native App (`v0.3.0`, `minSdk 26`, `compileSdk 36`, `targetSdk 36`):**
  - `.\gradlew.bat clean assembleDebug assembleRelease testDebugUnitTest lintDebug --no-daemon`: **Passed** (`10/10` unit tests)
  - **Android Lint (`app/build/reports/lint-results-debug.txt`):** **`0 errors, 37 warnings`** (`WakelockTimeout`, `BatteryLife`, `InsecureBaseConfiguration`, `ModifierParameter` ×4, `UseOfNonLambdaOffsetOverload` ×2, `ObsoleteSdkInt` ×2, `UnusedResources` ×2, `UseKtx` ×4, `AndroidGradlePluginVersion` / `GradleDependency` / `NewerVersionAvailable` ×20)

---

## Audit Issue Ledger (Ordered by Severity)

Status legend:
- `OPEN` — Identified during Phase 2 audit, queued for Phase 3 fix.
- `VERIFIED` — Fixed and verified via automated tests, clean build/linter run, or live execution (with concrete evidence).
- `FIXED-UNTESTED` — Fixed and compiled cleanly, but specific OS/hardware fault path could not be triggered in automated environment.
- `NEEDS-MANUAL-TEST` — Requires physical multi-device/acoustic hardware verification by user.
- `BY-DESIGN` — Intentional architectural tradeoff requiring explicit user approval before changing wire protocol or UI design.

---

### High Severity

#### `AUD-01` — Uncaught `AudioTrack` Low-Latency Build Exception & Silent Render Thread Death on `ERROR_DEAD_OBJECT`
- **Severity:** High
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/audio/LowLatencyAudioPlayer.kt:96-114`, `190-195`
- **Cause:**
  1. `AudioTrack.Builder().setPerformanceMode(PERFORMANCE_MODE_LOW_LATENCY).build()` runs *outside* the `try` block; if an OEM HAL or Bluetooth profile rejects `PERFORMANCE_MODE_LOW_LATENCY` at `48 kHz` (`UnsupportedOperationException`), `lan-audio-render` crashes with an uncaught exception.
  2. In the render loop, `if (written < 0) break` permanently exits the render thread on `AudioTrack.ERROR_DEAD_OBJECT` (`-6`, e.g., Android `audioserver` restart or USB/Bluetooth HAL reset) while WebSocket/UDP packets keep arriving — so `lastPcmFrameMs` keeps updating, the 4s network watchdog never triggers, and the UI stays stuck in `"Locked"` with permanent silence.
- **How to Reproduce:** Force an Android audio HAL route reset / `killall audioserver` during active playback, or run on a device HAL that declines `PERFORMANCE_MODE_LOW_LATENCY` stereo `48 kHz`.
- **Fix:** Move `AudioTrack` creation into a helper with automatic fallback from `PERFORMANCE_MODE_LOW_LATENCY` to `PERFORMANCE_MODE_NONE`; on `ERROR_DEAD_OBJECT` / `ERROR_INVALID_OPERATION`, release and recreate the `AudioTrack` in-place (resetting `totalFramesWritten` and `AudioTimestamp` warm-up), and expose `lastRenderHeartBeatMs` so `AudioCastService`'s watchdog also detects render stalls.
- **Status:** `OPEN`

#### `AUD-02` — Android `AudioFocusRequest` Ignores Phone Calls, Alarms, and Transient Audio Ducking
- **Severity:** High
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/audio/AudioCastService.kt:703-717`
- **Cause:** `AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)` does not attach an `AudioManager.OnAudioFocusChangeListener`. Incoming phone calls (`AUDIOFOCUS_LOSS_TRANSIENT`), navigation prompts (`AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK`), and other music apps (`AUDIOFOCUS_LOSS`) neither mute/pause nor duck LAN Audio Cast, causing laptop audio to play loudly over phone calls.
- **How to Reproduce:** Stream live audio to the Android app and receive a phone call or trigger an assistant/navigation voice prompt.
- **Fix:** Register an `OnAudioFocusChangeListener` on the main looper that mutes output during `AUDIOFOCUS_LOSS_TRANSIENT` (resuming + resyncing cleanly on `AUDIOFOCUS_GAIN`), ducks effective gain to `22%` during `AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK`, and stops playback cleanly on permanent `AUDIOFOCUS_LOSS`.
- **Status:** `OPEN`

#### `AUD-03` — WebSocket-to-UDP `:48292` Handoff Dual-Delivery Causes Startup Audio Duplication & Timestamp Jitter
- **Severity:** High
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/audio/AudioCastService.kt:475-497`, `clients/android/app/src/main/kotlin/com/lanaudiocast/audio/RingPcmBuffer.kt:99-124`, `clients/ios/Sources/CastViewModel.swift:81-88`, `clients/ios/Sources/Audio/AudioSyncEngine.swift:127-130`
- **Cause:** When `AudioUdpClient` activates (`udpActive = true`), `10 ms` binary PCM frames already in flight on the TCP WebSocket socket still arrive at `wsClient.onAudioFrame` interleaved with `5 ms` UDP packets. Because `RingPcmBuffer` resets `lastSeq = null` whenever `lastSourceWasUdp != fromUdp` without checking `captureTsUs` overlap, overlapping audio frames are appended twice and `writeEndCaptureMs` jumps backward and forward.
- **How to Reproduce:** Connect to a live host on Wi-Fi with moderate bufferbloat so 2–4 WebSocket binary frames are queued when `LACA` arrives; observe a brief stutter/double-hit ~150 ms after lock.
- **Fix:** Ignore WebSocket binary PCM frames while `udpClient.isHealthy()` is `true`, and enforce monotonic `captureTsUs` overlap skipping in `RingPcmBuffer` / `AudioSyncEngine` across transport transitions.
- **Status:** `OPEN`

#### `AUD-04` — Out-of-Order UDP `:48292` Packets Are Dropped Instead of Backfilling Unplayed Silence Slots
- **Severity:** High
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/audio/RingPcmBuffer.kt:116-123`, `clients/ios/Sources/Audio/AudioSyncEngine.swift:133-139`, `src/audio/monitor.rs:101-116`
- **Cause:** When UDP packet `N+1` arrives before packet `N`, `delta == 2` writes `240` stereo frames of zeroed silence into slot `N` and advances `lastSeq = N+1`. When packet `N` arrives `< 2 ms` later, `delta > 0x8000_0000L` drops it unconditionally even though slot `N` is still `60+ ms` ahead of `readPosFrames`, producing an avoidable `5 ms` dropout click.
- **How to Reproduce:** Feed out-of-order UDP sequences (`10, 12, 11`) into `RingPcmBuffer.pushChunk` while `syncDelayMs = 80`; read back frames for chunk `11` and observe zeros instead of chunk `11`'s PCM samples.
- **Fix:** When `backSteps = (prevSeq - seq) & 0xFFFF_FFFF` is within `1..MAX_GAP_FILL_CHUNKS`, compute the pre-allocated ring position `writeFrameTotal - (backSteps + 1) * stereoFrames` (or timestamp-aligned offset); if strictly ahead of `ceil(readPosFrames) + 2`, backfill the PCM samples in place without altering `writeFrameTotal` or `lastSeq`.
- **Status:** `OPEN`

#### `AUD-05` — Stateless WASAPI Fallback Resampler Causes Fractional Drift & Packet-Boundary Clicks on Non-48 kHz Devices
- **Severity:** High
- **File & Line:** `src/audio/capture.rs:689-717`
- **Cause:** When a Windows audio driver declines `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM` and operates at `44.1 kHz`, `88.2 kHz`, or `96 kHz`, `resample_stereo_i16` resets `src_pos = 0.0` on every `3–10 ms` WASAPI packet, truncates fractional output frames via integer division `in_frames * 48000 / src_rate` (causing up to `0.46%` pitch/clock drift), and clamps the last sample to `in_frames - 1` instead of interpolating into the next packet.
- **How to Reproduce:** Feed consecutive `3 ms` (`132`-frame) `44.1 kHz` sine-wave packets into `convert_f32_to_stereo_48k` and measure output length (`143` frames instead of `143.67`, losing `224` frames/sec) and boundary derivative spikes.
- **Fix:** Replace stateless per-packet resampling in `capture_loop` with a continuous stateful `StreamResampler` preserving `src_phase: f64` and `last_frame: [f32; 2]` across packets (resetting cleanly on device switch).
- **Status:** `OPEN`

#### `AUD-06` — Abrupt Host Crash or Task-Manager Kill Strands Windows Default Speakers on Silent Virtual Sink
- **Severity:** High
- **File & Line:** `src/audio/policy.rs:106-167`, `src/main.rs:76-105`
- **Cause:** `DefaultEndpointGuard` stores the user's original physical playback endpoint ID only in process memory (`global_restore_slot`). If `lan-audio-cast.exe` is killed via Task Manager (`TerminateProcess`), Windows crashes, or power is lost during Silent Laptop Mode, Windows stays routed to the silent virtual sink. On next app launch, `DefaultEndpointGuard::switch_to` sees `previous == Some(virtual_sink_id)`, records `previous_device_id: None`, and never restores physical speakers on Stop.
- **How to Reproduce:** Start broadcast in Silent Laptop Mode, terminate `lan-audio-cast.exe` with `Stop-Process -Force`, relaunch the app, start and stop broadcast: Windows default audio remains stuck on the virtual sink.
- **Fix:** Persist the original physical render endpoint ID to `%LOCALAPPDATA%\lan-audio-cast\restore_endpoint.txt` before switching to a virtual sink, remove the file upon clean restoration, automatically restore any stale saved physical endpoint at `main()` startup, and ensure `switch_to` falls back to an active non-virtual physical render device if Windows is already pointing at a virtual sink.
- **Status:** `OPEN`

#### `AUD-07` — Release Windows Binary Exits Silently With Zero Feedback When Port `8080` Is Already In Use
- **Severity:** High
- **File & Line:** `src/main.rs:1`, `76-123`
- **Cause:** `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` detaches the console in Release builds. When a user double-clicks `lan-audio-cast.exe` while another instance is already running in the System Tray (or another app occupies port `8080`), `TcpListener::bind` returns `Err(...)` and the process exits silently with no window or error dialog.
- **How to Reproduce:** Launch `target\release\lan-audio-cast.exe`, close window to System Tray, then double-click `target\release\lan-audio-cast.exe` again from Explorer.
- **Fix:** Catch top-level startup errors in `main()` and display a native Win32 `MessageBoxW` alert (`MB_ICONERROR | MB_OK`) when not in `--headless` mode, explaining clearly if LAN Audio Cast is already running in the System Tray / port is in use.
- **Status:** `OPEN`

#### `AUD-08` — Android Foreground Service Lifecycle Crash Paths on API 26–36
- **Severity:** High
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/audio/AudioCastService.kt:96-101`, `222-231`, `885-895`
- **Cause:**
  1. In `onStartCommand(ACTION_START)`, if `EXTRA_IP` is null/blank after `startForegroundService()`, returning `START_NOT_STICKY` without calling `startForeground()` before `stopSelf()` triggers `ForegroundServiceDidNotStartInTimeException`.
  2. `ContextCompat.startForegroundService()` is not wrapped to handle `ForegroundServiceStartNotAllowedException` on Android 12–16 if triggered from a backgrounded state.
  3. `MediaSessionCompat.Callback.onPlay()` calls `startPlaybackInternal(it)` directly without re-entering foreground service state via `AudioCastController.startPlayback`.
- **How to Reproduce:** Deliver an `ACTION_START` intent without extras via `startForegroundService`, or trigger `MediaSession.onPlay()` from a Bluetooth headset button after `stopPlaybackInternal()` detached foreground status.
- **Fix:** Always call `startForegroundSafe(...)` before early `stopSelf()` in `ACTION_START`, wrap `ContextCompat.startForegroundService` in `runCatching` (reporting `PlaybackPhase.ERROR` instead of crashing), and route `MediaSession.Callback.onPlay()` through `AudioCastController.startPlayback(this@AudioCastService, host)`.
- **Status:** `OPEN`

---

### Medium Severity

#### `AUD-09` — Unbounded WebSocket Send Blocking Leaves Ghost Clients & Blocks Host Kick on Half-Open Wi-Fi
- **Severity:** Medium
- **File & Line:** `src/server/mod.rs:384-514`
- **Cause:** `handle_ws_audio` awaits `socket.send(Message::Binary(frame)).await` directly inside the `tokio::select!` loop without a write timeout or periodic server `Ping`. If a phone walks out of Wi-Fi range (half-open TCP socket with full send buffer), `socket.send` stalls for 60–120 seconds, preventing `kick_rx` and `shutdown_rx` from firing and leaving a ghost client in Connected Monitors.
- **How to Reproduce:** Connect a phone in WebSocket mode, disable phone Wi-Fi abruptly (or drop packets via firewall), and observe the client remaining in Connected Monitors and ignoring `Hold kick` until OS TCP retransmit timeout expires.
- **Fix:** Wrap all WebSocket `socket.send(...)` calls in `tokio::time::timeout(Duration::from_secs(4), ...)` and send a periodic `10 s` server `Message::Ping` so dead half-open connections are detected and evicted within seconds.
- **Status:** `OPEN`

#### `AUD-10` — Host Advertises Hardcoded `udp_audio_port: 48292` Even When Port `48292` Fails to Bind
- **Severity:** Medium
- **File & Line:** `src/server/udp_audio.rs:36-46`, `src/server/mod.rs:391`
- **Cause:** If UDP `48292` is already bound (e.g., second host instance on `--port 8081` or port conflict), `spawn_udp_audio_service` exits while `handle_ws_audio` still sends `"udp_audio_port": 48292` to clients, causing phones to probe an unrelated/closed port for `650 ms` on every connect.
- **How to Reproduce:** Bind a dummy UDP socket to `0.0.0.0:48292`, launch `lan-audio-cast --port 8081`, and inspect the `sync_config` JSON frame on `/ws/audio`.
- **Fix:** Fall back to binding an ephemeral UDP port (`0.0.0.0:0`) if `48292` is busy, store the actual bound `AtomicU16` port in `AppState` (`0` if UDP failed completely), and advertise `udp_audio_port` in `sync_config` only when `actual_udp_port > 0` (omitting `null`/0).
- **Status:** `OPEN`

#### `AUD-11` — Unconnected Client UDP Socket Accepts Spoofed LAN Packets & Host Lacks UDP Peer IP Verification
- **Severity:** Medium
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/net/AudioUdpClient.kt:61-104`, `clients/ios/Sources/Net/AudioUdpClient.swift:44-96`, `src/stream/hub.rs:647-657`, `731-754`
- **Cause:**
  1. `AudioUdpClient` binds an unconnected `DatagramSocket` and processes any packet received on its ephemeral port without checking `pkt.address == hostAddr`, allowing another LAN host to inject malformed/spoofed audio packets.
  2. `AppState::refresh_udp_peer` matches `udp_token` without checking `peer.ip().to_canonical() == client_ws_ip` and never prunes expired entries from `kicked_mp3_ips` during new kicks.
- **How to Reproduce:** Send crafted UDP packets from a second LAN IP to the phone's ephemeral UDP port during playback.
- **Fix:** Call `socket.connect(hostAddr, udpPort)` in `AudioUdpClient.kt` (and `connect()` on the BSD UDP socket in `AudioUdpClient.swift`), verify `peer.ip().to_canonical()` matches the registered WebSocket client's IP in `AppState::refresh_udp_peer`, and prune expired (>12s) entries when inserting into `kicked_mp3_ips`.
- **Status:** `OPEN`

#### `AUD-12` — Malformed Binary Frame Crashes `web/listener.html`, `PcmFrameParser` Lacks Rate/Alignment Bounds, and Web Sync Lacks Stall Watchdog
- **Severity:** Medium
- **File & Line:** `web/listener.html:877-1050`, `clients/android/app/src/main/kotlin/com/lanaudiocast/model/Models.kt:104-127`, `clients/ios/Sources/Models.swift:104-135`
- **Cause:**
  1. `new Int16Array(ev.data, 16)` in `web/listener.html:959` throws an uncaught `RangeError` if `ev.data.byteLength` is odd; line `956` uses unsigned `getUint32(12, true)` instead of signed `getInt32(12, true)` for `capture_ts_us`.
  2. `PcmFrameParser` accepts non-4-byte-aligned PCM payloads and arbitrary positive `sampleRate` values (e.g., `1` or `2_000_000_000` Hz).
  3. `web/listener.html` has no 4s PCM stall watchdog (unlike Android/iOS) and leaks its keepalive Blob ObjectURL.
- **How to Reproduce:** Send a 19-byte binary frame or `sampleRate = 1` header to a receiver, or kill the host network interface mid-stream while listening in a mobile browser.
- **Fix:** Require `(byteLen - 16) % 4 == 0` and `sampleRate in 8_000..192_000` across Android, iOS, and Web parsers; use `getInt32(12, true)` in `web/listener.html`; revoke the temporary ObjectURL after load; and add a 4-second PCM stall watchdog in `web/listener.html`.
- **Status:** `OPEN`

#### `AUD-13` — `AcousticCalibrator` Fallback Anchor Skew & Silent Failure on Denied Microphone Permission
- **Severity:** Medium
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/audio/AcousticCalibrator.kt:215-248`, `clients/android/app/src/main/kotlin/com/lanaudiocast/MainActivity.kt:75-81`
- **Cause:**
  1. `AcousticCalibrator` calls `ar.startRecording()`, then awaits `scheduleProvider()` over WebSocket (`20–80 ms` network + capture-tick latency), and *only afterward* records `fallbackStartMs = System.nanoTime() / 1e6` before reading already-buffered mic samples — biasing `fallbackStartMs` late by `20–80 ms` on devices where `AudioRecord.getTimestamp()` is unsupported.
  2. If the user denies `Manifest.permission.RECORD_AUDIO`, `micPermLauncher` silently drops the action with zero UI explanation.
- **How to Reproduce:** Run Acoustic Auto-Calibrate on an Android emulator or device without `AudioRecord.getTimestamp` support, or tap **Deny** on the microphone permission dialog.
- **Fix:** Request the chirp schedule and drain/timestamp `fallbackStartMs` immediately at the first post-schedule mic sample boundary (plus accelerate `findBestPeak` via coarse-to-fine stride search), and display `"Microphone permission is required for acoustic auto-calibration"` when `RECORD_AUDIO` is denied.
- **Status:** `OPEN`

#### `AUD-14` — `setup-firewall.ps1` Opens TCP `8080` Only, Leaving UDP Discovery (`48291`) and UDP Audio (`48292`) Blocked
- **Severity:** Medium
- **File & Line:** `setup-firewall.ps1:1-50`
- **Cause:** `setup-firewall.ps1` was written before UDP `:48291` discovery and UDP `:48292` fast-path audio were added, so running `.\setup-firewall.ps1` on a clean Windows machine leaves inbound UDP probes and UDP heartbeats blocked by Windows Defender Firewall.
- **How to Reproduce:** Run `.\setup-firewall.ps1` on a clean Windows PC with default Private firewall blocking inbound UDP; Android/iOS phones cannot receive probe replies on `48291` or activate UDP `:48292`.
- **Fix:** Update `setup-firewall.ps1` to create (and `-Remove`) both the inbound TCP `$Port` rule and the inbound UDP `48291,48292` rule on the `Private` profile.
- **Status:** `OPEN`

#### `AUD-15` — Android Screen Rotation Loses Idle Receiver Screen, Process Death Shows Empty Host, and Notification Icon Is Non-Monochrome
- **Severity:** Medium
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/MainActivity.kt:119-121`, `clients/android/app/src/main/kotlin/com/lanaudiocast/audio/AudioCastService.kt:875-882`
- **Cause:**
  1. `var onReceiverScreen by remember { ... }` resets on Activity recreation (screen rotation) whenever `phase == IDLE` or `ERROR`.
  2. After background process death, if `ReceiverScreen` is restored while `AudioCastController.state.value.host` is `null`, the UI displays `"No host selected"` with an inert `Listen` button.
  3. `NotificationCompat.Builder.setSmallIcon(R.drawable.ic_launcher_foreground)` uses a `108dp` two-color adaptive icon foreground instead of a `24dp` white monochrome status-bar vector drawable.
- **How to Reproduce:** Tap a discovered host (without pressing Listen) and rotate the phone; observe navigation jumping back to `DiscoverScreen`. Start playback and inspect the status-bar notification icon on Android 12–16.
- **Fix:** Use `rememberSaveable` for `onReceiverScreen` + `selectedHostKey` (re-hydrating from `recentHosts` or returning cleanly to `DiscoverScreen` if unavailable after process death), and add a crisp `24dp` monochrome `res/drawable/ic_stat_cast.xml` for `NotificationCompat.setSmallIcon`.
- **Status:** `OPEN`

#### `AUD-16` — In-App Updater Lacks HTTPS Scheme Enforcement, Concurrency Mutex, ProGuard Rules, and Strict GitHub Cleartext Block
- **Severity:** Medium
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/update/AppUpdateManager.kt:105-290`, `clients/android/app/src/main/res/xml/network_security_config.xml:1-5`, `clients/android/app/build.gradle.kts:31-35`
- **Cause:**
  1. `GitHubReleaseParser` and `downloadAndInstall` do not enforce `https://` on `apkDownloadUrl`, and `network_security_config.xml` sets global `cleartextTrafficPermitted="true"` without pinning `cleartextTrafficPermitted="false"` on `github.com` / `githubusercontent.com`.
  2. Concurrent `checkForUpdates` / `downloadAndInstall` calls are not serialized via a `Mutex`, `lastCheckedAtMs` is non-volatile, and `launchInstaller` swallows `startActivity` errors silently.
  3. `clients/android/app/proguard-rules.pro` is referenced in `build.gradle.kts` (`line 33`) but missing from the repository.
- **How to Reproduce:** Trigger concurrent update checks, inspect `network_security_config.xml` (flagged by Android Lint `InsecureBaseConfiguration`), or enable R8 minification without `proguard-rules.pro`.
- **Fix:** Enforce `https://` URLs in `AppUpdateManager`, pin `cleartextTrafficPermitted="false"` for `github.com`, `api.github.com`, and `githubusercontent.com` in `network_security_config.xml`, guard `AppUpdateManager` operations with a `Mutex` + `@Volatile`, report installer errors in `UpdateUiState.Error`, and add `clients/android/app/proguard-rules.pro`.
- **Status:** `OPEN`

#### `AUD-17` — Case-Sensitive URL Scheme Parsing & Unvalidated IPv4 Octets in `HostUrlParser` and `/api/admin/qr`
- **Severity:** Medium
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/model/Models.kt:130-170`, `src/server/mod.rs:647-658`
- **Cause:**
  1. `HostUrlParser.parse` in Kotlin uses case-sensitive `.removePrefix("http://")`, returning `null` for uppercase `"HTTP://192.168.1.14:8080"`, and accepts invalid numeric IPv4 strings like `"999.999.999.999"` or `"192.168.1"`.
  2. `admin_get_qr` in `src/server/mod.rs` formats `query.ip` into `http://{}:{}` without validating that `ip` is a valid IP address or safe hostname.
- **How to Reproduce:** Enter `HTTP://192.168.1.14:8080` or `999.999.999.999` in Android's manual IP bar.
- **Fix:** Strip URL schemes case-insensitively, validate 4-octet `0..255` bounds on numeric IPv4 literals (and support bracketed/valid hostnames cleanly) in `HostUrlParser.parse`, and validate `query.ip` in `admin_get_qr` (returning `400 Bad Request` on invalid host input).
- **Status:** `OPEN`

#### `AUD-18` — Desktop Popover Vertical Clipping on Small/High-DPI Windows, Stale Adapter List, Stuck Kick Button, and Tray Label
- **Severity:** Medium
- **File & Line:** `web/admin.html:752-773`, `1329-1345`, `1618-1623`, `1776-1781`, `src/tray.rs:63-67`, `74`
- **Cause:**
  1. `.popover-sheet` has fixed `top: 56px` with no `max-height` or `overflow-y: auto`; at minimum window height (`660px`) or `150%` Windows DPI scaling, the bottom controls of `Studio settings` (`Copy command` and `Hold to exit app`) are clipped off-screen.
  2. Opening `Pair phones` does not refresh `loadState()` if the laptop changed Wi-Fi networks or enabled Mobile Hotspot after startup, and `ipSelect` change lacks `try/catch`.
  3. `kickBtn.disabled = true` is never reset if `apiFetch` rejects.
  4. System Tray menu item hardcodes `"Start Broadcast (Silent Mode)"` even on clean machines with no virtual sink (where clicking it actually starts Direct Loopback).
- **How to Reproduce:** Resize the Windows desktop app to `920×660`, open **Settings**, and attempt to reach **Hold to exit app**.
- **Fix:** Add `max-height: calc(100vh - 68px); overflow-y: auto;` to `.popover-sheet`, refresh host adapter state when opening `Pair phones`, wrap `ipSelect` and `Hold kick` network calls in `try/finally`, and update the System Tray toggle label cleanly.
- **Status:** `OPEN`

---

### Low Severity

#### `AUD-19` — Unbounded `WakeLock.acquire()` Without Safety Timeout (`WakelockTimeout`)
- **Severity:** Low
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/audio/AudioCastService.kt:748`
- **Cause:** Flagged by Android Lint (`WakelockTimeout`, priority 9): `wakeLock?.acquire()` holds the partial CPU wake lock with no upper-bound timeout.
- **How to Reproduce:** Run `.\gradlew.bat lintDebug` and inspect `AudioCastService.kt:748`.
- **Fix:** Acquire the `WakeLock` with a generous `4-hour` safety timeout (`4 * 60 * 60 * 1000L`) and refresh the lease periodically inside `watchdogJob` while actively streaming so multi-hour sessions never drop while guaranteeing OS cleanup if orphaned.
- **Status:** `OPEN`

#### `AUD-20` — Android/iOS UI & Compose Lint Polish (`Lock X/8` Mismatch, Manual IP Go Button, Header Wrapping, Lambda `Modifier.offset`)
- **Severity:** Low
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/ui/components/TactileComponents.kt:155, 177, 199, 290, 444, 482, 591-646, 680`, `clients/android/app/src/main/kotlin/com/lanaudiocast/ui/screens/DiscoverScreen.kt:118-179`, `clients/android/app/src/main/kotlin/com/lanaudiocast/ui/screens/ReceiverScreen.kt:602, 689`, `clients/ios/Sources/UI/TactileControls.swift:111, 174`
- **Cause:**
  1. `LiquidSyncHeroControl` still renders `Lock X/8` (and `/ 8f` progress) while the NTP burst and top badge use `12` samples (`Locking X/12`).
  2. `SearchExpandBar` on Android has no tappable submit/connect icon after pasting an IP when the soft keyboard is dismissed.
  3. `DiscoverScreen` top bar lacks `maxLines = 1` / `TextOverflow.Ellipsis`, causing wrapping on narrow `360dp` screens when an `Update vX.Y.Z` pill is visible.
  4. Compose Lint flags state-backed `.offset(x = thumbOffset)` / `.offset(x = pillOffset)` (`UseOfNonLambdaOffsetOverload`), `modifier` parameter ordering (`ModifierParameter`), and `Uri.parse` (`UseKtx`).
- **How to Reproduce:** Run `.\gradlew.bat lintDebug`, paste an IP into `SearchExpandBar` and close the keyboard, or inspect `LOCKING_CLOCK` hero button vs top badge.
- **Fix:** Align `LiquidSyncHeroControl` to `12` lock samples on Android & iOS, add a tappable `"Connect"` arrow button in `SearchExpandBar` when `query.isNotEmpty()`, make `DiscoverScreen` header single-line adaptive, switch `SquashToggle` and `GlidingPillSegmentedControl` to lambda `.offset { IntOffset(...) }`, reorder optional `modifier` parameters first, and use `.toUri()`.
- **Status:** `OPEN`

#### `AUD-21` — Unwired Android Backup Rules & Obsolete `v26` Resource / SDK Checks (`UnusedResources`, `ObsoleteSdkInt`)
- **Severity:** Low
- **File & Line:** `clients/android/app/src/main/AndroidManifest.xml:21-30`, `clients/android/app/src/main/res/xml/backup_rules.xml`, `clients/android/app/src/main/res/xml/data_extraction_rules.xml`, `clients/android/app/src/main/res/mipmap-anydpi-v26/`, `clients/android/app/src/main/kotlin/com/lanaudiocast/update/AppUpdateManager.kt:262`
- **Cause:** `backup_rules.xml` and `data_extraction_rules.xml` exist with commented-out template content and are never referenced in `AndroidManifest.xml` (`UnusedResources`); `mipmap-anydpi-v26` and `SDK_INT >= VERSION_CODES.O` are redundant because `minSdk = 26` (`ObsoleteSdkInt`).
- **How to Reproduce:** Run `.\gradlew.bat lintDebug`.
- **Fix:** Configure `backup_rules.xml` and `data_extraction_rules.xml` to back up DataStore preferences (`datastore/`) while excluding temporary APK cache, wire `android:fullBackupContent` and `android:dataExtractionRules` in `AndroidManifest.xml`, move `mipmap-anydpi-v26` into `mipmap-anydpi`, and remove redundant `SDK_INT >= O` checks.
- **Status:** `OPEN`

#### `AUD-22` — Duplicate Rust `windows` SDK Crates, Unused Dependencies, and Deprecated `setup-java@v4` CI Action
- **Severity:** Low
- **File & Line:** `Cargo.toml:9, 27-43`, `clients/android/app/build.gradle.kts:56, 60`, `clients/android/gradle/libs.versions.toml`, `.github/workflows/ci.yml`, `.github/workflows/release.yml`
- **Cause:**
  1. `Cargo.toml` depends on `windows = "0.58"` / `windows-core = "0.58"` while `tao 0.38` and `wry 0.58` pull `windows 0.62.2`, compiling two full copies of the Windows crate tree, and `axum` enables the unused `"macros"` feature.
  2. `clients/android/app/build.gradle.kts` includes unused `androidx.lifecycle.viewmodel.compose` and ships unused `androidx.compose.ui.tooling.preview` in `implementation` instead of `debugImplementation`.
  3. `.github/workflows/ci.yml` and `release.yml` use `actions/setup-java@v4` (emitting Node.js 20 deprecation warnings on GitHub Actions).
- **How to Reproduce:** Run `cargo tree -d`, inspect imports across `clients/android/`, and view GitHub Actions run annotations.
- **Fix:** Upgrade `windows` and `windows-core` to `0.62` in `Cargo.toml`, drop unused `"macros"` from `axum`, remove unused `lifecycle-viewmodel-compose` and unused preview dependency in `app/build.gradle.kts`, update compatible patch versions (`zxingCore = "3.5.4"`, etc.), and upgrade `actions/setup-java` to `v5`.
- **Status:** `OPEN`

---

### Architectural / Protocol Security Review (Design-Gated)

#### `SEC-01` — Open Zero-Config LAN Listener Access & Unencrypted Local Audio Transport
- **Severity:** Low (Architectural Tradeoff on Trusted Private Wi-Fi)
- **File & Line:** `src/main.rs:112`, `src/server/mod.rs:71-78`, `src/server/udp_audio.rs:36`
- **Cause:** By design, public listener endpoints (`/`, `/api/status`, `/ws/audio`, `/stream.mp3`, UDP `:48291`, UDP `:48292`) use unencrypted HTTP/WS/UDP and allow any peer on the local Wi-Fi network to listen without entering a PIN or installing a TLS root certificate.
- **Existing Mitigations Verified:**
  - All host administrative endpoints (`/admin`, `/api/admin/*`, `/ws/admin`) enforce **both** `127.0.0.1` loopback socket IP verification and a random per-launch 128-bit `X-Desktop-Token`, completely blocking remote LAN clients and local browser CSRF from controlling capture, devices, or host settings.
  - Every connected listener appears immediately in **Connected monitors** with its IP/device name and can be disconnected and cooldown-blocked via **Hold kick**.
  - Windows Firewall rules scope inbound traffic strictly to `-Profile Private` (blocking `Public` coffee-shop/airport Wi-Fi networks by default).
  - Zero hardcoded secrets, tokens, or API keys exist anywhere in the repository.
- **Why Not Changed Unilaterally:** Adding mandatory TLS or a 4/6-digit pairing PIN handshake requires changing the wire protocol and pairing UI across Windows, Android, iOS, and Browser fallback (gated by Phase 3 rule: *"Ask me before changing the protocol, architecture or UI design"*).
- **Status:** `BY-DESIGN`
