import Foundation
import QuartzCore
import UIKit

enum PairResult {
    case success(token: String, hostId: String, deviceId: String)
    case invalidPin(String)
    case blocked(String)
    case rateLimited(retryAfterSecs: Int, message: String)
    case networkError(String)
}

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
    var onAuthRequired: ((String) -> Void)?
    var onBlocked: ((String) -> Void)?
    var onDisconnected: ((String) -> Void)?
    private var kickedByHost = false

    init(clockSync: NtpClockSync) {
        self.clockSync = clockSync
        let cfg = URLSessionConfiguration.default
        cfg.waitsForConnectivity = false
        cfg.timeoutIntervalForRequest = 5
        self.session = URLSession(configuration: cfg)
    }

    func fetchStatus(
        host: HostEndpoint,
        checkKick: Bool = false,
        listenerToken: String? = nil,
        deviceId: String? = nil
    ) async -> PublicStatusDTO? {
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
        if let listenerToken, !listenerToken.isEmpty {
            req.setValue(listenerToken, forHTTPHeaderField: "X-Listener-Token")
        }
        if let deviceId, !deviceId.isEmpty {
            req.setValue(deviceId, forHTTPHeaderField: "X-Device-Id")
        }
        guard let (data, resp) = try? await session.data(for: req),
              let http = resp as? HTTPURLResponse, http.statusCode == 200 else {
            return nil
        }
        return try? JSONDecoder().decode(PublicStatusDTO.self, from: data)
    }

    func pairWithPin(host: HostEndpoint, pin: String, deviceId: String, deviceName: String) async -> PairResult {
        guard let base = host.httpBaseURL,
              let url = URL(string: "\(base.absoluteString)/api/pair") else {
            return .networkError("Invalid host URL")
        }
        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.setValue(Self.userAgent(), forHTTPHeaderField: "User-Agent")
        req.setValue(deviceId, forHTTPHeaderField: "X-Device-Id")
        let body: [String: String] = [
            "pin": pin.trimmingCharacters(in: .whitespacesAndNewlines),
            "device_id": deviceId,
            "device_name": deviceName,
        ]
        req.httpBody = try? JSONSerialization.data(withJSONObject: body)

        do {
            let (data, resp) = try await session.data(for: req)
            guard let http = resp as? HTTPURLResponse else {
                return .networkError("Unexpected response from host")
            }
            let obj = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
            let errText = obj?["error"] as? String
            switch http.statusCode {
            case 200:
                if let tok = obj?["token"] as? String, !tok.isEmpty {
                    let hostId = (obj?["host_id"] as? String) ?? host.hostId ?? host.id
                    let devId = (obj?["device_id"] as? String) ?? deviceId
                    return .success(token: tok, hostId: hostId, deviceId: devId)
                }
                return .networkError("Host returned an empty pairing token")
            case 401:
                return .invalidPin(errText ?? "Incorrect pairing PIN.")
            case 403:
                return .blocked(errText ?? "This device was blocked by the host. Allow it on the desktop app first.")
            case 429:
                let retry = Int(http.value(forHTTPHeaderField: "Retry-After") ?? "")
                    ?? (obj?["retry_after_secs"] as? Int)
                    ?? 60
                return .rateLimited(
                    retryAfterSecs: retry,
                    message: errText ?? "Too many incorrect PIN attempts. Wait \(retry)s and try again."
                )
            default:
                return .networkError(errText ?? "Pairing failed (HTTP \(http.statusCode))")
            }
        } catch {
            return .networkError(error.localizedDescription)
        }
    }

    func connect(
        host: HostEndpoint,
        listenerToken: String? = nil,
        deviceId: String? = nil,
        telemetryProvider: @escaping () -> (route: AudioRouteInfo, hwLatencyMs: Float, syncErrorMs: Float, rttMs: Float)
    ) {
        disconnect()
        clockSync.reset()
        kickedByHost = false
        guard let url = host.wsAudioURL else { return }

        var req = URLRequest(url: url)
        req.setValue(Self.userAgent(), forHTTPHeaderField: "User-Agent")
        if let listenerToken, !listenerToken.isEmpty {
            req.setValue(listenerToken, forHTTPHeaderField: "X-Listener-Token")
        }
        if let deviceId, !deviceId.isEmpty {
            req.setValue(deviceId, forHTTPHeaderField: "X-Device-Id")
        }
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
                let statusCode = (ws.response as? HTTPURLResponse)?.statusCode
                let closeRaw = ws.closeCode.rawValue
                let wasKicked = self.kickedByHost || closeRaw == 4000
                let wasReset = closeRaw == 4001
                self.disconnect()
                if wasReset || statusCode == 401 {
                    self.onAuthRequired?("Pairing PIN required.")
                } else if statusCode == 403 {
                    self.onBlocked?("Blocked by host — allow this device on the desktop app to reconnect.")
                } else if wasKicked {
                    self.onKicked?("Blocked by host — allow this device on the desktop app to reconnect.")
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
            let reason = obj["reason"] as? String ?? "Blocked by host"
            kickedByHost = true
            disconnect()
            onKicked?(reason)
        } else if type == "pairing_reset" {
            let reason = obj["reason"] as? String ?? "Host forgot all paired devices — enter the new pairing PIN."
            kickedByHost = true
            disconnect()
            onAuthRequired?(reason)
        }
    }

    static func userAgent() -> String {
        "LanAudioCast-iOS/0.4.1 (\(UIDevice.current.model); iOS \(UIDevice.current.systemVersion))"
    }
}
