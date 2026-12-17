import AVFoundation
import Foundation
import MediaPlayer
import QuartzCore

/// Real-time CoreAudio pull engine using AVAudioEngine + AVAudioSourceNode + AVAudioSession.outputLatency
/// for hardware-accurate multi-phone synchronization (Wired, Speaker, AirPods/Bluetooth) with lock-screen support.
final class AudioSyncEngine {
    private static let sampleRate: Double = 48_000.0
    private static let ringFrames: Int = 1 << 17 // ~2.73s at 48 kHz
    private static let ringMask: Int = ringFrames - 1

    private let clockSync: NtpClockSync
    private let bufferLock = NSLock()
    private var ring = [Float](repeating: 0, count: ringFrames * 2)

    private var writeFrameTotal: Int64 = 0
    private var readPosFrames: Double = 0
    private var lastSeq: UInt32?
    private var hasAudio: Bool = false
    private var syncedStarted: Bool = false
    private var writeEndCaptureMs: Double = 0
    private var fadeInRemaining: Int = 0
    private let fadeInTotal: Int = 144 // 3ms at 48kHz

    private var smoothedErrorMs: Double = 0
    private var currentPllRate: Double = 1.0
    private var lastErrorMs: Float?
    private var underrunCount: Int = 0
    private var latestRms: Float = 0

    // Controls
    var syncDelayMs: Int = 280
    var manualOffsetMs: Int = 0
    var autoHwComp: Bool = true
    var gain: Float = 1.0

    private let engine = AVAudioEngine()
    private var sourceNode: AVAudioSourceNode?
    private var routeObserver: NSObjectProtocol?
    private var isRunning = false

    var onRouteChanged: ((AudioRouteInfo) -> Void)?
    var onStats: ((_ hwLatencyMs: Float, _ syncErrorMs: Float?, _ pllRate: Float, _ underruns: Int, _ rms: Float, _ synced: Bool) -> Void)?
    private var statsTimer: Timer?

    init(clockSync: NtpClockSync) {
        self.clockSync = clockSync
        observeAudioRoutes()
    }

    deinit {
        stop()
        if let obs = routeObserver {
            NotificationCenter.default.removeObserver(obs)
        }
    }

    func currentRouteInfo() -> AudioRouteInfo {
        let session = AVAudioSession.sharedInstance()
        guard let port = session.currentRoute.outputs.first else {
            return AudioRouteInfo()
        }
        let kind: OutputRouteKind
        switch port.portType {
        case .bluetoothA2DP, .bluetoothLE, .bluetoothHFP:
            kind = .bluetooth
        case .headphones, .lineOut:
            kind = .wired
        case .usbAudio:
            kind = .usb
        case .builtInSpeaker, .builtInReceiver:
            kind = .speaker
        default:
            kind = .unknown
        }
        let cleanName = port.portName.trimmingCharacters(in: .whitespacesAndNewlines)
        let label = cleanName.isEmpty ? kind.displayLabel : cleanName
        return AudioRouteInfo(
            kind: kind,
            name: label,
            deviceKey: "\(kind.rawValue):\(label.lowercased())"
        )
    }

    func resetBuffer() {
        bufferLock.lock()
        defer { bufferLock.unlock() }
        ring.withUnsafeMutableBufferPointer { ptr in
            ptr.initialize(repeating: 0)
        }
        writeFrameTotal = 0
        readPosFrames = 0
        lastSeq = nil
        hasAudio = false
        syncedStarted = false
        writeEndCaptureMs = 0
        fadeInRemaining = 0
        smoothedErrorMs = 0
        currentPllRate = 1.0
        lastErrorMs = nil
        underrunCount = 0
        latestRms = 0
    }

    func requestResync() {
        bufferLock.lock()
        syncedStarted = false
        smoothedErrorMs = 0
        currentPllRate = 1.0
        bufferLock.unlock()
    }

