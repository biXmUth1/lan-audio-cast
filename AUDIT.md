# LAN Audio Cast — Full System Audit (`AUDIT.md`)

## Verification Summary (Phase 2 Baseline -> Phase 4 Post-Fix)

- **Rust Desktop Host (`v0.3.0`, Windows x64, branch `ui-upgrade`):**
  - `cargo clippy --all-targets --locked -- -D warnings`: **Passed** (`0` errors, `0` warnings)
  - `cargo test --locked`: **Passed** (`31/31` unit & integration tests, up from `25/25`)
  - `cargo build --locked` (debug) & `cargo build --release --locked` (LTO release): **Passed** (`0` warnings)
  - `cargo tree -d`: Duplicate `windows 0.58` / `windows-core 0.58` trees **eliminated** (unified on `windows v0.62.2` / `windows-core v0.62.2`; unused `axum/macros` removed; `Cargo.lock` shrank by 157 lines)
- **Android Native App (`v0.3.0`, `minSdk 26`, `compileSdk 36`, `targetSdk 36`):**
  - `.\gradlew.bat testDebugUnitTest assembleDebug assembleRelease lintDebug --no-daemon`: **Passed** (`16/16` unit tests, up from `10/10`)
  - **Android Lint (`clients/android/app/build/reports/lint-results-debug.txt`):** Reduced from **`37` warnings -> `21` warnings (`0` errors)**. Every code, Compose, WakeLock, KTX, SDK, and resource warning (`WakelockTimeout`, `ModifierParameter` ×4, `UseOfNonLambdaOffsetOverload` ×2, `ObsoleteSdkInt` ×2, `UnusedResources` ×2, `UseKtx` ×4) is now **0**. The only remaining 21 lint notices are:
    - `1` intentional `BatteryLife` (user-requested battery optimization exemption dialog for sideloaded screen-off Wi-Fi streaming)
    - `1` intentional `InsecureBaseConfiguration` (arbitrary LAN IPv4 HTTP/WS streaming; GitHub domains are now pinned `cleartextTrafficPermitted="false"`)
    - `19` informational `GradleDependency` / `NewerVersionAvailable` notices (kept pinned to `compileSdk 36` compatible releases)
- **Live End-to-End Integration Run (Windows Release Host + Android 16 Emulator `medium_phone` + `adb logcat`):**
  - Started `target/release/lan-audio-cast.exe --headless --port 18080 --print-token` -> enumerated `2` WASAPI devices, started live loopback broadcast on `Speakers (Realtek(R) Audio)` (`sync_delay_ms=80`), verified `/api/admin/qr?ip=10.0.2.2` (`200 OK`) and `/api/admin/qr?ip=bad%20host%2Fevil` (`400 Bad Request`).
  - Installed `app-debug.apk` onto Android 16 (SDK 36) emulator -> cold launch `MainActivity` (`PID 2028`) -> tapped `IP / QR` chip -> one-tap auto-focus (`AUD-23`) -> typed `10.0.2.2:18080` -> tapped `Connect to IP` (`AUD-20`) -> rotated landscape/portrait while idle (`AUD-15` preserved `ReceiverScreen`) -> tapped `Listen` -> locked live synced playback (`Locked`, `hw_latency_ms=161.9`, `rtt_ms=1.7`, `sync_error_ms=3.7`, host `clients.Count=1`, foreground notification + `MediaSession PLAYING`) -> executed host `POST /api/admin/kick/{id}` -> Android stayed cleanly disconnected (`clients.Count=0` after 4s, `abandonAudioFocus()`, `MediaSession STOPPED`).
  - `adb logcat`: **0 crashes, 0 ANRs, 0 app exceptions** (`PID 2028` unchanged throughout).

---

## Audit Issue Ledger (Ordered by Severity)

Status legend:
- `VERIFIED` — Fixed and verified via automated tests, clean build/linter output, or live emulator/host execution (with concrete evidence).
- `FIXED-UNTESTED` — Fixed and compiled cleanly, but the specific fault/OS privilege path was not triggered in the automated environment.
- `NEEDS-MANUAL-TEST` — Requires physical hardware, real phone calls, acoustic speakers, interactive GUI, or Administrator UAC verification on real devices.
- `BY-DESIGN` — Intentional architectural tradeoff requiring explicit user approval before changing wire protocol or UI design.

---

