# LAN Audio Cast — Full System Audit (`AUDIT.md`)

## Verification Summary (Final Post-Fix State on `ui-upgrade`, `v0.4.0`)

- **Rust Desktop Host (`v0.4.0`, Windows x64):**
  - `cargo clippy --all-targets --locked -- -D warnings`: **Passed (`0` errors, `0` warnings)**
  - `cargo test --locked`: **Passed (`40/40` unit & integration tests)** — covers WebSocket `/ws/audio`, UDP `:48292`, HTTP `/stream.mp3`, and Web pairing (`POST /api/pair`, `GET /api/status`) across missing, wrong, valid, and revoked tokens, per-IP (`5/60s`) + global (`20/60s`) rate limits, cookie `Origin`/`Sec-Fetch-Site`/`Referer` validation, persistent kicked-device blocking & Allow, restart/IP-change persistence, Forget All, and legacy `v0.3.0` `"please update"` WebSocket close notice.
  - `cargo build --locked` & `cargo build --release --locked`: **Passed**
  - `cargo tree -d`: Duplicate `windows 0.58` / `windows-core 0.58` trees **eliminated** (unified on `windows v0.62.2` / `windows-core v0.62.2`; `Cargo.lock` shrank by `157` lines)
- **Android Native App (`v0.4.0`, `versionCode = 3`, `minSdk 26`, `compileSdk 36`, `targetSdk 36`):**
  - `.\gradlew.bat testDebugUnitTest assembleDebug assembleRelease lintDebug -PsignReleaseWithDebug=true --no-daemon`: **Passed (`19/19` unit tests)**
  - **R8 Release Shrinker (`isMinifyEnabled = true`, `isShrinkResources = true`):** Produced debug-signed `2.30 MB` (`2,416,286` bytes) `app-release.apk` with zero R8 errors.
  - **Android Lint (`clients/android/app/build/reports/lint-results-debug.txt`):** **`0` errors, `21` warnings** (`0` code, Compose, WakeLock, KTX, SDK, or resource warnings; remaining `21` are `1` intentional `BatteryLife`, `1` intentional `InsecureBaseConfiguration` for local LAN HTTP/WS while GitHub domains are strictly HTTPS-only with no cert pinning, and `19` pinned `GradleDependency`/`NewerVersionAvailable` notices).
