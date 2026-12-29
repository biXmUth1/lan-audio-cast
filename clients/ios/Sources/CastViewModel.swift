import AVFoundation
import Foundation
import MediaPlayer
import SwiftUI
import UIKit

@MainActor
final class CastViewModel: ObservableObject {
    @Published var selectedHost: HostEndpoint?
    @Published var recentHosts: [HostEndpoint] = []
    @Published var phase: PlaybackPhase = .idle
    @Published var statusMessage: String = "Tap listen to lock onto laptop audio"
    @Published var mode: StreamMode = .syncedNative
    @Published var volume: Float = 1.0
    @Published var muted: Bool = false
    @Published var manualOffsetMs: Int = 0
    @Published var autoHwComp: Bool = true
    @Published var autoReconnect: Bool = true
    @Published var route: AudioRouteInfo = AudioRouteInfo()
    @Published var telemetry: SyncTelemetry = SyncTelemetry()
    @Published var pinPromptRequired: Bool = false
    @Published var pinErrorMessage: String? = nil
    @Published var pairingInProgress: Bool = false
    @Published var blockedByHost: Bool = false

    let discovery = LanDiscoveryClient()
    private let tokenStore = KeychainTokenStore()
    private let clockSync = NtpClockSync()
    private let audioEngine: AudioSyncEngine
    private let wsClient: AudioWebSocketClient
    private let udpClient = AudioUdpClient()
    private var mp3Player: AVPlayer?
    private var wantsPlayback = false
    private var reconnectTask: Task<Void, Never>?
    private var watchdogTask: Task<Void, Never>?
    private var lastPcmEpoch: TimeInterval = 0
    private var reconnectAttempt = 0

    private let defaults = UserDefaults.standard
    private let recentKey = "lac_recent_hosts_v1"
    private let offsetsKey = "lac_device_offsets_v1"

    init() {
        self.audioEngine = AudioSyncEngine(clockSync: clockSync)
        self.wsClient = AudioWebSocketClient(clockSync: clockSync)
        self.route = audioEngine.currentRouteInfo()
        loadPersistedState()
        wireCallbacks()
    }

    private func wireCallbacks() {
        audioEngine.onRouteChanged = { [weak self] newRoute in
            Task { @MainActor in
                guard let self else { return }
                self.route = newRoute
                let saved = self.loadOffset(for: newRoute.deviceKey)
                self.manualOffsetMs = saved
                self.audioEngine.manualOffsetMs = saved
            }
        }

        audioEngine.onStats = { [weak self] hwLat, err, rate, under, rms, synced in
            Task { @MainActor in
                guard let self else { return }
                self.telemetry.hwLatencyMs = hwLat
                self.telemetry.syncErrorMs = err
                self.telemetry.pllRate = rate
                self.telemetry.underruns = under
                self.telemetry.audioRms = rms

                if self.wantsPlayback && self.mode == .syncedNative {
                    if !self.telemetry.clockLocked {
                        self.phase = .lockingClock
                        self.statusMessage = "Locking clock (\(min(self.telemetry.lockSamples, 12))/12)…"
                    } else if !synced {
                        self.phase = .buffering
                        self.statusMessage = "Filling sync buffer…"
                    } else {
                        self.phase = .live
                        self.statusMessage = "Locked to \(self.selectedHost?.hostName ?? "host")"
                    }
                }
            }
        }

        wsClient.onAudioFrame = { [weak self] frame in
            guard let self, !self.udpClient.isHealthy else { return }
            self.lastPcmEpoch = Date().timeIntervalSince1970
            self.audioEngine.pushFrame(frame, fromUdp: false)
        }
        udpClient.onAudioFrame = { [weak self] frame in
            self?.lastPcmEpoch = Date().timeIntervalSince1970
            self?.audioEngine.pushFrame(frame, fromUdp: true)
        }
        udpClient.onUdpActive = { [weak self] active in
            Task { @MainActor in
                self?.telemetry.udpActive = active
            }
        }
        udpClient.onFallbackToWs = { [weak self] in
            self?.wsClient.sendUdpFallback()
        }
        wsClient.onSyncConfig = { [weak self] delayMs, autoSync, udpPort, udpToken in
            Task { @MainActor in
                guard let self else { return }
                self.audioEngine.syncDelayMs = delayMs
                self.telemetry.syncDelayMs = delayMs
                if let autoSync {
                    self.telemetry.autoSyncDelay = autoSync
                }
                if let port = udpPort, let tok = udpToken, let hostIp = self.selectedHost?.ip, self.wantsPlayback {
                    self.udpClient.start(hostIp: hostIp, udpPort: port, tokenHex: tok)
                }
            }
        }
        wsClient.onClockUpdated = { [weak self] snap in
            Task { @MainActor in
                guard let self else { return }
                if snap.locked {
                    self.reconnectAttempt = 0
                }
                self.telemetry.clockOffsetMs = snap.clockOffsetMs
                self.telemetry.minRttMs = snap.minRttMs
                self.telemetry.lockSamples = snap.sampleCount
                self.telemetry.clockLocked = snap.locked
            }
        }
        wsClient.onKicked = { [weak self] reason in
            Task { @MainActor in
                guard let self else { return }
                if let hid = self.selectedHost?.hostId {
                    self.tokenStore.removeToken(hostId: hid)
                }
                self.stopPlayback()
                self.blockedByHost = true
                self.phase = .error
                self.statusMessage = reason
            }
        }
        wsClient.onAuthRequired = { [weak self] reason in
            Task { @MainActor in
                guard let self else { return }
                if let hid = self.selectedHost?.hostId {
                    self.tokenStore.removeToken(hostId: hid)
                }
                self.stopPlayback()
                self.pinPromptRequired = true
                self.pinErrorMessage = reason
                self.statusMessage = reason
            }
        }
        wsClient.onBlocked = { [weak self] reason in
            Task { @MainActor in
                guard let self else { return }
                if let hid = self.selectedHost?.hostId {
                    self.tokenStore.removeToken(hostId: hid)
                }
                self.stopPlayback()
                self.blockedByHost = true
                self.phase = .error
                self.statusMessage = reason
            }
        }
        wsClient.onDisconnected = { [weak self] reason in
            Task { @MainActor in
                self?.handleDisconnect(reason: reason)
            }
        }
    }