### High Severity

#### `AUD-01` — Uncaught `AudioTrack` Low-Latency Build Exception & Silent Render Thread Death on `ERROR_DEAD_OBJECT`
- **Severity:** High
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/audio/LowLatencyAudioPlayer.kt:96-114`, `190-195`; `AudioCastService.kt`
- **Cause:** `AudioTrack.Builder` with `PERFORMANCE_MODE_LOW_LATENCY` ran outside `try`, and `written < 0` broke permanently out of `runRenderLoop` on `ERROR_DEAD_OBJECT` while incoming packets kept `lastPcmFrameMs` fresh.
- **How to Reproduce:** Force Android `audioserver` restart / BT HAL reset during playback, or run on a HAL rejecting `PERFORMANCE_MODE_LOW_LATENCY`.
- **Fix (Commit `e9936df`):** Added `createAudioTrack()` with automatic fallback to `PERFORMANCE_MODE_NONE` inside `try`, in-place `AudioTrack` recreation on negative write returns, and `lastRenderHeartbeatMs` / `isAlive()` checked by `AudioCastService`'s watchdog.
- **Status:** `FIXED-UNTESTED` — Normal `AudioTrack` render path ran cleanly on Android 16 emulator (`Locked`, `hw_latency_ms=161.9`) and compiled in debug/release APKs; fault-injection path (`ERROR_DEAD_OBJECT` / low-latency HAL rejection) requires physical device / HAL reset manual test.

#### `AUD-02` — Android `AudioFocusRequest` Ignores Phone Calls, Alarms, and Transient Audio Ducking
- **Severity:** High
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/audio/AudioCastService.kt:703-717`
- **Cause:** `AudioFocusRequest.Builder` had no `OnAudioFocusChangeListener`.
- **How to Reproduce:** Stream live audio to Android and receive a phone call, alarm, or navigation prompt.
- **Fix (Commit `766d9c9`):** Registered main-looper `OnAudioFocusChangeListener` handling `AUDIOFOCUS_LOSS` (clean stop), `AUDIOFOCUS_LOSS_TRANSIENT` (mute + MP3 pause), `AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK` (`22%` gain), and `AUDIOFOCUS_GAIN` (restore gain + resync).
- **Status:** `NEEDS-MANUAL-TEST` — Listener registration and `abandonAudioFocus()` observed in Android 16 `adb logcat`; actual phone call / navigation ducking requires physical phone verification.

#### `AUD-03` — WebSocket-to-UDP `:48292` Handoff Dual-Delivery Causes Startup Audio Duplication & Timestamp Jitter
- **Severity:** High
- **File & Line:** `AudioCastService.kt`, `AudioUdpClient.kt`, `RingPcmBuffer.kt`, `CastViewModel.swift`, `AudioUdpClient.swift`, `AudioSyncEngine.swift`
- **Cause:** In-flight TCP WebSocket PCM frames interleaved with 5 ms UDP packets on activation without timestamp overlap filtering.
- **How to Reproduce:** Connect on Wi-Fi with queued WS frames when `LACA` activates UDP.
- **Fix (Commit `512e9a3`):** Added `AudioUdpClient.isHealthy()` gating on WebSocket PCM ingress and monotonic `captureTsUs` overlap deduplication / gap alignment in `RingPcmBuffer` and `AudioSyncEngine`.
- **Status:** `VERIFIED` — Unit test `ringPcmBufferDeduplicatesWsToUdpHandoffOverlap` passed (`AudioAndProtocolTests.kt`, `16/16`). (iOS Swift build requires macOS Xcode / CI `ios-build.yml`.)

#### `AUD-04` — Out-of-Order UDP `:48292` Packets Are Dropped Instead of Backfilling Unplayed Silence Slots
- **Severity:** High
- **File & Line:** `RingPcmBuffer.kt`, `AudioSyncEngine.swift`, `src/audio/monitor.rs`
- **Cause:** Late reordered packets (`seq < lastSeq`) were dropped even when their pre-zeroed gap slot sat far ahead of `readPosFrames`.
- **How to Reproduce:** Push sequence `10..19, 21, 20, 22..30` and render across slot `20`.
- **Fix (Commit `d18c828`):** Compute `slotStart = writeFrameTotal - (backSteps + 1) * stereoFrames` and backfill in-place whenever `slotStart >= max(ceil(readPosFrames) + 3, oldestValid)`.
- **Status:** `VERIFIED` — Both Android unit test `ringPcmBufferBackfillsOutOfOrderUdpPacketsWithoutSilenceGap` (`16/16`) and Rust unit test `audio::monitor::tests::monitor_ring_backfills_out_of_order_chunks` (`31/31`) passed.

