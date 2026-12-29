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
    private var lastSourceWasUdp: Bool?
    private var transportHandoffActive: Bool = false
    private var hasAudio: Bool = false
    private var syncedStarted: Bool = false
    private var writeEndCaptureMs: Double = 0
    private var fadeInRemaining: Int = 0
    private let fadeInTotal: Int = 192 // 4ms crossfade at 48kHz
    private var lastOutL: Float = 0
    private var lastOutR: Float = 0
    private var snapFromL: Float = 0
    private var snapFromR: Float = 0
    private var consecutiveUnderrunFrames: Int = 0

    private var cachedHwLatencyMs: Double = 32.0
    private var smoothedErrorMs: Double = 0
    private var integralErrTerm: Double = 0
    private var currentPllRate: Double = 1.0
    private var lastErrorMs: Float?
    private var underrunCount: Int = 0
    private var latestRms: Float = 0

    // Controls
    var syncDelayMs: Int = 80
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
        lastSourceWasUdp = nil
        transportHandoffActive = false
        hasAudio = false
        syncedStarted = false
        writeEndCaptureMs = 0
        fadeInRemaining = 0
        lastOutL = 0
        lastOutR = 0
        snapFromL = 0
        snapFromR = 0
        consecutiveUnderrunFrames = 0
        smoothedErrorMs = 0
        integralErrTerm = 0
        currentPllRate = 1.0
        lastErrorMs = nil
        underrunCount = 0
        latestRms = 0
    }

    func requestResync() {
        bufferLock.lock()
        syncedStarted = false
        smoothedErrorMs = 0
        integralErrTerm = 0
        currentPllRate = 1.0
        bufferLock.unlock()
    }

    func refreshCachedHwLatency() {
        let session = AVAudioSession.sharedInstance()
        let lat = (session.outputLatency + session.ioBufferDuration) * 1000.0
        bufferLock.lock()
        cachedHwLatencyMs = lat
        bufferLock.unlock()
    }

    func pushFrame(_ frame: DecodedAudioFrame, fromUdp: Bool = false) {
        bufferLock.lock()
        defer { bufferLock.unlock() }

        let captureTsMs = Double(frame.captureTsUs) / 1000.0
        let chunkDurMs = Double(frame.stereoFrames) * 1000.0 / Self.sampleRate
        let chunkEndCaptureMs = captureTsMs + chunkDurMs
        let transportSwitched = (lastSourceWasUdp != nil && lastSourceWasUdp != fromUdp)
        if transportSwitched {
            lastSeq = nil
            transportHandoffActive = true
        }
        lastSourceWasUdp = fromUdp

        if let prev = lastSeq {
            let delta = frame.seq &- prev
            if delta == 0 { return }
            if delta > 0x8000_0000 {
                let backSteps = prev &- frame.seq
                if backSteps >= 1 && backSteps <= 25 {
                    let slotStart = writeFrameTotal - Int64(backSteps + 1) * Int64(frame.stereoFrames)
                    let minUnread: Int64 = syncedStarted ? (Int64(ceil(readPosFrames)) + 3) : 0
                    let oldestValid = max(Int64(0), writeFrameTotal - Int64(Self.ringFrames) + 64)
                    if slotStart >= max(minUnread, oldestValid) &&
                        slotStart + Int64(frame.stereoFrames) <= writeFrameTotal {
                        let inv: Float = 1.0 / 32768.0
                        for i in 0..<frame.stereoFrames {
                            let idx = Int((slotStart + Int64(i)) & Int64(Self.ringMask)) * 2
                            ring[idx] = Float(frame.samples[i * 2]) * inv
                            ring[idx + 1] = Float(frame.samples[i * 2 + 1]) * inv
                        }
                    }
                }
                return
            }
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
                integralErrTerm = 0
                currentPllRate = 1.0
                writeEndCaptureMs = 0
                transportHandoffActive = false
            }
        } else if transportSwitched && hasAudio && writeFrameTotal > 0 {
            let gapMs = captureTsMs - writeEndCaptureMs
            if gapMs > 0.5 && gapMs <= 125.0 {
                let gapFrames = Int((gapMs * Self.sampleRate / 1000.0).rounded())
                if gapFrames > 0 {
                    for _ in 0..<gapFrames {
                        let idx = Int(writeFrameTotal & Int64(Self.ringMask)) * 2
                        ring[idx] = 0
                        ring[idx + 1] = 0
                        writeFrameTotal += 1
                    }
                }
            } else if gapMs > 125.0 || gapMs < -500.0 {
                writeFrameTotal = 0
                readPosFrames = 0
                syncedStarted = false
                smoothedErrorMs = 0
                integralErrTerm = 0
                currentPllRate = 1.0
                writeEndCaptureMs = 0
                transportHandoffActive = false
            }
        }

        var startFrameOffset = 0
        if transportHandoffActive && hasAudio && writeFrameTotal > 0 && writeEndCaptureMs > 0 {
            let overlapMs = writeEndCaptureMs - captureTsMs
            if overlapMs > 0.05 && overlapMs < 500.0 {
                if chunkEndCaptureMs <= writeEndCaptureMs + 0.05 {
                    lastSeq = frame.seq
                    return
                }
                startFrameOffset = min(
                    frame.stereoFrames,
                    max(0, Int((overlapMs * Self.sampleRate / 1000.0).rounded()))
                )
                if startFrameOffset >= frame.stereoFrames {
                    lastSeq = frame.seq
                    return
                }
            }
        }
        lastSeq = frame.seq

        let inv: Float = 1.0 / 32768.0
        for i in startFrameOffset..<frame.stereoFrames {
            let idx = Int(writeFrameTotal & Int64(Self.ringMask)) * 2
            ring[idx] = Float(frame.samples[i * 2]) * inv
            ring[idx + 1] = Float(frame.samples[i * 2 + 1]) * inv
            writeFrameTotal += 1
        }
        writeEndCaptureMs = chunkEndCaptureMs
        hasAudio = true
        transportHandoffActive = false
    }

    func start(hostName: String) throws {
        stop()
        resetBuffer()

        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.playback, mode: .default, options: [.allowBluetoothA2DP, .allowAirPlay])
        try session.setPreferredSampleRate(Self.sampleRate)
        try session.setPreferredIOBufferDuration(0.005) // 5ms low-latency CoreAudio buffer
        try session.setActive(true)
        refreshCachedHwLatency()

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
        let clk = clockSync.snapshot()

        bufferLock.lock()
        defer { bufferLock.unlock() }

        let hwLatencyMs = cachedHwLatencyMs
        let speakerOutputTimeMs = nowMs + (autoHwComp ? hwLatencyMs : 0.0)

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
        let rawIdealReadPos = Double(writeFrameTotal) - (deltaMsFromWriteEnd * Self.sampleRate / 1000.0)

        let oldest = max(0.0, Double(writeFrameTotal - Int64(Self.ringFrames) + 64))

        if writeFrameTotal < Int64(frames + 120) {
            for i in 0..<frames {
                left[i] = 0
                right[i] = 0
            }
            latestRms = 0
            return
        }

        let targetHeadroom: Int64 = Int64(Self.sampleRate * 0.032) // 32ms Wi-Fi jitter cushion
        let availableAfterBlock = max(Int64(120), writeFrameTotal - Int64(frames))
        let effectiveHeadroom = min(targetHeadroom, max(Int64(120), availableAfterBlock / 2))
        let minLatencyPos = max(oldest, Double(writeFrameTotal - Int64(frames) - effectiveHeadroom))

        let clampedToMin = rawIdealReadPos > minLatencyPos
        let idealReadPos = clampedToMin ? minLatencyPos : rawIdealReadPos
        let rawErrorMs: Double
        if syncedStarted {
            if clampedToMin && readPosFrames >= minLatencyPos {
                rawErrorMs = max(-6.0, (minLatencyPos - readPosFrames) * 1000.0 / Self.sampleRate)
            } else {
                rawErrorMs = (idealReadPos - readPosFrames) * 1000.0 / Self.sampleRate
            }
        } else {
            rawErrorMs = 0.0
        }
        let steadyErrorSnap = !clampedToMin && abs(rawErrorMs) > 45.0
        let clampedBehindSnap = clampedToMin && (idealReadPos - readPosFrames) > (Self.sampleRate * 0.065)
        let hardSnap = !syncedStarted || steadyErrorSnap || clampedBehindSnap || readPosFrames < oldest

        if hardSnap {
            readPosFrames = min(max(idealReadPos, oldest), minLatencyPos)
            syncedStarted = true
            smoothedErrorMs = 0
            integralErrTerm = 0
            currentPllRate = 1.0
            snapFromL = lastOutL
            snapFromR = lastOutR
            fadeInRemaining = fadeInTotal
            consecutiveUnderrunFrames = 0
            lastErrorMs = 0
        } else {
            let dtSec = Double(frames) / Self.sampleRate
            smoothedErrorMs = smoothedErrorMs * 0.85 + rawErrorMs * 0.15
            lastErrorMs = Float(smoothedErrorMs)
            integralErrTerm = min(0.004, max(-0.004, integralErrTerm + smoothedErrorMs * 0.00055 * dtSec))
            currentPllRate = min(1.008, max(0.992, 1.0 + smoothedErrorMs * 0.0010 + integralErrTerm))
        }

        var pos = readPosFrames
        var sumSq: Double = 0
        let g = min(max(gain, 0), 1.5)

        for i in 0..<frames {
            let idx1 = Int64(floor(pos))
            if idx1 + 2 >= writeFrameTotal {
                if consecutiveUnderrunFrames == 0 {
                    underrunCount += 1
                }
                consecutiveUnderrunFrames += 1
                lastOutL *= 0.98
                lastOutR *= 0.98
                let outL = min(1.0, max(-1.0, lastOutL * g))
                let outR = min(1.0, max(-1.0, lastOutR * g))
                left[i] = outL
                right[i] = outR
                sumSq += Double(outL * outL + outR * outR) * 0.5
                pos = max(0.0, Double(writeFrameTotal - 2))
                if consecutiveUnderrunFrames >= Int(Self.sampleRate / 8.0) {
                    syncedStarted = false
                }
                continue
            }
            if consecutiveUnderrunFrames > 0 {
                snapFromL = lastOutL
                snapFromR = lastOutR
                fadeInRemaining = fadeInTotal
                consecutiveUnderrunFrames = 0
            }
            let t = Float(pos - Double(idx1))
            let idx0 = max(Int64(0), idx1 - 1)
            let r0 = Int(idx0 & Int64(Self.ringMask)) * 2
            let r1 = Int(idx1 & Int64(Self.ringMask)) * 2
            let r2 = Int((idx1 + 1) & Int64(Self.ringMask)) * 2
            let r3 = Int((idx1 + 2) & Int64(Self.ringMask)) * 2

            var l = hermite4(ring[r0], ring[r1], ring[r2], ring[r3], t)
            var r = hermite4(ring[r0 + 1], ring[r1 + 1], ring[r2 + 1], ring[r3 + 1], t)

            if fadeInRemaining > 0 {
                let env = Float(fadeInTotal - fadeInRemaining + 1) / Float(fadeInTotal)
                l = snapFromL * (1.0 - env) + l * env
                r = snapFromR * (1.0 - env) + r * env
                fadeInRemaining -= 1
            }

            lastOutL = l
            lastOutR = r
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

    @inline(__always)
    private func hermite4(_ y0: Float, _ y1: Float, _ y2: Float, _ y3: Float, _ t: Float) -> Float {
        let c1 = 0.5 * (y2 - y0)
        let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3
        let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2)
        return ((c3 * t + c2) * t + c1) * t + y1
    }

    private func emitStats() {
        let session = AVAudioSession.sharedInstance()
        let hwLat = Float((session.outputLatency + session.ioBufferDuration) * 1000.0)
        bufferLock.lock()
        cachedHwLatencyMs = Double(hwLat)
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
            self.refreshCachedHwLatency()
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