    func selectHost(_ host: HostEndpoint) {
        if selectedHost?.id != host.id && phase != .idle {
            stopPlayback()
        }
        let scannedPin = host.pairingPin
        var cleanHost = host
        cleanHost.pairingPin = nil
        selectedHost = cleanHost
        pinPromptRequired = false
        pinErrorMessage = nil
        blockedByHost = false
        rememberHost(cleanHost)
        statusMessage = host.live ? "Host is live — tap listen to sync" : "Ready to connect"
        if let scannedPin, !scannedPin.isEmpty {
            startPlayback(host: cleanHost, isRetry: false, scannedPin: scannedPin)
        }
    }

    func togglePlayback() {
        guard let host = selectedHost else { return }
        if phase == .idle || phase == .error {
            startPlayback(host: host)
        } else {
            stopPlayback()
        }
    }

    func submitPairingPin(_ rawPin: String) {
        let clean = String(rawPin.filter { $0.isNumber }.prefix(6))
        guard clean.count == 6 else {
            pinErrorMessage = "Enter all 6 digits from the desktop app."
            return
        }
        guard let host = selectedHost else { return }
        pairingInProgress = true
        pinErrorMessage = nil
        startPlayback(host: host, isRetry: false, scannedPin: clean)
    }

    func dismissPinPrompt() {
        pinPromptRequired = false
        pinErrorMessage = nil
        pairingInProgress = false
        stopPlayback()
        statusMessage = "Pairing cancelled — tap listen when ready"
    }

