import Darwin
import Foundation

/// Lightweight BSD UDP discovery client listening on port 48291 and broadcasting LAN probes.
final class LanDiscoveryClient: ObservableObject {
    static let discoveryPort: UInt16 = 48_291
    static let probeMagic = "LAN_AUDIO_CAST_DISCOVER"

    @Published var hosts: [HostEndpoint] = []
    @Published var isScanning: Bool = false

    private var fd: Int32 = -1
    private var queue = DispatchQueue(label: "com.lanaudiocast.discovery", qos: .utility)
    private var running = false
    private var discovered: [String: HostEndpoint] = [:]

    func start() {
        guard !running else { return }
        running = true
        DispatchQueue.main.async { self.isScanning = true }

        queue.async { [weak self] in
            self?.runLoop()
        }
    }

    func stop() {
        running = false
        queue.async { [weak self] in
            guard let self else { return }
            if self.fd >= 0 {
                close(self.fd)
                self.fd = -1
            }
        }
        DispatchQueue.main.async { self.isScanning = false }
    }

    func sendProbe() {
        queue.async { [weak self] in
            guard let self, self.fd >= 0 else { return }
            self.broadcastProbe(socketFd: self.fd)
        }
    }

    private func runLoop() {
        let sock = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP)
        guard sock >= 0 else { return }
        fd = sock

        var yes: Int32 = 1
        setsockopt(sock, SOL_SOCKET, SO_REUSEADDR, &yes, socklen_t(MemoryLayout<Int32>.size))
        setsockopt(sock, SOL_SOCKET, SO_REUSEPORT, &yes, socklen_t(MemoryLayout<Int32>.size))
        setsockopt(sock, SOL_SOCKET, SO_BROADCAST, &yes, socklen_t(MemoryLayout<Int32>.size))

        var tv = timeval(tv_sec: 0, tv_usec: 350_000)
        setsockopt(sock, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))

        var bindAddr = sockaddr_in()
        bindAddr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        bindAddr.sin_family = sa_family_t(AF_INET)
        bindAddr.sin_port = Self.discoveryPort.bigEndian
        bindAddr.sin_addr = in_addr(s_addr: INADDR_ANY.bigEndian)

        let bound = withUnsafePointer(to: &bindAddr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                bind(sock, sa, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        if bound != 0 {
            // Fallback to ephemeral port if 48291 is busy
            bindAddr.sin_port = 0
            _ = withUnsafePointer(to: &bindAddr) { ptr in
                ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                    bind(sock, sa, socklen_t(MemoryLayout<sockaddr_in>.size))
                }
            }
        }

        var lastProbe: TimeInterval = 0
        var buf = [UInt8](repeating: 0, count: 1024)

        while running {
            let now = Date().timeIntervalSince1970
            if now - lastProbe >= 1.8 {
                broadcastProbe(socketFd: sock)
                lastProbe = now
            }

            var peer = sockaddr_in()
            var peerLen = socklen_t(MemoryLayout<sockaddr_in>.size)
            let n = withUnsafeMutablePointer(to: &peer) { ptr in
                ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                    recvfrom(sock, &buf, buf.count, 0, sa, &peerLen)
                }
            }

            if n > 0 {
                let data = Data(buf[0..<n])
                let senderIp = String(cString: inet_ntoa(peer.sin_addr))
                if let dto = try? JSONDecoder().decode(DiscoveryBeaconDTO.self, from: data),
                   dto.app == "lan-audio-cast" {
                    let resolvedIp: String
                    if let dIp = dto.ip, !dIp.isEmpty, dIp != "127.0.0.1" {
                        let dPrefix = dIp.split(separator: ".").prefix(3).joined(separator: ".")
                        let sPrefix = senderIp.split(separator: ".").prefix(3).joined(separator: ".")
                        resolvedIp = (!senderIp.isEmpty && dPrefix != sPrefix) ? senderIp : dIp
                    } else {
                        resolvedIp = senderIp
                    }
                    let port = dto.port ?? 8080
                    guard (1...65535).contains(port) else { continue }
                    let host = HostEndpoint(
                        ip: resolvedIp,
                        port: port,
                        hostName: (dto.host_name?.isEmpty == false ? dto.host_name! : resolvedIp),
                        hostId: (dto.host_id?.isEmpty == false ? dto.host_id : nil),
                        pinRequired: dto.pin_required ?? false,
                        live: dto.live ?? false,
                        sampleRate: dto.sample_rate ?? 48_000,
                        channels: dto.channels ?? 2,
                        lastSeenEpoch: now,
                        isRecentOnly: false
                    )
                    discovered[host.id] = host
                    publishHosts(now: now)
                }
            } else {
                publishHosts(now: now)
            }
        }

        if fd >= 0 {
            close(fd)
            fd = -1
        }
        running = false
    }

    private func publishHosts(now: TimeInterval) {
        discovered = discovered.filter { now - $0.value.lastSeenEpoch <= 6.5 }
        let sorted = discovered.values.sorted { ($0.live ? 1 : 0) > ($1.live ? 1 : 0) }
        DispatchQueue.main.async { [weak self] in
            self?.hosts = sorted
        }
    }

    private func broadcastProbe(socketFd: Int32) {
        var dest = sockaddr_in()
        dest.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        dest.sin_family = sa_family_t(AF_INET)
        dest.sin_port = Self.discoveryPort.bigEndian
        dest.sin_addr = in_addr(s_addr: INADDR_BROADCAST.bigEndian)

        let bytes = Array(Self.probeMagic.utf8)
        withUnsafePointer(to: &dest) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                _ = sendto(socketFd, bytes, bytes.count, 0, sa, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
    }
}
