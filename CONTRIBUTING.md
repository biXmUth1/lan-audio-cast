# Contributing to LAN Audio Cast

Thanks for contributing to **LAN Audio Cast**!

## Maintainers
- **Owner & Main Developer:** [@biXmUth1](https://github.com/biXmUth1)
- **Co-Developer:** [@STJAMI](https://github.com/STJAMI)

## Workflow Guidelines
1. **Work on a feature branch** (e.g., `ui-upgrade`, `fix/audio-sync`, `feat/ios-qr`) rather than committing directly to `main`.
2. **Never force-push or rewrite history** on shared branches.
3. **Preserve Windows speaker restoration safety:** Any changes touching `src/audio/policy.rs`, `src/stream/hub.rs`, or `src/main.rs` must maintain emergency speaker restoration on Stop, Ctrl+C, Exit, and panic.
4. **Keep browser fallback backward-compatible:** New WebSocket text control frames (such as `client_telemetry` or `kicked`) should degrade cleanly for older clients.

## Local Verification Before Opening a PR

### Rust Host (Windows)
```powershell
cargo test --locked
cargo build --locked
```

### Android App
```powershell
cd clients\android
.\gradlew.bat testDebugUnitTest assembleDebug
```

### iOS App (macOS)
```bash
cd clients/ios
xcodegen generate
xcodebuild -project LanAudioCast.xcodeproj -scheme LanAudioCast -destination 'generic/platform=iOS Simulator' CODE_SIGNING_ALLOWED=NO build
```