    func startPlayback(host: HostEndpoint, isRetry: Bool = false, scannedPin: String? = nil) {
        stopTransportsOnly()
        wantsPlayback = true
        blockedByHost = false
        if !isRetry {
            reconnectAttempt = 0
        }
        phase = .connecting
        statusMessage = "Connecting to \(host.hostName)…"

        Task {
            let deviceId = tokenStore.getOrCreateDeviceId()
            var resolvedHostId = host.hostId
            var storedToken = resolvedHostId.flatMap { tokenStore.getToken(hostId: $0) }

            guard var status = await wsClient.fetchStatus(
                host: host,
                checkKick: isRetry,
                listenerToken: storedToken,
                deviceId: deviceId
            ) else {
                handleDisconnect(reason: "Cannot reach \(host.hostName)")
                return
            }
            guard wantsPlayback else { return }

            if let hid = status.host_id, !hid.isEmpty {
                resolvedHostId = hid
            }
            let effectiveHostId = resolvedHostId ?? host.id
            var resolvedHost = host
            resolvedHost.hostId = effectiveHostId
            resolvedHost.pinRequired = status.pin_required ?? false
            resolvedHost.pairingPin = nil
            selectedHost = resolvedHost

            if status.blocked == true || status.kicked == true {
                tokenStore.removeToken(hostId: effectiveHostId)
                stopPlayback()
                blockedByHost = true
                phase = .error
                statusMessage = "Blocked by host — allow this device on the desktop app to reconnect"
                return
            }

            if storedToken == nil {
                storedToken = tokenStore.getToken(hostId: effectiveHostId)
                if let tok = storedToken, status.pin_required == true, status.paired != true {
                    if let rechecked = await wsClient.fetchStatus(
                        host: resolvedHost,
                        checkKick: false,
                        listenerToken: tok,
                        deviceId: deviceId
                    ) {
                        status = rechecked
                        if rechecked.blocked == true || rechecked.kicked == true {
                            tokenStore.removeToken(hostId: effectiveHostId)
                            stopPlayback()
                            blockedByHost = true
                            phase = .error
                            statusMessage = "Blocked by host — allow this device on the desktop app to reconnect"
                            return
                        }
                    }
                }
            }

            if status.pin_required == true && status.paired != true {
                if let pin = scannedPin, !pin.isEmpty {
                    pairingInProgress = true
                    let res = await wsClient.pairWithPin(
                        host: resolvedHost,
                        pin: pin,
                        deviceId: deviceId,
                        deviceName: UIDevice.current.name
                    )
                    guard wantsPlayback else { return }
                    pairingInProgress = false
                    switch res {
                    case .success(let token, let hid, _):
                        tokenStore.saveToken(hostId: hid, rawToken: token)
                        storedToken = token
                        resolvedHost.hostId = hid
                        selectedHost = resolvedHost
                        pinPromptRequired = false
                        pinErrorMessage = nil
                    case .blocked(let msg):
                        tokenStore.removeToken(hostId: effectiveHostId)
                        stopPlayback()
                        blockedByHost = true
                        phase = .error
                        statusMessage = msg
                        return
                    case .invalidPin(let msg), .rateLimited(_, let msg), .networkError(let msg):
                        stopPlayback()
                        pinPromptRequired = true
                        pinErrorMessage = msg
                        statusMessage = msg
                        return
                    }
                } else {
                    if storedToken != nil {
                        tokenStore.removeToken(hostId: effectiveHostId)
                    }
                    stopPlayback()
                    pinPromptRequired = true
                    pinErrorMessage = nil
                    statusMessage = "Enter the 6-digit pairing PIN from the desktop app"
                    return
                }
            }

            pinPromptRequired = false
            pinErrorMessage = nil
            pairingInProgress = false
            telemetry.syncDelayMs = status.sync_delay_ms
            telemetry.autoSyncDelay = status.auto_sync_delay ?? true
            telemetry.mp3Available = status.mp3_available
            audioEngine.syncDelayMs = status.sync_delay_ms

            if !status.live {
                handleDisconnect(reason: "\(resolvedHost.hostName) is idle")
                return
            }

            if mode == .mp3Fallback && status.mp3_available, let mp3Url = resolvedHost.mp3StreamURL {
                var headers: [String: String] = [
                    "User-Agent": AudioWebSocketClient.userAgent(),
                    "X-Device-Id": deviceId,
                ]
                if let tok = storedToken, !tok.isEmpty {
                    headers["X-Listener-Token"] = tok
                }
                let asset = AVURLAsset(url: mp3Url, options: ["AVURLAssetHTTPHeaderFieldsKey": headers])
                let item = AVPlayerItem(asset: asset)
                let player = AVPlayer(playerItem: item)
                player.volume = muted ? 0 : volume
                player.play()
                mp3Player = player
                reconnectAttempt = 0
                phase = .live
                statusMessage = "Live MP3 radio (unsynced fallback)"
            } else {
                do {
                    audioEngine.manualOffsetMs = manualOffsetMs
                    audioEngine.autoHwComp = autoHwComp
                    audioEngine.gain = muted ? 0 : volume
                    try audioEngine.start(hostName: resolvedHost.hostName)
                    phase = .lockingClock
                    statusMessage = "Locking clock to \(resolvedHost.hostName)…"
                    lastPcmEpoch = Date().timeIntervalSince1970
                    wsClient.connect(
                        host: resolvedHost,
                        listenerToken: storedToken,
                        deviceId: deviceId
                    ) { [weak self] in
                        guard let self else { return (AudioRouteInfo(), 0, 0, 0) }
                        return (
                            self.route,
                            self.telemetry.hwLatencyMs,
                            self.telemetry.syncErrorMs ?? 0,
                            Float(self.telemetry.minRttMs ?? 0)
                        )
                    }
                    watchdogTask?.cancel()
                    watchdogTask = Task { [weak self] in
                        while let self, !Task.isCancelled, self.wantsPlayback {
                            try? await Task.sleep(nanoseconds: 1_500_000_000)
                            let stalledFor = Date().timeIntervalSince1970 - self.lastPcmEpoch
                            if self.wantsPlayback && stalledFor > 4.0 {
                                self.handleDisconnect(reason: "Audio stream stalled")
                                break
                            }
                        }
                    }
                } catch {
                    phase = .error
                    statusMessage = "Audio session error: \(error.localizedDescription)"
                    wantsPlayback = false
                }
            }
        }
    }

