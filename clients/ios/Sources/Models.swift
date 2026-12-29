import Foundation

struct HostEndpoint: Identifiable, Codable, Equatable, Hashable {
    var id: String { "\(ip):\(port)" }
    let ip: String
    let port: Int
    var hostName: String
    var hostId: String? = nil
    var pinRequired: Bool = true
    var live: Bool
    var sampleRate: Int
    var channels: Int
    var lastSeenEpoch: TimeInterval
    var isRecentOnly: Bool
    /// Transient QR-scanned PIN — intentionally omitted from CodingKeys so it is never persisted.
    var pairingPin: String? = nil

    enum CodingKeys: String, CodingKey {
        case ip, port, hostName, hostId, pinRequired, live, sampleRate, channels, lastSeenEpoch, isRecentOnly
    }

    var httpBaseURL: URL? { URL(string: "http://\(ip):\(port)") }
    var wsAudioURL: URL? { URL(string: "ws://\(ip):\(port)/ws/audio") }
    var mp3StreamURL: URL? { URL(string: "http://\(ip):\(port)/stream.mp3") }
}

struct DiscoveryBeaconDTO: Codable {
    let app: String
    let version: String?
    let protocol_version: Int?
    let host_id: String?
    let pin_required: Bool?
    let host_name: String?
    let ip: String?
    let port: Int?
    let live: Bool?
    let sample_rate: Int?
    let channels: Int?
}

struct PublicStatusDTO: Codable {
    let version: String?
    let protocol_version: Int?
    let host_id: String?
    let pin_required: Bool?
    let paired: Bool?
    let blocked: Bool?
    let live: Bool
    let sample_rate: Int
    let channels: Int
    let sync_delay_ms: Int
    let auto_sync_delay: Bool?
    let master_delay_ms: Int
    let mp3_available: Bool
    let client_count: Int
    let kicked: Bool?
}

enum OutputRouteKind: String {
    case speaker
    case wired
    case usb
    case bluetooth
    case unknown

    var displayLabel: String {
        switch self {
        case .speaker: return "iPhone speaker"
        case .wired: return "Wired headphones"
        case .usb: return "USB audio DAC"
        case .bluetooth: return "Bluetooth audio"
        case .unknown: return "Audio output"
        }
    }
}

struct AudioRouteInfo: Equatable {
    var kind: OutputRouteKind = .speaker
    var name: String = "iPhone speaker"
    var deviceKey: String = "speaker:builtin"
}

enum StreamMode: String, Codable, CaseIterable {
    case syncedNative
    case mp3Fallback
}

enum PlaybackPhase: Equatable {
    case idle
    case connecting
    case lockingClock
    case buffering
    case live
    case reconnecting
    case error
}

struct SyncTelemetry: Equatable {
    var clockOffsetMs: Double = 0
    var minRttMs: Double? = nil
    var lockSamples: Int = 0
    var clockLocked: Bool = false
    var hwLatencyMs: Float = 0
    var syncErrorMs: Float? = nil
    var pllRate: Float = 1.0
    var underruns: Int = 0
    var audioRms: Float = 0
    var syncDelayMs: Int = 80
    var mp3Available: Bool = true
    var udpActive: Bool = false
    var autoSyncDelay: Bool = true
}

struct DecodedAudioFrame {
    let seq: UInt32
    let sampleRate: Int
    let captureTsUs: Int64
    let samples: [Int16]
    let stereoFrames: Int
}

enum PcmFrameParser {
    static let headerBytes = 16

