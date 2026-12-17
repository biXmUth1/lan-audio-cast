import Foundation

final class NtpClockSync {
    struct Sample {
        let rttMs: Double
        let offsetMs: Double
        let receivedAtMs: Double
    }

    struct Snapshot {
        let clockOffsetMs: Double
        let minRttMs: Double?
        let sampleCount: Int
        let locked: Bool
    }

    private let lock = NSLock()
    private var samples: [Sample] = []
    private var clockOffsetMs: Double = 0
    private var minRttMs: Double?
    private var locked: Bool = false

    func reset() {
        lock.lock()
        defer { lock.unlock() }
        samples.removeAll(keepingCapacity: true)
        clockOffsetMs = 0
        minRttMs = nil
        locked = false
    }

    func onPong(t1Ms: Double, t2Ms: Double, t3Ms: Double, t4Ms: Double) -> Snapshot {
        lock.lock()
        defer { lock.unlock() }

        let rtt = (t4Ms - t1Ms) - (t3Ms - t2Ms)
        guard rtt.isFinite, rtt >= 0, rtt <= 2_000 else { return snapshotUnlocked() }

        let offset = ((t2Ms - t1Ms) + (t3Ms - t4Ms)) / 2.0
        guard offset.isFinite else { return snapshotUnlocked() }

        samples.append(Sample(rttMs: rtt, offsetMs: offset, receivedAtMs: t4Ms))
        if samples.count > 20 {
            samples.removeFirst(samples.count - 20)
        }
        if samples.count > 6 {
            let cutoff = t4Ms - 45_000.0
            let total = samples.count
            samples = samples.enumerated().compactMap { idx, sample in
                (sample.receivedAtMs >= cutoff || idx >= total - 6) ? sample : nil
            }
        }

        let byRtt = samples.sorted { $0.rttMs < $1.rttMs }
        minRttMs = byRtt.first?.rttMs
        let clusterSize = min(5, max(1, Int(ceil(Double(byRtt.count) / 3.0))))
        let bestOffsets = byRtt.prefix(clusterSize).map(\.offsetMs).sorted()
        let medianOffset = bestOffsets[bestOffsets.count / 2]

        if !locked {
            clockOffsetMs = medianOffset
            if samples.count >= 3 {
                locked = true
            }
        } else if abs(medianOffset - clockOffsetMs) > 25.0 {
            clockOffsetMs = medianOffset
        } else {
            clockOffsetMs += (medianOffset - clockOffsetMs) * 0.25
        }

        return snapshotUnlocked()
    }

    func snapshot() -> Snapshot {
        lock.lock()
        defer { lock.unlock() }
        return snapshotUnlocked()
    }

    private func snapshotUnlocked() -> Snapshot {
        Snapshot(
            clockOffsetMs: clockOffsetMs,
            minRttMs: minRttMs,
            sampleCount: samples.count,
            locked: locked
        )
    }
}