    func pushFrame(_ frame: DecodedAudioFrame) {
        bufferLock.lock()
        defer { bufferLock.unlock() }

        let captureTsMs = Double(frame.captureTsUs) / 1000.0
        if let prev = lastSeq {
            let delta = frame.seq &- prev
            if delta == 0 { return }
            if delta > 1 && delta <= 25 {
                let missing = Int(delta - 1) * frame.stereoFrames
                for _ in 0..<missing {
                    let idx = Int(writeFrameTotal & Int64(Self.ringMask)) * 2
                    ring[idx] = 0
                    ring[idx + 1] = 0
                    writeFrameTotal += 1
                }
            } else if delta > 25 {
                writeFrameTotal = 0
                readPosFrames = 0
                syncedStarted = false
                smoothedErrorMs = 0
                currentPllRate = 1.0
            }
        }
        lastSeq = frame.seq

        let inv: Float = 1.0 / 32768.0
        for i in 0..<frame.stereoFrames {
            let idx = Int(writeFrameTotal & Int64(Self.ringMask)) * 2
            ring[idx] = Float(frame.samples[i * 2]) * inv
            ring[idx + 1] = Float(frame.samples[i * 2 + 1]) * inv
            writeFrameTotal += 1
        }
        writeEndCaptureMs = captureTsMs + (Double(frame.stereoFrames) * 1000.0 / Self.sampleRate)
        hasAudio = true
    }

    func start(hostName: String) throws {
        stop()
        resetBuffer()

        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.playback, mode: .default, options: [.allowBluetoothA2DP, .allowAirPlay])
        try session.setPreferredSampleRate(Self.sampleRate)
        try session.setPreferredIOBufferDuration(0.005) // 5ms low-latency CoreAudio buffer
        try session.setActive(true)

        let format = AVAudioFormat(standardFormatWithSampleRate: Self.sampleRate, channels: 2)!
        let node = AVAudioSourceNode(format: format) { [weak self] _, _, frameCount, audioBufferList -> OSStatus in
            guard let self else { return noErr }
            let abl = UnsafeMutableAudioBufferListPointer(audioBufferList)
            let count = Int(frameCount)
            let leftPtr = abl[0].mData!.assumingMemoryBound(to: Float.self)
            let rightPtr = abl[1].mData!.assumingMemoryBound(to: Float.self)
            self.renderBlock(left: leftPtr, right: rightPtr, frames: count)
            return noErr
        }

        sourceNode = node
        engine.attach(node)
        engine.connect(node, to: engine.mainMixerNode, format: format)
        try engine.start()
        isRunning = true

