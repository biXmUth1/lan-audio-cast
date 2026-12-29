import Foundation
import QuartzCore
import UIKit

final class AudioWebSocketClient {
    private let clockSync: NtpClockSync
    private let session: URLSession
    private var task: URLSessionWebSocketTask?
    private var pingTimer: Timer?
    private var telemetryTimer: Timer?
    private var burstCount = 0

    var onAudioFrame: ((DecodedAudioFrame) -> Void)?
    var onSyncConfig: ((_ syncDelayMs: Int, _ autoSyncDelay: Bool?, _ udpPort: UInt16?, _ udpToken: String?) -> Void)?
    var onClockUpdated: ((NtpClockSync.Snapshot) -> Void)?
    var onKicked: ((String) -> Void)?
    var onDisconnected: ((String) -> Void)?
    private var kickedByHost = false

    init(clockSync: NtpClockSync) {
        self.clockSync = clockSync
        let cfg = URLSessionConfiguration.default
        cfg.waitsForConnectivity = false
        cfg.timeoutIntervalForRequest = 5
        self.session = URLSession(configuration: cfg)
    }

    func fetchStatus(host: HostEndpoint, checkKick: Bool = false) async -> PublicStatusDTO? {
        guard var components = URLComponents(string: "\(host.httpBaseURL?.absoluteString ?? "")/api/status") else {
            return nil
        }
        if checkKick {
            components.queryItems = [URLQueryItem(name: "check_kick", value: "1")]
        }
        guard let url = components.url else { return nil }
        var req = URLRequest(url: url)
        req.cachePolicy = .reloadIgnoringLocalCacheData
        req.setValue(Self.userAgent(), forHTTPHeaderField: "User-Agent")
        guard let (data, resp) = try? await session.data(for: req),
              let http = resp as? HTTPURLResponse, http.statusCode == 200 else {
            return nil
        }
        return try? JSONDecoder().decode(PublicStatusDTO.self, from: data)
    }

    func connect(
        host: HostEndpoint,
        telemetryProvider: @escaping () -> (route: AudioRouteInfo, hwLatencyMs: Float, syncErrorMs: Float, rttMs: Float)
    ) {
        disconnect()
        clockSync.reset()
        kickedByHost = false
        guard let url = host.wsAudioURL else { return }

        var req = URLRequest(url: url)
        req.setValue(Self.userAgent(), forHTTPHeaderField: "User-Agent")
        let ws = session.webSocketTask(with: req)
        task = ws
        burstCount = 0
        ws.resume()
        receiveLoop(ws: ws)
        scheduleNextPing(ws: ws)

        DispatchQueue.main.async { [weak self] in
            self?.telemetryTimer?.invalidate()
            self?.telemetryTimer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { [weak self] _ in
                guard let self, self.task === ws else { return }
                let snap = telemetryProvider()
                let payload: [String: Any] = [
                    "type": "client_telemetry",
                    "client_kind": "ios_native",
                    "device_name": UIDevice.current.name,
                    "output_route": snap.route.kind.rawValue,
                    "output_name": snap.route.name,
                    "hw_latency_ms": snap.hwLatencyMs,
                    "sync_error_ms": snap.syncErrorMs,
                    "rtt_ms": snap.rttMs,
                ]
                if let data = try? JSONSerialization.data(withJSONObject: payload),
                   let str = String(data: data, encoding: .utf8) {
                    ws.send(.string(str)) { _ in }
                }
            }
        }
    }

    func disconnect() {
        pingTimer?.invalidate()
        pingTimer = nil
        telemetryTimer?.invalidate()
        telemetryTimer = nil
        task?.cancel(with: .normalClosure, reason: nil)
        task = nil
    }

    func sendUdpFallback() {
        task?.send(.string("{\"type\":\"udp_fallback\"}")) { _ in }
    }

    private func scheduleNextPing(ws: URLSessionWebSocketTask) {
        guard task === ws else { return }
        let t1 = CACurrentMediaTime() * 1000.0
        ws.send(.string("{\"type\":\"sync_ping\",\"t1\":\(t1)}")) { _ in }
        burstCount += 1
        let delaySec = burstCount < 12 ? 0.06 : 1.0
        DispatchQueue.main.async { [weak self] in
            self?.pingTimer?.invalidate()
            self?.pingTimer = Timer.scheduledTimer(withTimeInterval: delaySec, repeats: false) { [weak self] _ in
                self?.scheduleNextPing(ws: ws)
            }
        }
    }

    private func receiveLoop(ws: URLSessionWebSocketTask) {
        ws.receive { [weak self] result in
            guard let self, self.task === ws else { return }
            switch result {
            case .success(let message):
                switch message {
                case .string(let text):
                    self.handleText(text)
                case .data(let data):
                    if let frame = PcmFrameParser.parse(data) {
                        self.onAudioFrame?(frame)
                    }
                @unknown default:
                    break
                }
                self.receiveLoop(ws: ws)
            case .failure(let err):
                let wasKicked = self.kickedByHost || ws.closeCode.rawValue == 4000
                self.disconnect()
                if wasKicked {
                    self.onKicked?("Disconnected by host")
                } else {
                    self.onDisconnected?(err.localizedDescription)
                }
            }
        }
    }

    private func handleText(_ text: String) {
        guard let data = text.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let type = obj["type"] as? String else { return }

        if type == "sync_pong",
           let t1 = obj["t1"] as? Double,
           let t2 = obj["t2"] as? Double,
           let t3 = obj["t3"] as? Double {
            let t4 = CACurrentMediaTime() * 1000.0
            if let delayMs = obj["sync_delay_ms"] as? Int {
                onSyncConfig?(delayMs, nil, nil, nil)
            }
            let snap = clockSync.onPong(t1Ms: t1, t2Ms: t2, t3Ms: t3, t4Ms: t4)
            onClockUpdated?(snap)
        } else if type == "sync_config", let delayMs = obj["sync_delay_ms"] as? Int {
            let autoSync = obj["auto_sync_delay"] as? Bool
            let udpPort = (obj["udp_audio_port"] as? Int).flatMap { (1...65535).contains($0) ? UInt16($0) : nil }
            let udpToken = obj["udp_token"] as? String
            onSyncConfig?(delayMs, autoSync, udpPort, udpToken)
        } else if type == "kicked" {
            let reason = obj["reason"] as? String ?? "Disconnected by host"
            kickedByHost = true
            disconnect()
            onKicked?(reason)
        }
    }

    private static func userAgent() -> String {
        "LanAudioCast-iOS/0.3.0 (\(UIDevice.current.model); iOS \(UIDevice.current.systemVersion))"
    }
}