    func stopPlayback() {
        wantsPlayback = false
        reconnectTask?.cancel()
        stopTransportsOnly()
        phase = .idle
        statusMessage = "Stopped — tap listen to resume sync"
        telemetry.clockLocked = false
        telemetry.lockSamples = 0
        telemetry.syncErrorMs = nil
        telemetry.audioRms = 0
    }

    func setMode(_ newMode: StreamMode) {
        guard mode != newMode else { return }
        mode = newMode
        if let host = selectedHost, wantsPlayback {
            startPlayback(host: host)
        }
    }

    func setVolume(_ v: Float) {
        volume = min(1, max(0, v))
        if volume > 0 { muted = false }
        applyGain()
    }

    func toggleMute() {
        muted.toggle()
        applyGain()
    }

    func setManualOffset(_ ms: Int) {
        manualOffsetMs = min(250, max(-250, ms))
        audioEngine.manualOffsetMs = manualOffsetMs
        saveOffset(manualOffsetMs, for: route.deviceKey)
    }

    func setAutoHwComp(_ enabled: Bool) {
        autoHwComp = enabled
        audioEngine.autoHwComp = enabled
        audioEngine.requestResync()
    }

    func resetAllCalibrations() {
        defaults.removeObject(forKey: offsetsKey)
        manualOffsetMs = 0
        audioEngine.manualOffsetMs = 0
    }

    func forgetHost(_ id: String) {
        recentHosts.removeAll { $0.id == id }
        persistRecentHosts()
    }

    private func applyGain() {
        let eff = muted ? 0 : volume
        audioEngine.gain = eff
        mp3Player?.volume = eff
    }

    private func stopTransportsOnly() {
        watchdogTask?.cancel()
        watchdogTask = nil
        udpClient.stop()
        wsClient.disconnect()
        audioEngine.stop()
        mp3Player?.pause()
        mp3Player = nil
        telemetry.udpActive = false
    }

    private func handleDisconnect(reason: String) {
        guard wantsPlayback else { return }
        stopTransportsOnly()
        guard autoReconnect else {
            wantsPlayback = false
            phase = .error
            statusMessage = reason
            return
        }
        let delaySec = min(5.0, pow(1.6, Double(reconnectAttempt)))
        reconnectAttempt = min(reconnectAttempt + 1, 6)
        phase = .reconnecting
        statusMessage = "\(reason) — retrying in \(String(format: "%.1f", delaySec))s"
        reconnectTask?.cancel()
        reconnectTask = Task {
            try? await Task.sleep(nanoseconds: UInt64(delaySec * 1_000_000_000))
            guard !Task.isCancelled, wantsPlayback, let host = selectedHost else { return }
            startPlayback(host: host, isRetry: true)
        }
    }

    private func loadPersistedState() {
        if let data = defaults.data(forKey: recentKey),
           let decoded = try? JSONDecoder().decode([HostEndpoint].self, from: data) {
            recentHosts = decoded
        }
        manualOffsetMs = loadOffset(for: route.deviceKey)
    }

    private func rememberHost(_ host: HostEndpoint) {
        var list = recentHosts.filter { $0.id != host.id }
        var copy = host
        copy.live = false
        copy.isRecentOnly = true
        list.insert(copy, at: 0)
        recentHosts = Array(list.prefix(8))
        persistRecentHosts()
    }

    private func persistRecentHosts() {
        if let data = try? JSONEncoder().encode(recentHosts) {
            defaults.set(data, forKey: recentKey)
        }
    }

    private func loadOffset(for key: String) -> Int {
        let map = defaults.dictionary(forKey: offsetsKey) as? [String: Int] ?? [:]
        return map[key] ?? 0
    }

    private func saveOffset(_ ms: Int, for key: String) {
        var map = defaults.dictionary(forKey: offsetsKey) as? [String: Int] ?? [:]
        map[key] = ms
        defaults.set(map, forKey: offsetsKey)
    }
}