#### `AUD-05` — Stateless WASAPI Fallback Resampler Causes Fractional Drift & Packet-Boundary Clicks on Non-48 kHz Devices
- **Severity:** High
- **File & Line:** `src/audio/capture.rs:689-717`
- **Cause:** Per-packet integer-truncated resampling reset phase every 3–10 ms WASAPI packet, causing up to `-0.46%` clock drift and boundary clicks.
- **How to Reproduce:** Feed 1 second of `44.1 kHz` audio split into `132`-frame chunks and measure frame count & boundary continuity.
- **Fix (Commits `547c22d`, `859511d`):** Replaced stateless resampling with stateful `StreamResampler` using an exact rational phase accumulator (`phase_int + phase_num / dst_rate`) and boundary-sample continuity across WASAPI packets (resetting on device change).
- **Status:** `VERIFIED` — Rust test `audio::capture::tests::stateful_resampler_matches_contiguous_44100_to_48000_across_small_packets` passed (`96,000` exact samples = `48,000` frames across 132-frame packets, `max_diff <= 1` LSB vs contiguous reference) alongside `converts_mono_f32_44100_to_stereo_48000` (`31/31`).

#### `AUD-06` — Abrupt Host Crash or Task-Manager Kill Strands Windows Default Speakers on Silent Virtual Sink
- **Severity:** High
- **File & Line:** `src/audio/policy.rs`, `src/main.rs`
- **Cause:** Original physical endpoint ID lived only in process memory (`global_restore_slot`).
- **How to Reproduce:** Force-kill `lan-audio-cast.exe` during Silent Laptop Mode and relaunch.
- **Fix (Commit `286d454`):** Persisted `(previous_device_id, virtual_sink_id)` to `%LOCALAPPDATA%\lan-audio-cast\restore_endpoint.txt`, auto-recovered stale virtual-sink routing on startup *after* acquiring the host TCP port, and added physical-speaker fallback if the original headphones were unplugged mid-session.
- **Status:** `NEEDS-MANUAL-TEST` — File persistence/read/clear verified by `audio::policy::tests::restore_marker_persists_reads_and_clears_cleanly` (`31/31`); force-kill recovery with a real virtual audio cable requires manual Windows test.

#### `AUD-07` — Release Windows Binary Exits Silently With Zero Feedback When Port `8080` Is Already In Use
- **Severity:** High
- **File & Line:** `src/main.rs:1`, `76-123`
- **Cause:** Release binary sets `windows_subsystem = "windows"`, hiding stderr when `TcpListener::bind` returns `AddrInUse`.
- **How to Reproduce:** Run release `lan-audio-cast.exe`, hide to System Tray, and launch a second instance.
- **Fix (Commit `c0ba96f`):** Added native Win32 `MessageBoxW` error dialog for non-headless startup failures with an explicit System Tray / port-in-use explanation.
- **Status:** `FIXED-UNTESTED` — Compiled cleanly in `cargo build --release --locked` and `cargo clippy -- -D warnings`; interactive `MessageBoxW` appearance requires manual GUI double-launch test.