    static func parse(_ data: Data) -> DecodedAudioFrame? {
        guard data.count > headerBytes else { return nil }
        let pcmByteLen = data.count - headerBytes
        guard pcmByteLen % 4 == 0 else { return nil }
        let stereoFrames = pcmByteLen / 4
        guard stereoFrames > 0 else { return nil }

        let seq: UInt32 = data.withUnsafeBytes { raw in
            UInt32(littleEndian: raw.loadUnaligned(fromByteOffset: 0, as: UInt32.self))
        }
        let srRaw: UInt32 = data.withUnsafeBytes { raw in
            UInt32(littleEndian: raw.loadUnaligned(fromByteOffset: 4, as: UInt32.self))
        }
        let sampleRate: Int
        if srRaw == 0 {
            sampleRate = 48_000
        } else if (8_000...192_000).contains(srRaw) {
            sampleRate = Int(srRaw)
        } else {
            return nil
        }
        let captureTsUs: Int64 = data.withUnsafeBytes { raw in
            Int64(littleEndian: raw.loadUnaligned(fromByteOffset: 8, as: Int64.self))
        }
        guard captureTsUs >= 0 else { return nil }

        var samples = [Int16](repeating: 0, count: stereoFrames * 2)
        data.withUnsafeBytes { raw in
            for i in 0..<(stereoFrames * 2) {
                let v = raw.loadUnaligned(fromByteOffset: headerBytes + i * 2, as: Int16.self)
                samples[i] = Int16(littleEndian: v)
            }
        }

        return DecodedAudioFrame(
            seq: seq,
            sampleRate: sampleRate,
            captureTsUs: captureTsUs,
            samples: samples,
            stereoFrames: stereoFrames
        )
    }
}

enum HostUrlParser {
    private static func isValidIpv4(_ candidate: String) -> Bool {
        let octets = candidate.split(separator: ".", omittingEmptySubsequences: false)
        guard octets.count == 4 else { return false }
        for part in octets {
            guard !part.isEmpty, part.count <= 3, part.allSatisfy({ $0.isNumber }),
                  let val = Int(part), (0...255).contains(val) else {
                return false
            }
        }
        return true
    }

    static func parse(_ raw: String) -> HostEndpoint? {
        let trimmedRaw = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        var extractedPin: String? = nil
        if let hashIdx = trimmedRaw.firstIndex(of: "#") {
            let fragment = String(trimmedRaw[trimmedRaw.index(after: hashIdx)...])
            for pair in fragment.split(separator: "&") {
                let kv = pair.split(separator: "=", maxSplits: 1)
                if kv.count == 2,
                   kv[0].lowercased() == "pin",
                   kv[1].count == 6,
                   kv[1].allSatisfy({ $0.isNumber }) {
                    extractedPin = String(kv[1])
                    break
                }
            }
        }

        var cleaned = trimmedRaw
        for prefix in ["http://", "https://", "ws://", "wss://", "lan-audio-cast://"] {
            if cleaned.lowercased().hasPrefix(prefix) {
                cleaned = String(cleaned.dropFirst(prefix.count))
                break
            }
        }
        if let hash = cleaned.firstIndex(of: "#") {
            cleaned = String(cleaned[..<hash])
        }
        if let query = cleaned.firstIndex(of: "?") {
            cleaned = String(cleaned[..<query])
        }
        if let slash = cleaned.firstIndex(of: "/") {
            cleaned = String(cleaned[..<slash])
        }
        cleaned = cleaned.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleaned.isEmpty else { return nil }

        let parts = cleaned.split(separator: ":", omittingEmptySubsequences: false)
        guard parts.count <= 2 else { return nil }
        let host = String(parts[0]).trimmingCharacters(in: .whitespaces)
        guard !host.isEmpty else { return nil }

        if host.allSatisfy({ $0.isNumber || $0 == "." }) {
            guard isValidIpv4(host) else { return nil }
        } else {
            guard host.contains(where: { $0.isLetter }),
                  !host.contains(".."),
                  host.range(of: "^[A-Za-z0-9](?:[A-Za-z0-9._-]{0,251}[A-Za-z0-9])?$", options: .regularExpression) != nil else {
                return nil
            }
        }

        var port = 8080
        if parts.count == 2 {
            guard let p = Int(parts[1]), (1...65535).contains(p) else { return nil }
            port = p
        }

        return HostEndpoint(
            ip: host,
            port: port,
            hostName: host,
            hostId: nil,
            pinRequired: true,
            live: false,
            sampleRate: 48_000,
            channels: 2,
            lastSeenEpoch: Date().timeIntervalSince1970,
            isRecentOnly: false,
            pairingPin: extractedPin
        )
    }
}