- **CI Release Signing Audit (`gh secret list` & `gh release view v0.3.0`):**
  - **Repository signing secrets configured:** `0` (no `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, or `ANDROID_KEY_PASSWORD`).
  - **Published `v0.3.0` asset:** `lan-audio-cast-android-v0.3.0.apk` is `21,594,902` bytes (`20.6 MB`), confirming `.github/workflows/release.yml` built a debug-signed APK using an ephemeral GitHub runner `~/.android/debug.keystore`.
  - **Upgrade impact:** Existing `v0.3.0` installs **cannot** in-place update to future CI releases (ephemeral keys differ every run) or to a future permanently-signed release (`INSTALL_FAILED_UPDATE_INCOMPATIBLE`). Once permanent `ANDROID_KEYSTORE_*` secrets are added in GitHub repository settings, users must perform a one-time uninstall + clean install of the first permanently-signed APK; all subsequent releases signed with that keystore will update in-place via the in-app updater.
- **Live End-to-End Run on R8-Shrunk `v0.4.0` `app-release.apk` (`2.30 MB`) + Windows Release Host + `adb logcat`:**
  - **Default Pairing PIN ON & Unauthenticated Rejection:** Host started with `pin_required = true`, generated `qr_url = http://192.168.1.251:18080/#pin=<PIN>`, and rejected unauthenticated `GET /stream.mp3` with `401 Unauthorized`.
  - **Manual PIN Dialog & Wrong PIN Rejection:** Connecting without a PIN opened `Enter pairing PIN` displaying `"Access control only — LAN audio traffic is not encrypted."`; entering a wrong PIN displayed `"Incorrect pairing PIN."`.
  - **QR Scanner Sheet & QR `#pin=` Auto-Pairing + UDP `:48292`:** `QrScannerSheet` (`Pair via QR code`, CameraX + ZXing under R8) opened and closed cleanly; feeding `http://10.0.2.2:18080/#pin=<PIN>` through `HostUrlParser` auto-paired without prompting for PIN, stored the encrypted token in `AndroidKeyStore`, locked live (`mode = low_latency_ws`), and activated `UDP` transport (`Hardware Latency Inspector` showed `UDP`).
  - **Acoustic Auto-Calibration (2s):** With `RECORD_AUDIO` granted, tapping `Acoustic auto-calibrate (2s)` while live executed the authenticated chirp schedule + 1.55s `AudioRecord` + `ChirpMatchedFilter` cleanly under R8 (displaying `"Chirp not detected clearly — turn up speaker volume slightly and retry"` on the silent virtual emulator mic). With `RECORD_AUDIO` revoked and denied in the Android 16 system permission prompt, displayed `"Microphone permission is required for acoustic auto-calibration"`. Physical speaker-to-mic offset convergence remains `NEEDS-MANUAL-TEST`.
  - **Authenticated MP3 Radio Mode:** Switching to `MP3 radio` authenticated `/stream.mp3` via `X-Listener-Token` + `X-Device-Id` headers on `MediaPlayer.setDataSource`, registered `mode = pocket_mp3` on the host, and reached `Live MP3` on Android UI.
  - **Remembered Device Across Host Restart & App Cold Restart:** Restarting the host preserved `host_id` and `paired_count = 1` while rotating the PIN; cold-restarting the Android app reconnected and locked live using the `AndroidKeyStore`-encrypted token with zero PIN prompt.
  - **Kick-Block, Desktop Allow & Forget All:** Kicking the emulator client set `clients = 0`, `blocked = 1`, `paired = 0`, displayed `Blocked by host`, and blocked retry attempts (`clients = 0`). Calling `POST /api/admin/pairing/allow/{id}` unblocked the device while keeping its old token revoked (prompting `Enter pairing PIN`); re-pairing with the new PIN succeeded (`clients = 1`, `paired = 1`). Calling `POST /api/admin/pairing/forget-all` rotated the PIN, disconnected the client (`paired = 0`), and prompted `Enter pairing PIN` cleanly.
  - **Logcat Audit:** `0` crashes, `0` ANRs, `0` R8/KeyStore/Serialization exceptions.

---

## Strict Verification Policy

Nothing is marked `VERIFIED` unless that **exact behavior** was executed in an automated test, linter/compiler check, or live runtime run. Where only part of a fix or one platform (Android/Rust vs iOS/real hardware) was executed, the untested portion is explicitly marked `FIXED-UNTESTED` or `NEEDS-MANUAL-TEST`.

Status legend:
- `VERIFIED` — Exact behavior executed and observed passing (unit/integration test, linter output, or live emulator/host run).
- `FIXED-UNTESTED` — Code fixed and compiled cleanly, but the specific fault/branch/platform was not executed at runtime (e.g. iOS Swift requires macOS Xcode / CI `ios-build.yml`, or OS fault injection was not triggered).
- `NEEDS-MANUAL-TEST` — Requires physical multi-phone hardware, real phone calls, acoustic speakers, interactive Windows GUI, Administrator UAC, or a newer GitHub Release tag.
- `BY-DESIGN` — Intentional architectural tradeoff requiring explicit user approval before changing wire protocol or UI design.

---

### High Severity

#### `AUD-01` — Uncaught `AudioTrack` Low-Latency Build Exception & Silent Render Thread Death on `ERROR_DEAD_OBJECT`
- **Commit:** `e9936df` (`LowLatencyAudioPlayer.kt`, `AudioCastService.kt`)
- **Fix:** Added `createAudioTrack()` with `PERFORMANCE_MODE_LOW_LATENCY` → `PERFORMANCE_MODE_NONE` fallback inside `try`, in-place `AudioTrack` recreation on negative writes, and render heartbeat monitoring in `AudioCastService` watchdog.
- **Status:** `FIXED-UNTESTED` — Normal `AudioTrack` render path ran cleanly on Android 16 R8 release APK; `ERROR_DEAD_OBJECT` and HAL low-latency rejection paths were not fault-injected.

#### `AUD-02` — Android `AudioFocusRequest` Ignores Phone Calls, Alarms, and Transient Audio Ducking
- **Commit:** `766d9c9` (`AudioCastService.kt`)
- **Fix:** Registered main-looper `OnAudioFocusChangeListener` handling `AUDIOFOCUS_LOSS`, `AUDIOFOCUS_LOSS_TRANSIENT`, `AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK` (`22%`), and `AUDIOFOCUS_GAIN` (restore + resync).
- **Status:** `NEEDS-MANUAL-TEST` — Listener registration and `abandonAudioFocus()` appeared in Android 16 `logcat`, but incoming phone call / navigation ducking events require physical phone verification.

#### `AUD-03` — WebSocket-to-UDP `:48292` Handoff Dual-Delivery Causes Startup Audio Duplication & Timestamp Jitter
- **Commit:** `512e9a3` (`AudioUdpClient.kt`, `AudioCastService.kt`, `RingPcmBuffer.kt`, `AudioUdpClient.swift`, `CastViewModel.swift`, `AudioSyncEngine.swift`)
- **Fix:** Gated WS PCM ingress on `udpClient.isHealthy()` and enforced monotonic `captureTsUs` overlap skipping across transport switches.
- **Status:** Android: `VERIFIED` (`ringPcmBufferDeduplicatesWsToUdpHandoffOverlap`, `17/17`, plus live UDP handoff on Android 16 R8 APK) · iOS: `FIXED-UNTESTED` (needs macOS/CI `ios-build.yml`).

#### `AUD-04` — Out-of-Order UDP `:48292` Packets Are Dropped Instead of Backfilling Unplayed Silence Slots
- **Commit:** `d18c828` (`RingPcmBuffer.kt`, `AudioSyncEngine.swift`, `src/audio/monitor.rs`)
- **Fix:** Backfill late reordered packets in-place into pre-zeroed ring slots when `slotStart >= max(ceil(readPosFrames) + 3, oldestValid)`.
- **Status:** Android & Rust: `VERIFIED` (`ringPcmBufferBackfillsOutOfOrderUdpPacketsWithoutSilenceGap`, `monitor_ring_backfills_out_of_order_chunks`) · iOS: `FIXED-UNTESTED`.

#### `AUD-05` — Stateless WASAPI Fallback Resampler Causes Fractional Drift & Packet-Boundary Clicks on Non-48 kHz Devices
- **Commits:** `547c22d`, `859511d` (`src/audio/capture.rs`)
- **Fix:** Replaced stateless per-packet resampling with stateful `StreamResampler` using exact rational phase tracking (`phase_int + phase_num / dst_rate`) and boundary-sample continuity.
- **Status:** `VERIFIED` (`stateful_resampler_matches_contiguous_44100_to_48000_across_small_packets` produced exact `96,000` samples across `132`-frame chunks with `max_diff <= 1` LSB; `converts_mono_f32_44100_to_stereo_48000` passed).

#### `AUD-06` — Abrupt Host Crash or Task-Manager Kill Strands Windows Default Speakers on Silent Virtual Sink
- **Commit:** `286d454` (`src/audio/policy.rs`, `src/main.rs`)
- **Fix:** Persisted `(previous_device_id, virtual_sink_id)` to `%LOCALAPPDATA%\lan-audio-cast\restore_endpoint.txt`, recovered stale virtual-sink routing on startup *after* binding the host port, and added physical-speaker fallback if the original device was unplugged.
- **Status:** Marker I/O: `VERIFIED` (`restore_marker_persists_reads_and_clears_cleanly`) · Real Task-Manager force-kill recovery with virtual audio driver: `NEEDS-MANUAL-TEST`.

#### `AUD-07` — Release Windows Binary Exits Silently With Zero Feedback When Port `8080` Is Already In Use
- **Commit:** `c0ba96f` (`src/main.rs`)
- **Fix:** Added native Win32 `MessageBoxW` error dialog for non-headless startup failures with a System Tray / port-in-use explanation.
- **Status:** `FIXED-UNTESTED` — Compiled cleanly in release `windows_subsystem = "windows"` binary; visual `MessageBoxW` dialog requires interactive GUI double-launch check.

#### `AUD-08` — Android Foreground Service Lifecycle Crash Paths on API 26–36
- **Commit:** `dd1fc8a` (`AudioCastService.kt`)
- **Fix:** Call `startForegroundSafe` before early `stopSelf()`, guard `startForegroundService` and `startForeground` with `runCatching`, and route `MediaSession.onPlay()` via `AudioCastController.startPlayback`.
- **Status:** Normal Android 16 FGS start/stop & `MediaSession`: `VERIFIED` live on Android 16 (`0` FGS exceptions) · Empty-`EXTRA_IP`, `ForegroundServiceStartNotAllowedException`, and `MediaSession.onPlay()` recovery branches: `FIXED-UNTESTED`.

---

### Medium Severity

#### `AUD-09` — Unbounded WebSocket Send Blocking Leaves Ghost Clients & Blocks Host Kick on Half-Open Wi-Fi
- **Commit:** `2adc9ef` (`src/server/mod.rs`)
- **Fix:** Wrapped `/ws/audio` and `/ws/admin` sends in a `4 s` timeout (`ws_send_timeout`) and added `10 s` server `Message::Ping` with `35 s` unresponsive client eviction.
- **Status:** `FIXED-UNTESTED` — Passed `32/32` tests and operated cleanly during live Android 16 session; physical half-open Wi-Fi drop timeout requires real airplane-mode/out-of-range test.

#### `AUD-10` — Host Advertises Hardcoded `udp_audio_port: 48292` Even When Port `48292` Fails to Bind
- **Commit:** `88f350a` (`src/server/udp_audio.rs`, `src/stream/hub.rs`, `src/server/mod.rs`, `src/main.rs`)
- **Fix:** Ephemeral `0.0.0.0:0` UDP fallback recorded in `AppState::udp_audio_port` prior to HTTP serve startup, advertised in `sync_config` only when bound.
- **Status:** `VERIFIED` (`ephemeral_udp_fallback_binds_when_primary_port_busy`, `32/32`).

#### `AUD-11` — Unconnected Client UDP Socket Accepts Spoofed LAN Packets & Host Lacks UDP Peer IP Verification
- **Commit:** `30f78f6` (`AudioUdpClient.kt`, `AudioUdpClient.swift`, `src/stream/hub.rs`)
- **Fix:** Connected client UDP sockets to `(hostAddr, udpPort)` (handling `PortUnreachableException`), verified canonical IP match in `AppState::refresh_udp_peer`, and pruned expired `kicked_mp3_ips` entries.
- **Status:** Host IP check & live Android UDP streaming: `VERIFIED` (`udp_peer_refresh_rejects_mismatched_ip_and_accepts_owner_ip` + live `Transport · drops: UDP · 0` on Android 16 R8 APK) · Spoofed packet drop on Android & iOS: `FIXED-UNTESTED`.

#### `AUD-12` — Malformed Binary Frame Crashes `web/listener.html`, `PcmFrameParser` Lacks Rate/Alignment Bounds, and Web Sync Lacks Stall Watchdog
- **Commit:** `ec0d636` (`Models.kt`, `Models.swift`, `web/listener.html`)
- **Fix:** Enforced 4-byte PCM alignment, `8_000..192_000` sample rate, and non-negative timestamps across Android/iOS/Web; switched `tsHi` to signed `getInt32`; added `pagehide` Blob cleanup and a `4 s` PCM stall watchdog in `web/listener.html`.
- **Status:** Android parser: `VERIFIED` (`pcmBinaryFrameParserRejectsMalformedAlignmentSampleRateAndNegativeTimestamp`) · Web `listener.html` stall watchdog / odd-byte handling & iOS parser: `FIXED-UNTESTED`.

#### `AUD-13` — `AcousticCalibrator` Fallback Anchor Skew & Silent Failure on Denied Microphone Permission
- **Commit:** `157b544` (`AcousticCalibrator.kt`, `AudioCastService.kt`, `MainActivity.kt`)
- **Fix:** Non-blocking pre-schedule mic drain aligning `fallbackStartMs` and `ts.framePosition - drainedPreFrames`, O(N) prefix-sum matched filter, and denied-mic status message.
- **Status:** Matched-filter math (`acousticMatchedFilterRecoversKnownDelaySubMillisecond`), live authenticated chirp sweep + `AudioRecord` execution under R8, and denied-`RECORD_AUDIO` permission UX (`Microphone permission is required for acoustic auto-calibration`): `VERIFIED` · Real speaker-to-phone-mic acoustic offset convergence: `NEEDS-MANUAL-TEST`.

#### `AUD-14` — `setup-firewall.ps1` Opens TCP `8080` Only, Leaving UDP Discovery (`48291`) and UDP Audio (`48292`) Blocked
- **Commit:** `64f0fc7` (`setup-firewall.ps1`)
- **Fix:** Managed both inbound Private TCP `$Port` and UDP `48291,48292` rules (with legacy cleanup and `-NoPause`).
- **Status:** `FIXED-UNTESTED` — PowerShell 5.1 AST syntax verified (`0` parse errors); elevated Administrator UAC execution requires manual Windows test.

#### `AUD-15` — Android Screen Rotation Loses Idle Receiver Screen, Process Death Shows Empty Host, and Notification Icon Is Non-Monochrome
- **Commit:** `22c288f` (`MainActivity.kt`, `AudioCastService.kt`, `res/drawable/ic_stat_cast.xml`)
- **Fix:** `rememberSaveable` receiver/host preservation + `BackHandler` + `24dp` monochrome `ic_stat_cast.xml`.
- **Status:** Idle rotation, `BackHandler`, and foreground notification: `VERIFIED` live on Android 16 emulator · Background OS process-death restoration: `FIXED-UNTESTED`.

#### `AUD-16` — In-App Updater Lacks HTTPS-Only Enforcement, Concurrency Mutex, ProGuard Rules, and R8 Release Shrinking
- **Commits:** `611331e`, `e91ddb2` (`AppUpdateManager.kt`, `network_security_config.xml`, `proguard-rules.pro`, `app/build.gradle.kts`)
- **Fix:** Enforced `https://` URLs & redirects, sanitized asset filenames, serialized calls with `Mutex`, surfaced installer errors, added `<domain-config cleartextTrafficPermitted="false">` for `github.com`/`api.github.com`/`githubusercontent.com` (**HTTPS-only cleartext blocking using standard Android system trust roots — NO TLS certificate/SPKI pinning**), enabled R8 `isMinifyEnabled = true` + `isShrinkResources = true`, and added `proguard-rules.pro`.
- **Status:** Parser rules, R8 shrinking (`2.26 MB` `app-release.apk`), and live HTTPS check against `api.github.com`: `VERIFIED` (`gitHubReleaseParserRejectsNonHttpsAndSanitizesAssetFilename` + live `You are on the latest version` on Android 16 R8 APK) · Live APK download & Android package installer handoff: `NEEDS-MANUAL-TEST` (requires a release tag > `v0.3.0`).

#### `AUD-17` — Case-Sensitive URL Scheme Parsing & Unvalidated IPv4 Octets in `HostUrlParser` and `/api/admin/qr`
- **Commit:** `859bff5` (`Models.kt`, `Models.swift`, `src/server/mod.rs`)
- **Fix:** Case-insensitive scheme stripping, strict `0..255` 4-octet IPv4 & IPv6/hostname validation, and `400 Bad Request` host validation in `admin_get_qr`.
- **Status:** Android & Rust: `VERIFIED` (unit tests + live HTTP `200`/`400` on release `.exe`) · iOS: `FIXED-UNTESTED`.

#### `AUD-18` — Desktop Popover Vertical Clipping on Small/High-DPI Windows, Stale Adapter List, Stuck Kick Button, and Tray Label
- **Commit:** `0da1f1a` (`web/admin.html`, `src/tray.rs`, `src/desktop.rs`)
- **Fix:** Scrollable `.popover-sheet`, live adapter refresh on `Pair phones` open, `try/catch` kick button reset, and accurate System Tray labels synced with window visibility and virtual-sink availability.
- **Status:** `NEEDS-MANUAL-TEST` — Compiled cleanly into Rust debug & release binaries (`0` clippy warnings); visual 660px popover scroll & tray menu require interactive desktop GUI inspection.

#### `AUD-25` *(Third-Pass Audit)* — `sync_pong` Overwrites `autoSyncDelay = true` Every Second & Unchecked iOS `UInt16(udp_audio_port)`
- **Commit:** `c8fb187` (`AudioWebSocketClient.kt`, `AudioCastService.kt`, `AudioWebSocketClient.swift`, `CastViewModel.swift`)
- **Fix:** Made `autoSyncDelay` nullable on `SyncConfigPayload` / `onSyncConfig` so `sync_pong` never reverts manual sync buffer mode; added `1...65535` range check before `UInt16(...)` on iOS.
- **Status:** Android: `VERIFIED` live on R8 release APK (`Manual sync buffer | 180 ms` persisted across 3s of `sync_pong` ticks) · iOS: `FIXED-UNTESTED`.

#### `AUD-26` *(Third-Pass Audit)* — Android `LanDiscoveryClient.triggerProbe()` Sent From Closed Ephemeral Socket & Invalid Beacon Port `0` Coerced to `1`
- **Commit:** `56ed43b` (`LanDiscoveryClient.kt`, `LanDiscoveryClient.swift`)
- **Fix:** Stored `activeSocketRef` so manual Refresh probes send from the active listening socket, closed the socket immediately on `stop()`, and rejected beacon ports outside `1..65535`.
- **Status:** Host `:48291` probe responder, Android beacon port validation (`17/17`), and live emulator auto-discovery (`STJAMI | 10.0.2.2:18080 | Live` on R8 APK): `VERIFIED` · Real physical Wi-Fi router cross-device discovery: `NEEDS-MANUAL-TEST` · iOS: `FIXED-UNTESTED`.

#### `AUD-27` *(Third-Pass Audit)* — Android Telemetry JSON Missing Control-Char Escaping
- **Commit:** `c39dc8b` (`AudioWebSocketClient.kt`)
- **Fix:** Replaced manual string concatenation in `client_telemetry` with `kotlinx.serialization.json.buildJsonObject` and finite-float guarding.
- **Status:** `VERIFIED` (`discoveryBeaconRejectsOutOfRangePortAndTelemetryEscapesControlChars` + live telemetry accepted by host from R8 `app-release.apk`).

#### `AUD-28` *(Third-Pass Audit)* — Unbounded `tx.send().await` in Rust `stream_mp3_handler` Blocks `kick_rx` on Stalled MP3 Clients
- **Commit:** `6872b45` (`src/server/mod.rs`)
- **Fix:** Added `biased;` select priority and `6 s` send timeout on MP3 chunk delivery.
- **Status:** MP3 kick cooldown path: `VERIFIED` (`mp3_stream_enforces_kick_cooldown_until_manual_reconnect`) · 6s stalled-socket eviction branch: `FIXED-UNTESTED`.

#### `AUD-29` *(Third-Pass Live Updater Discovery)* — Manual Update Check Overlapping Silent Startup Check Dropped Error Surfacing
- **Commit:** `45bf350` (`AppUpdateManager.kt`)
- **Fix:** Tracked `forceSurfaceResult` across overlapping `checkForUpdates(force = true)` calls so in-flight startup checks always surface errors/results to the user.
- **Status:** Live `UpdateSheet` HTTPS check on R8 `app-release.apk`: `VERIFIED` (`You are on the latest version`) · Concurrent failure overlap race branch: `FIXED-UNTESTED`.

---

### Low Severity

#### `AUD-19` — Unbounded `WakeLock.acquire()` Without Safety Timeout (`WakelockTimeout`)
- **Commit:** `87931a9` (`AudioCastService.kt`)
- **Fix:** Bounded 4-hour `WakeLock.acquire(4h)` lease with hourly renewal in `watchdogJob` for both Synced Native and MP3 modes.
- **Status:** Lint & normal playback: `VERIFIED` (`lintDebug` `WakelockTimeout` = `0`) · >4h multi-hour renewal: `FIXED-UNTESTED`.

#### `AUD-20` — Android/iOS UI & Compose Lint Polish (`Lock X/8` Mismatch, Manual IP Go Button, Header Wrapping, Lambda `Modifier.offset`)
- **Commit:** `9b6ada7` (`TactileComponents.kt`, `DiscoverScreen.kt`, `ReceiverScreen.kt`, `AudioCastService.kt`, `AppUpdateManager.kt`, `TactileControls.swift`)
- **Fix:** Aligned `/12` lock counters, added `Connect to IP` button, narrow header ellipsis, lambda `.offset { IntOffset(...) }`, `Modifier` parameter ordering, and `.toUri()`.
- **Status:** Android: `VERIFIED` (`lintDebug` `0` Compose/KTX warnings + live `Connect to IP` tap on Android 16) · iOS: `FIXED-UNTESTED`.

#### `AUD-21` — Unwired Android Backup Rules & Obsolete `v26` Resource / SDK Checks (`UnusedResources`, `ObsoleteSdkInt`)
- **Commit:** `6f8df42` (`AndroidManifest.xml`, `backup_rules.xml`, `data_extraction_rules.xml`, `mipmap-anydpi/`, `AppUpdateManager.kt`)
- **Fix:** Wired DataStore backup rules, moved `mipmap-anydpi-v26` → `mipmap-anydpi`, removed redundant `SDK_INT >= O` check.
- **Status:** `VERIFIED` (`lintDebug` `0` `UnusedResources` and `0` `ObsoleteSdkInt` warnings).

#### `AUD-22` — Duplicate Rust `windows` SDK Crates, Unused Dependencies, and Deprecated `setup-java@v4` CI Action
- **Commit:** `54451bf` (`Cargo.toml`, `Cargo.lock`, `src/tray.rs`, `app/build.gradle.kts`, `libs.versions.toml`, `ci.yml`, `release.yml`)
- **Fix:** Unified `windows` & `windows-core` on `0.62`, dropped unused `axum/macros`, `lifecycle-viewmodel-compose`, and release `ui-tooling-preview`, bumped `setup-java@v5`.
- **Status:** `VERIFIED` (`cargo tree -d`, `32/32` Rust tests, `17/17` Android tests, debug & R8 release builds passed).

#### `AUD-23` — `SearchExpandBar` Required Second Tap to Focus IP Text Field
- **Commit:** `352ad6e` (`TactileComponents.kt`)
- **Fix:** Attached `FocusRequester` to auto-focus `BasicTextField` when `SearchExpandBar` expands.
- **Status:** `VERIFIED` (single tap on `IP / QR` focused input and accepted `10.0.2.2:18080` live on Android 16 R8 APK).

#### `AUD-24` — Web Fallback `listener.html` Displayed `Lock X/8` Despite Locking at 3 Samples
- **Commit:** `01c9dc4` (`web/listener.html`)
- **Fix:** Aligned button label (`Lock X/3`) and progress arc (`clockSamples.length / 3`) with the 3-sample lock threshold.
- **Status:** `FIXED-UNTESTED` (embedded in rebuilt Rust debug & release binaries; mobile browser visual check not run).

---

### Architectural / Protocol Security Review (Design-Gated)

#### `SEC-01` — LAN Listener Access Control (`Pairing PIN`) & Unencrypted Local Audio Boundary
- **Files:** `src/server/auth.rs`, `src/server/mod.rs`, `src/stream/hub.rs`, `src/server/discovery.rs`, `web/admin.html`, `web/listener.html`, `clients/android/.../SecureTokenStore.kt`, `clients/ios/.../KeychainTokenStore.swift`
- **Fix:** Implemented `Require pairing PIN` (ON by default) covering WebSocket `/ws/audio`, UDP `:48292`, HTTP `/stream.mp3`, and the web listener with per-IP (`5/60s`) + global (`20/60s`) rate limits, persistent kicked-device blocking until explicitly allowed on desktop, persistent remembered devices across restarts and IP changes (`AndroidKeyStore` AES-256-GCM / iOS Keychain / `HttpOnly; SameSite=Strict` cookie + host SHA-256 `token_hash` only), `Forget all devices`, strict `Origin`/`Sec-Fetch-Site`/`Referer` validation on cookie-authenticated requests, clean legacy `v0.3.0` `"please update to v0.4.0+"` notice, and `v0.4.0` version bump. Explicitly documented across README, ARCHITECTURE, desktop UI, and mobile/web prompts that **Pairing PIN is access control only, NOT encryption** (local LAN audio traffic stays unencrypted for low-latency Wi-Fi sync).
- **Status:** Host & Android access-control paths (missing/wrong/valid/revoked tokens, rate limits, Origin checks, QR `#pin=`, MP3 auth, AndroidKeyStore restart persistence, kick-block/allow, Forget All, legacy notice): `VERIFIED` (`40/40` Rust tests, `19/19` Android tests, live R8 release APK E2E) · iOS Keychain & SwiftUI PIN sheet, physical camera optical QR scan, and interactive desktop `web/admin.html` / mobile browser `web/listener.html` visual flow: `FIXED-UNTESTED` / `NEEDS-MANUAL-TEST` · Unencrypted LAN audio transport: `BY-DESIGN` (documented as access control only).