#### `AUD-08` — Android Foreground Service Lifecycle Crash Paths on API 26–36
- **Severity:** High
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/audio/AudioCastService.kt`
- **Cause:** Early return on missing `EXTRA_IP` skipped `startForeground()`, `startForegroundService()` was unguarded against `ForegroundServiceStartNotAllowedException`, and `MediaSession.onPlay()` bypassed `startPlayback`.
- **How to Reproduce:** Start service with empty extras or trigger `MediaSession.onPlay()` after stop.
- **Fix (Commit `dd1fc8a`):** Always invoke `startForegroundSafe` before early `stopSelf()`, guard `startForegroundService` and `startForeground` with `runCatching` reporting `PlaybackPhase.ERROR`, and route `MediaSession.onPlay()` through `AudioCastController.startPlayback`.
- **Status:** `VERIFIED` — Android 16 (SDK 36) emulator E2E run verified clean foreground service startup, notification posting, `MediaSession` PLAYING -> STOPPED lifecycle, and zero `ForegroundServiceDidNotStartInTimeException` in `logcat` (background-start OS restriction denial path is compile-verified).

---

### Medium Severity

#### `AUD-09` — Unbounded WebSocket Send Blocking Leaves Ghost Clients & Blocks Host Kick on Half-Open Wi-Fi
- **Severity:** Medium
- **File & Line:** `src/server/mod.rs`
- **Cause:** `socket.send(...).await` had no write timeout and `/ws/audio` sent no periodic server `Ping`.
- **How to Reproduce:** Drop phone Wi-Fi abruptly mid-stream and watch Connected Monitors.
- **Fix (Commit `2adc9ef`):** Wrapped all audio & admin WebSocket sends in a `4 s` `tokio::time::timeout` (`ws_send_timeout`) and added `10 s` server `Message::Ping` with `35 s` unresponsive-client eviction.
- **Status:** `FIXED-UNTESTED` — Passed `cargo clippy -- -D warnings`, `31/31` tests, and live Android 16 streaming + kick; physical half-open Wi-Fi drop eviction requires manual airplane-mode/out-of-range test.

#### `AUD-10` — Host Advertises Hardcoded `udp_audio_port: 48292` Even When Port `48292` Fails to Bind
- **Severity:** Medium
- **File & Line:** `src/server/udp_audio.rs`, `src/stream/hub.rs`, `src/server/mod.rs`, `src/main.rs`
- **Cause:** `handle_ws_audio` sent hardcoded `UDP_AUDIO_PORT` even if bind failed.
- **How to Reproduce:** Occupy UDP `48292` and start host on `--port 8081`.
- **Fix (Commit `88f350a`):** Added ephemeral `0.0.0.0:0` UDP fallback, recorded actual bound port in `AppState::udp_audio_port`, bound before HTTP serve startup, and advertised `udp_audio_port` in `sync_config` only when bound.
- **Status:** `VERIFIED` — Rust integration test `server::udp_audio::tests::ephemeral_udp_fallback_binds_when_primary_port_busy` passed (`31/31`).

#### `AUD-11` — Unconnected Client UDP Socket Accepts Spoofed LAN Packets & Host Lacks UDP Peer IP Verification
- **Severity:** Medium
- **File & Line:** `AudioUdpClient.kt`, `AudioUdpClient.swift`, `src/stream/hub.rs`
- **Cause:** Client UDP sockets were unconnected, host `refresh_udp_peer` did not check peer IP against WS client IP, and `kicked_mp3_ips` did not prune expired records on insert.
- **How to Reproduce:** Send crafted UDP heartbeat from a different LAN IP with a valid token.
- **Fix (Commit `30f78f6`):** Connected client UDP sockets to `(hostAddr, udpPort)` (handling `PortUnreachableException` for fast fallback), enforced canonical IP matching in `AppState::refresh_udp_peer`, and pruned expired `kicked_mp3_ips` entries.
- **Status:** `VERIFIED` — Rust test `stream::hub::tests::udp_peer_refresh_rejects_mismatched_ip_and_accepts_owner_ip` passed (`31/31`); Android & Rust builds clean.

#### `AUD-12` — Malformed Binary Frame Crashes `web/listener.html`, `PcmFrameParser` Lacks Rate/Alignment Bounds, and Web Sync Lacks Stall Watchdog
- **Severity:** Medium
- **File & Line:** `web/listener.html`, `Models.kt`, `Models.swift`
- **Cause:** Odd byte lengths caused `Int16Array` `RangeError`, `tsHi` used unsigned `getUint32`, parsers accepted non-4-byte-aligned payloads / bogus sample rates, and browser Sync had no 4s stall watchdog or Blob URL cleanup.
- **How to Reproduce:** Send a 19-byte binary frame or `sampleRate = 1` Hz frame.
- **Fix (Commit `ec0d636`):** Enforced `(len - 16) % 4 == 0`, `sampleRate in 8_000..192_000`, and non-negative timestamps across Android/iOS/Web, switched `tsHi` to signed `getInt32`, added `pagehide` Blob revocation, and added a 4s PCM stall watchdog in `web/listener.html`.
- **Status:** `VERIFIED` — Android unit test `pcmBinaryFrameParserRejectsMalformedAlignmentSampleRateAndNegativeTimestamp` passed (`16/16`) and updated `web/listener.html` compiled cleanly into release `.exe`.

#### `AUD-13` — `AcousticCalibrator` Fallback Anchor Skew & Silent Failure on Denied Microphone Permission
- **Severity:** Medium
- **File & Line:** `AcousticCalibrator.kt`, `AudioCastService.kt`, `MainActivity.kt`
- **Cause:** `fallbackStartMs` was captured after awaiting `scheduleProvider()` while `AudioRecord` had already buffered 20–80 ms of samples; denying `RECORD_AUDIO` gave no feedback.
- **How to Reproduce:** Run acoustic calibration on a device without `AudioRecord.getTimestamp`, or deny mic permission.
- **Fix (Commit `157b544`):** Drained pre-schedule buffered mic frames via `READ_NON_BLOCKING` before capturing `fallbackStartMs` (adjusting `ts.framePosition - drainedPreFrames`), sped up `findBestPeak` with O(N) prefix energy sums, and surfaced a clear permission-denied message in `ReceiverScreen`.
- **Status:** `NEEDS-MANUAL-TEST` — Matched-filter accuracy verified by `acousticMatchedFilterRecoversKnownDelaySubMillisecond` (`16/16`); live speaker-to-mic calibration & denied-permission UX require physical phone + laptop test.

#### `AUD-14` — `setup-firewall.ps1` Opens TCP `8080` Only, Leaving UDP Discovery (`48291`) and UDP Audio (`48292`) Blocked
- **Severity:** Medium
- **File & Line:** `setup-firewall.ps1`
- **Cause:** Script only configured the TCP rule.
- **How to Reproduce:** Run `.\setup-firewall.ps1` on a clean Windows PC.
- **Fix (Commit `64f0fc7`):** Added inbound Private UDP `48291,48292` rule management alongside TCP `$Port` (plus `-Remove` cleanup of legacy rule names and `-NoPause` option).
- **Status:** `FIXED-UNTESTED` — Verified zero syntax errors via PowerShell 5.1 AST parser; executing elevated UAC rule creation requires manual Administrator test on Windows.

#### `AUD-15` — Android Screen Rotation Loses Idle Receiver Screen, Process Death Shows Empty Host, and Notification Icon Is Non-Monochrome
- **Severity:** Medium
- **File & Line:** `MainActivity.kt`, `AudioCastService.kt`, `res/drawable/ic_stat_cast.xml`
- **Cause:** `onReceiverScreen` used `remember` instead of `rememberSaveable`, system Back exited from `ReceiverScreen`, and notification small icon used `ic_launcher_foreground`.
- **How to Reproduce:** Open a host (idle) and rotate phone; inspect foreground notification icon.
- **Fix (Commit `22c288f`):** Persisted `onReceiverScreen` + host coordinates via `rememberSaveable` with process-death re-hydration, added `BackHandler`, and added `24dp` monochrome `ic_stat_cast.xml`.
- **Status:** `VERIFIED` — Live Android 16 emulator E2E run rotated screen to landscape while idle on `ReceiverScreen` and confirmed `Listen` remained visible (`After landscape rotation, Listen button found: True`), and foreground notification posted cleanly.

#### `AUD-16` — In-App Updater Lacks HTTPS Scheme Enforcement, Concurrency Mutex, ProGuard Rules, and Strict GitHub Cleartext Block
- **Severity:** Medium
- **File & Line:** `AppUpdateManager.kt`, `network_security_config.xml`, `clients/android/app/proguard-rules.pro`
- **Cause:** No `https://` enforcement or redirect check, no `Mutex` serialization, silent `launchInstaller` errors, no GitHub cleartext block, and missing `proguard-rules.pro`.
- **How to Reproduce:** Parse an `http://` release asset or check `network_security_config.xml`.
- **Fix (Commit `611331e`):** Enforced `https://` URLs & redirects, sanitized asset filenames against path traversal, added coroutine `Mutex` + `@Volatile`, surfaced installer errors in `UpdateUiState.Error`, pinned `cleartextTrafficPermitted="false"` on `github.com`/`api.github.com`/`githubusercontent.com`, and added `proguard-rules.pro`.
- **Status:** `VERIFIED` — Unit test `gitHubReleaseParserRejectsNonHttpsAndSanitizesAssetFilename` passed (`16/16`) and debug/release APKs + lint built cleanly.