        updateNowPlaying(hostName: hostName, active: true)
        DispatchQueue.main.async { [weak self] in
            self?.statsTimer?.invalidate()
            self?.statsTimer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { [weak self] _ in
                self?.emitStats()
            }
        }
    }

    func stop() {
        statsTimer?.invalidate()
        statsTimer = nil
        if isRunning {
            engine.stop()
            if let node = sourceNode {
                engine.detach(node)
                sourceNode = nil
            }
            isRunning = false
        }
        updateNowPlaying(hostName: "", active: false)
    }

    private func renderBlock(left: UnsafeMutablePointer<Float>, right: UnsafeMutablePointer<Float>, frames: Int) {
        let nowMs = CACurrentMediaTime() * 1000.0
        let session = AVAudioSession.sharedInstance()
        let hwLatencyMs = (session.outputLatency + session.ioBufferDuration) * 1000.0
        let speakerOutputTimeMs = nowMs + (autoHwComp ? hwLatencyMs : 0.0)
        let clk = clockSync.snapshot()

        bufferLock.lock()
        defer { bufferLock.unlock() }

        guard hasAudio, clk.locked, writeFrameTotal > 0 else {
            for i in 0..<frames {
                left[i] = 0
                right[i] = 0
            }
            latestRms = 0
            return
        }

        let targetCaptureMs = speakerOutputTimeMs + clk.clockOffsetMs - Double(syncDelayMs) - Double(manualOffsetMs)
        let deltaMsFromWriteEnd = writeEndCaptureMs - targetCaptureMs
        let idealReadPos = Double(writeFrameTotal) - (deltaMsFromWriteEnd * Self.sampleRate / 1000.0)

        let oldest = max(0.0, Double(writeFrameTotal - Int64(Self.ringFrames) + 64))
        let newest = max(0.0, Double(writeFrameTotal - 4))

        if idealReadPos > newest {
            for i in 0..<frames {
                left[i] = 0
                right[i] = 0
            }
            if syncedStarted {
                underrunCount += 1
                syncedStarted = false
            }
            latestRms = 0
            return
        }

        let rawErrorMs = syncedStarted ? ((idealReadPos - readPosFrames) * 1000.0 / Self.sampleRate) : 0.0
        let hardSnap = !syncedStarted || abs(rawErrorMs) > 38.0 || readPosFrames < oldest

        if hardSnap {
            let snapped = min(max(idealReadPos, oldest), newest)
            if Double(writeFrameTotal) - snapped < Double(frames + 16) {
                for i in 0..<frames { left[i] = 0; right[i] = 0 }
                return
            }
            readPosFrames = snapped
            syncedStarted = true
            smoothedErrorMs = 0
            currentPllRate = 1.0
            fadeInRemaining = fadeInTotal
            lastErrorMs = 0
        } else {
            smoothedErrorMs = smoothedErrorMs * 0.84 + rawErrorMs * 0.16
            lastErrorMs = Float(smoothedErrorMs)
            if abs(smoothedErrorMs) > 1.2 {
                currentPllRate = min(1.015, max(0.985, 1.0 + smoothedErrorMs * 0.00085))
            } else {
                currentPllRate = 1.0
            }
        }

        var pos = readPosFrames
        var sumSq: Double = 0
        let g = min(max(gain, 0), 1.5)

        for i in 0..<frames {
            let idx0 = Int64(floor(pos))
            if idx0 + 1 >= writeFrameTotal {
                left[i] = 0
                right[i] = 0
                underrunCount += 1
                syncedStarted = false
                continue
            }
            let frac = Float(pos - Double(idx0))
            let r0 = Int(idx0 & Int64(Self.ringMask)) * 2
            let r1 = Int((idx0 + 1) & Int64(Self.ringMask)) * 2

            var l = ring[r0] + (ring[r1] - ring[r0]) * frac
            var r = ring[r0 + 1] + (ring[r1 + 1] - ring[r0 + 1]) * frac

            if fadeInRemaining > 0 {
                let env = Float(fadeInTotal - fadeInRemaining + 1) / Float(fadeInTotal)
                l *= env
                r *= env
                fadeInRemaining -= 1
            }

            l = min(1.0, max(-1.0, l * g))
            r = min(1.0, max(-1.0, r * g))
            left[i] = l
            right[i] = r
            sumSq += Double(l * l + r * r) * 0.5
            pos += currentPllRate
        }

        readPosFrames = pos
        latestRms = Float(sqrt(sumSq / Double(max(1, frames))))
    }

    private func emitStats() {
        let session = AVAudioSession.sharedInstance()
        let hwLat = Float((session.outputLatency + session.ioBufferDuration) * 1000.0)
        bufferLock.lock()
        let err = lastErrorMs
        let rate = Float(currentPllRate)
        let under = underrunCount
        let rms = latestRms
        let synced = syncedStarted
        bufferLock.unlock()
        onStats?(hwLat, err, rate, under, rms, synced)
    }

    private func observeAudioRoutes() {
        routeObserver = NotificationCenter.default.addObserver(
            forName: AVAudioSession.routeChangeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            guard let self else { return }
            self.requestResync()
            self.onRouteChanged?(self.currentRouteInfo())
        }
    }

    private func updateNowPlaying(hostName: String, active: Bool) {
        if active {
            MPNowPlayingInfoCenter.default().nowPlayingInfo = [
                MPMediaItemPropertyTitle: "LAN Audio Cast",
                MPMediaItemPropertyArtist: hostName,
                MPNowPlayingInfoPropertyPlaybackRate: 1.0,
            ]
        } else {
            MPNowPlayingInfoCenter.default().nowPlayingInfo = nil
        }
    }
}
