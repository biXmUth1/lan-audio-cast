package com.lanaudiocast.audio

import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.min

/**
 * Minimum-RTT cluster median NTP clock synchronizer matching the Rust server's
 * monotonic microsecond clock:
 *   server_ms ~= local_monotonic_ms + clockOffsetMs
 */
class NtpClockSync {
    data class Sample(
        val rttMs: Double,
        val offsetMs: Double,
        val receivedAtMs: Double,
    )

    data class State(
        val clockOffsetMs: Double = 0.0,
        val minRttMs: Double? = null,
        val sampleCount: Int = 0,
        val locked: Boolean = false,
    )

    private val samples = ArrayDeque<Sample>(24)
    private var clockOffsetMs: Double = 0.0
    private var minRttMs: Double? = null
    private var locked: Boolean = false

    @Synchronized
    fun reset() {
        samples.clear()
        clockOffsetMs = 0.0
        minRttMs = null
        locked = false
    }

    @Synchronized
    fun onPong(t1Ms: Double, t2Ms: Double, t3Ms: Double, t4Ms: Double): State {
        val rtt = (t4Ms - t1Ms) - (t3Ms - t2Ms)
        if (!rtt.isFinite() || rtt < 0.0 || rtt > 2_000.0) {
            return snapshot()
        }

        val offset = ((t2Ms - t1Ms) + (t3Ms - t4Ms)) / 2.0
        if (!offset.isFinite()) {
            return snapshot()
        }

        samples.addLast(Sample(rttMs = rtt, offsetMs = offset, receivedAtMs = t4Ms))
        while (samples.size > 20) {
            samples.removeFirst()
        }

        // Expire stale samples (> 45s) while retaining at least the 6 most recent
        if (samples.size > 6) {
            val cutoff = t4Ms - 45_000.0
            val kept = samples.filterIndexed { idx, s ->
                s.receivedAtMs >= cutoff || idx >= samples.size - 6
            }
            samples.clear()
            samples.addAll(kept)
        }

        val byRtt = samples.sortedBy { it.rttMs }
        val bestRtt = byRtt.first().rttMs
        minRttMs = bestRtt
        val clusterSize = min(6, maxOf(1, ceil(byRtt.size / 3.0).toInt()))
        val cluster = byRtt.take(clusterSize)
        val sortedOffsets = cluster.map { it.offsetMs }.sorted()
        val medianOffset = sortedOffsets[sortedOffsets.size / 2]

        // Inverse-jitter weighted average constrained around cluster median
        var wSum = 0.0
        var wOffset = 0.0
        for (s in cluster) {
            if (abs(s.offsetMs - medianOffset) <= 15.0) {
                val w = 1.0 / (s.rttMs - bestRtt + 0.5)
                wSum += w
                wOffset += w * s.offsetMs
            }
        }
        val bestEstimate = if (wSum > 0.0) wOffset / wSum else medianOffset

        if (!locked) {
            clockOffsetMs = bestEstimate
            if (samples.size >= 3) {
                locked = true
            }
        } else if (abs(bestEstimate - clockOffsetMs) > 25.0) {
            clockOffsetMs = bestEstimate
        } else {
            clockOffsetMs += (bestEstimate - clockOffsetMs) * 0.25
        }

        return snapshot()
    }

    @Synchronized
    fun snapshot(): State = State(
        clockOffsetMs = clockOffsetMs,
        minRttMs = minRttMs,
        sampleCount = samples.size,
        locked = locked,
    )
}