#### `AUD-17` — Case-Sensitive URL Scheme Parsing & Unvalidated IPv4 Octets in `HostUrlParser` and `/api/admin/qr`
- **Severity:** Medium
- **File & Line:** `Models.kt`, `Models.swift`, `src/server/mod.rs`
- **Cause:** Case-sensitive `removePrefix`, unvalidated IPv4 octets (`999.999.999.999`), and unvalidated `query.ip` in `/api/admin/qr`.
- **How to Reproduce:** Parse `HTTP://192.168.1.14:8080` or `999.999.999.999`, or call `/api/admin/qr?ip=bad%20host`.
- **Fix (Commit `859bff5`):** Case-insensitive scheme stripping, strict 4-octet `0..255` IPv4 & IPv6/hostname validation in Android/iOS `HostUrlParser`, and `400 Bad Request` host validation in `admin_get_qr`.
- **Status:** `VERIFIED` — Android test `hostUrlParserHandlesCaseInsensitiveSchemesStrictIpv4AndIpv6` (`16/16`), Rust test `server::tests::admin_qr_validates_host_and_rejects_malformed_input` (`31/31`), and live release-binary HTTP checks (`200` / `400`) all passed.

#### `AUD-18` — Desktop Popover Vertical Clipping on Small/High-DPI Windows, Stale Adapter List, Stuck Kick Button, and Tray Label
- **Severity:** Medium
- **File & Line:** `web/admin.html`, `src/tray.rs`, `src/desktop.rs`
- **Cause:** `.popover-sheet` lacked `max-height`/`overflow-y: auto`, `Pair phones` didn't refresh interfaces, failed kick left button disabled, and tray label hardcoded `"(Silent Mode)"` without syncing visibility changes.
- **How to Reproduce:** Resize desktop window to `920×660` and open **Settings**.
- **Fix (Commit `0da1f1a`):** Added `max-height: calc(100vh - 68px); overflow-y: auto;` on `.popover-sheet`, added `refreshNetworkAdapters()` when opening `Pair phones`, added `try/catch` reset on `Hold kick` and `ipSelect`, and aligned tray labels with actual virtual-sink availability and window visibility.
- **Status:** `NEEDS-MANUAL-TEST` — Compiled cleanly into Rust debug & release binaries (`0` clippy warnings); interactive desktop window scrolling & System Tray menu require visual manual check on Windows desktop.

