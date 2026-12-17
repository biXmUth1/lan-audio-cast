import AVFoundation
import Foundation
import MediaPlayer
import SwiftUI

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

    let discovery = LanDiscoveryClient()
    private let clockSync = NtpClockSync()
    private let audioEngine: AudioSyncEngine
    private let wsClient: AudioWebSocketClient
    private var mp3Player: AVPlayer?
    private var wantsPlayback = false
    private var reconnectTask: Task<Void, Never>?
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
                        self.statusMessage = "Locking clock (\(min(self.telemetry.lockSamples, 8))/8)…"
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
            self?.audioEngine.pushFrame(frame)
        }
        wsClient.onSyncConfig = { [weak self] delayMs in
            Task { @MainActor in
                self?.audioEngine.syncDelayMs = delayMs
                self?.telemetry.syncDelayMs = delayMs
            }
        }
        wsClient.onClockUpdated = { [weak self] snap in
            Task { @MainActor in
                self?.telemetry.clockOffsetMs = snap.clockOffsetMs
                self?.telemetry.minRttMs = snap.minRttMs
                self?.telemetry.lockSamples = snap.sampleCount
                self?.telemetry.clockLocked = snap.locked
            }
        }
        wsClient.onKicked = { [weak self] reason in
            Task { @MainActor in
                guard let self else { return }
                self.stopPlayback()
                self.statusMessage = "\(reason) — tap Listen to reconnect"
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
        selectedHost = host
        rememberHost(host)
        statusMessage = host.live ? "Host is live — tap listen to sync" : "Ready to connect"
    }

    func togglePlayback() {
        guard let host = selectedHost else { return }
        if phase == .idle || phase == .error {
            startPlayback(host: host)
        } else {
            stopPlayback()
        }
    }

    func startPlayback(host: HostEndpoint) {
        stopTransportsOnly()
        wantsPlayback = true
        reconnectAttempt = 0
        phase = .connecting
        statusMessage = "Connecting to \(host.hostName)…"

        Task {
            guard let status = await wsClient.fetchStatus(host: host) else {
                handleDisconnect(reason: "Cannot reach \(host.hostName)")
                return
            }
            guard wantsPlayback else { return }
            telemetry.syncDelayMs = status.sync_delay_ms
            telemetry.mp3Available = status.mp3_available
            audioEngine.syncDelayMs = status.sync_delay_ms

            if !status.live {
                handleDisconnect(reason: "\(host.hostName) is idle")
                return
            }

            if mode == .mp3Fallback && status.mp3_available, let mp3Url = host.mp3StreamURL {
                let item = AVPlayerItem(url: mp3Url)
                let player = AVPlayer(playerItem: item)
                player.volume = muted ? 0 : volume
                player.play()
                mp3Player = player
                phase = .live
                statusMessage = "Live MP3 radio (unsynced fallback)"
            } else {
                do {
                    audioEngine.manualOffsetMs = manualOffsetMs
                    audioEngine.autoHwComp = autoHwComp
                    audioEngine.gain = muted ? 0 : volume
                    try audioEngine.start(hostName: host.hostName)
                    phase = .lockingClock
                    statusMessage = "Locking clock to \(host.hostName)…"
                    wsClient.connect(host: host) { [weak self] in
                        guard let self else { return (AudioRouteInfo(), 0, 0, 0) }
                        return (
                            self.route,
                            self.telemetry.hwLatencyMs,
                            self.telemetry.syncErrorMs ?? 0,
                            Float(self.telemetry.minRttMs ?? 0)
                        )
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
        wsClient.disconnect()
        audioEngine.stop()
        mp3Player?.pause()
        mp3Player = nil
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
            startPlayback(host: host)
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
