import Darwin
import Foundation

/// Optional UDP :48292 audio fast-path client on iOS (MTU-safe 5ms PCM packets with WS fallback).
final class AudioUdpClient {
    private static let heartbeatMagic: [UInt8] = [0x4C, 0x41, 0x43, 0x55] // "LACU"
    private static let ackMagic: [UInt8] = [0x4C, 0x41, 0x43, 0x41]       // "LACA"

    var onAudioFrame: ((DecodedAudioFrame) -> Void)?
    var onUdpActive: ((Bool) -> Void)?
    var onFallbackToWs: (() -> Void)?

    private let queue = DispatchQueue(label: "com.lanaudiocast.udp", qos: .userInteractive)
    private let stateLock = NSLock()
    private var healthyState = false
    private var fd: Int32 = -1
    private var running = false

    var isHealthy: Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        return healthyState
    }

    private func setHealthy(_ value: Bool) {
        stateLock.lock()
        healthyState = value
        stateLock.unlock()
    }

    func start(hostIp: String, udpPort: UInt16, tokenHex: String) {
        stop()
        guard let token = UInt64(tokenHex.trimmingCharacters(in: .whitespacesAndNewlines), radix: 16) else { return }

        var packet = Data(Self.heartbeatMagic)
        var le = token.littleEndian
        withUnsafeBytes(of: &le) { packet.append(contentsOf: $0) }
        let hbBytes = [UInt8](packet)

        running = true
        queue.async { [weak self] in
            self?.runLoop(hostIp: hostIp, udpPort: udpPort, hbBytes: hbBytes)
        }
    }

    func stop() {
        running = false
        setHealthy(false)
        queue.async { [weak self] in
            guard let self else { return }
            if self.fd >= 0 {
                close(self.fd)
                self.fd = -1
            }
            DispatchQueue.main.async { self.onUdpActive?(false) }
        }
    }

    private func runLoop(hostIp: String, udpPort: UInt16, hbBytes: [UInt8]) {
        let sock = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP)
        guard sock >= 0 else { return }
        fd = sock

        var tv = timeval(tv_sec: 0, tv_usec: 250_000)
        setsockopt(sock, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))

        var dest = sockaddr_in()
        dest.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        dest.sin_family = sa_family_t(AF_INET)
        dest.sin_port = udpPort.bigEndian
        guard inet_pton(AF_INET, hostIp, &dest.sin_addr) == 1 else {
            close(sock)
            fd = -1
            DispatchQueue.main.async { self.onFallbackToWs?() }
            return
        }

        let connectRc = withUnsafePointer(to: &dest) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                Darwin.connect(sock, sa, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        guard connectRc == 0 else {
            close(sock)
            fd = -1
            DispatchQueue.main.async { self.onFallbackToWs?() }
            return
        }

        let startEpoch = Date().timeIntervalSince1970
        var lastHbEpoch: TimeInterval = 0
        var lastAudioEpoch: TimeInterval = 0
        var udpHealthy = false
        var buf = [UInt8](repeating: 0, count: 1536)

        while running {
            let now = Date().timeIntervalSince1970
            let hbInterval = udpHealthy ? 1.5 : 0.12
            if now - lastHbEpoch >= hbInterval {
                _ = send(sock, hbBytes, hbBytes.count, 0)
                lastHbEpoch = now
            }

            let n = recv(sock, &buf, buf.count, 0)
            if n > 0 {
                let data = Data(buf[0..<n])
                if n >= 12 && Array(buf[0..<4]) == Self.ackMagic {
                    if !udpHealthy {
                        udpHealthy = true
                        setHealthy(true)
                        lastAudioEpoch = now
                        DispatchQueue.main.async { self.onUdpActive?(true) }
                    }
                    continue
                }
                if let frame = PcmFrameParser.parse(data) {
                    if !udpHealthy {
                        udpHealthy = true
                        setHealthy(true)
                        DispatchQueue.main.async { self.onUdpActive?(true) }
                    }
                    lastAudioEpoch = now
                    onAudioFrame?(frame)
                }
            } else {
                let cur = Date().timeIntervalSince1970
                if (!udpHealthy && cur - startEpoch > 0.65) ||
                   (udpHealthy && lastAudioEpoch > 0 && cur - lastAudioEpoch > 0.7) {
                    running = false
                    setHealthy(false)
                    DispatchQueue.main.async {
                        self.onUdpActive?(false)
                        self.onFallbackToWs?()
                    }
                    break
                }
            }
        }

        if fd >= 0 {
            close(fd)
            fd = -1
        }
    }
}