---

### Low Severity

#### `AUD-19` — Unbounded `WakeLock.acquire()` Without Safety Timeout (`WakelockTimeout`)
- **Severity:** Low
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/audio/AudioCastService.kt`
- **Cause:** `wakeLock?.acquire()` had no upper-bound timeout.
- **Fix (Commit `87931a9`):** Used a bounded 4-hour safety timeout (`4 * 60 * 60 * 1000L`) with hourly lease renewal in `watchdogJob` for both Synced Native and MP3 Radio playback.
- **Status:** `VERIFIED` — `.\gradlew.bat lintDebug` confirmed `WakelockTimeout` warning is `0`.

#### `AUD-20` — Android/iOS UI & Compose Lint Polish (`Lock X/8` Mismatch, Manual IP Go Button, Header Wrapping, Lambda `Modifier.offset`)
- **Severity:** Low
- **File & Line:** `TactileComponents.kt`, `DiscoverScreen.kt`, `ReceiverScreen.kt`, `AudioCastService.kt`, `AppUpdateManager.kt`, `TactileControls.swift`
- **Cause:** `/8` vs `/12` lock mismatch, missing touch submit button in `SearchExpandBar`, narrow header overflow, and Compose/KTX lint warnings.
- **Fix (Commit `9b6ada7`):** Aligned `/12` counters on Android & iOS, added `Connect to IP` arrow button in `SearchExpandBar`, made `DiscoverScreen` header single-line adaptive, switched animated offsets to lambda `.offset { IntOffset(...) }`, reordered optional `modifier` parameters first, and migrated to `.toUri()`.
- **Status:** `VERIFIED` — `.\gradlew.bat lintDebug` confirmed `0` remaining `ModifierParameter`, `UseOfNonLambdaOffsetOverload`, and `UseKtx` warnings; live Android 16 emulator tapped the new `Connect to IP` button (`[555,140][599,187]`).

#### `AUD-21` — Unwired Android Backup Rules & Obsolete `v26` Resource / SDK Checks (`UnusedResources`, `ObsoleteSdkInt`)
- **Severity:** Low
- **File & Line:** `AndroidManifest.xml`, `backup_rules.xml`, `data_extraction_rules.xml`, `mipmap-anydpi/`, `AppUpdateManager.kt`
- **Fix (Commit `6f8df42`):** Configured DataStore backup rules, wired `fullBackupContent` & `dataExtractionRules` in `AndroidManifest.xml`, moved `mipmap-anydpi-v26` -> `mipmap-anydpi`, and removed redundant `SDK_INT >= O` check.
- **Status:** `VERIFIED` — `.\gradlew.bat lintDebug` confirmed `0` remaining `UnusedResources` and `ObsoleteSdkInt` warnings.

#### `AUD-22` — Duplicate Rust `windows` SDK Crates, Unused Dependencies, and Deprecated `setup-java@v4` CI Action
- **Severity:** Low
- **File & Line:** `Cargo.toml`, `Cargo.lock`, `src/tray.rs`, `clients/android/app/build.gradle.kts`, `clients/android/gradle/libs.versions.toml`, `.github/workflows/{ci.yml,release.yml}`
- **Fix (Commit `54451bf`):** Upgraded `windows` & `windows-core` to `0.62`, dropped unused `axum/macros`, removed unused `lifecycle-viewmodel-compose` and release `ui-tooling-preview`, and upgraded `actions/setup-java@v5`.
- **Status:** `VERIFIED` — `cargo tree -d` verified zero duplicate `windows`/`windows-core` trees; full Rust (`31/31`) and Android (`16/16`) debug & release builds passed.

#### `AUD-23` *(Second-Pass Discovery)* — `SearchExpandBar` Required Second Tap to Focus IP Text Field
- **Severity:** Low
- **File & Line:** `clients/android/app/src/main/kotlin/com/lanaudiocast/ui/components/TactileComponents.kt:618-655`
- **Cause:** Discovered during live Android 16 emulator E2E testing: expanding `SearchExpandBar` revealed `BasicTextField` without requesting input focus.
- **Fix (Commit `352ad6e`):** Attached `FocusRequester` and invoked `focusRequester.requestFocus()` on expansion.
- **Status:** `VERIFIED` — Re-ran Android 16 emulator E2E test (`task-1065`): single tap on `IP / QR` immediately focused the text field, accepted `10.0.2.2:18080`, and surfaced `Connect to IP`.

#### `AUD-24` *(Second-Pass Discovery)* — Web Fallback `listener.html` Displayed `Lock X/8` Despite Locking at 3 Samples
- **Severity:** Low
- **File & Line:** `web/listener.html:620`, `1222`
- **Cause:** Discovered during second-pass static grep: `handleSyncPong` locks at `clockSamples.length >= 3`, while the button text and progress arc divided by `8`.
- **Fix (Commit `01c9dc4`):** Aligned label (`Lock X/3`) and progress arc (`clockSamples.length / 3`) with the 3-sample lock threshold.
- **Status:** `VERIFIED` — Embedded in rebuilt Rust debug & release binaries (`cargo clippy -- -D warnings`, `31/31` tests passed).

---

### Architectural / Protocol Security Review (Design-Gated)

#### `SEC-01` — Open Zero-Config LAN Listener Access & Unencrypted Local Audio Transport
- **Severity:** Low (Architectural Tradeoff on Trusted Private Wi-Fi)
- **File & Line:** `src/main.rs:112`, `src/server/mod.rs:71-78`, `src/server/udp_audio.rs:36`
- **Cause:** Public listener endpoints (`/`, `/api/status`, `/ws/audio`, `/stream.mp3`, UDP `:48291`, UDP `:48292`) allow zero-config unencrypted LAN listening on local Wi-Fi.
- **Existing Mitigations Verified:** Loopback + per-launch 128-bit `X-Desktop-Token` admin protection, `-Profile Private` firewall scoping, live **Connected monitors** roster with **Hold kick** cooldown, and zero hardcoded secrets anywhere in the repository.
- **Why Not Changed Unilaterally:** Mandatory TLS or PIN pairing alters the wire protocol and pairing UI across Windows, Android, iOS, and Web fallback (requires explicit user approval before modifying protocol/UI).
- **Status:** `BY-DESIGN`
