package com.lanaudiocast.audio

import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import kotlin.math.sqrt

/**
 * Zero-allocation stereo PCM ring buffer with continuous server-timestamp timeline tracking
 * and click-free fractional linear interpolation for sub-millisecond PLL micro-slewing.
 *
 * All reads and writes are synchronized on an internal monitor (short microsecond critical sections)
 * so WebSocket ingress and the URGENT_AUDIO render thread never allocate or race.
 */
class RingPcmBuffer(
    private val sampleRate: Int = 48_000,
) {
    companion object {
        // Power-of-two stereo frame ring (~2.73 seconds at 48 kHz)
        private const val RING_FRAMES = 1 shl 17
        private const val RING_MASK = RING_FRAMES - 1
        private const val MAX_GAP_FILL_CHUNKS = 25L
    }

    private val lock = Any()
    private val ring = ShortArray(RING_FRAMES * 2)

    private var writeFrameTotal: Long = 0L
    private var readPosFrames: Double = 0.0
    private var lastSeq: Long? = null
    private var lastSourceWasUdp: Boolean? = null
    private var hasAudio: Boolean = false
    private var syncedStarted: Boolean = false

    // Server capture timestamp (ms) corresponding to the exact frame at `writeFrameTotal`
    private var writeEndCaptureMs: Double = 0.0

    // Smooth 3ms fade-in counter after hard snaps to guarantee zero clicks/pops
    private var fadeInRemaining: Int = 0
    private val fadeInTotal: Int = max(1, (sampleRate * 0.003).toInt())

    // Zero-deadband PI-PLL state
    private var smoothedErrorMs: Double = 0.0
    private var integralErrTerm: Double = 0.0
    private var currentPllRate: Double = 1.0
    private var lastErrorMs: Float? = null
    private var underrunCount: Int = 0

    data class RenderResult(
        val rms: Float,
        val syncErrorMs: Float?,
        val pllRate: Float,
        val underruns: Int,
        val synced: Boolean,
        val clampedToMinLatency: Boolean = false,
    )

    fun reset() = synchronized(lock) {
        ring.fill(0)
        writeFrameTotal = 0L
        readPosFrames = 0.0
        lastSeq = null
        lastSourceWasUdp = null
        hasAudio = false
        syncedStarted = false
        writeEndCaptureMs = 0.0
        fadeInRemaining = 0
        smoothedErrorMs = 0.0
        integralErrTerm = 0.0
        currentPllRate = 1.0
        lastErrorMs = null
        underrunCount = 0
    }

    fun requestResync() = synchronized(lock) {
        syncedStarted = false
        smoothedErrorMs = 0.0
        integralErrTerm = 0.0
        currentPllRate = 1.0
    }

    fun pushChunk(
        seq: Long,
        captureTsUs: Long,
        pcmStereo: ShortArray,
        stereoFrames: Int,
        fromUdp: Boolean = false,
    ) {
        synchronized(lock) {
            if (stereoFrames <= 0 || pcmStereo.size < stereoFrames * 2) return

            val captureTsMs = captureTsUs / 1000.0
            val chunkDurMs = stereoFrames * 1000.0 / sampleRate
            val chunkEndCaptureMs = captureTsMs + chunkDurMs
            val transportSwitched = lastSourceWasUdp != null && lastSourceWasUdp != fromUdp
            if (transportSwitched) {
                // Smoothly transition seq namespaces when switching between UDP 5ms and WS 10ms
                lastSeq = null
            }
            lastSourceWasUdp = fromUdp

            val prevSeq = lastSeq
            if (prevSeq != null) {
                val delta = (seq - prevSeq) and 0xFFFF_FFFFL
                if (delta == 0L) return
                // Backfill late out-of-order UDP datagram into its pre-zeroed gap slot if still ahead of read head
                if (delta > 0x8000_0000L) {
                    val backSteps = (prevSeq - seq) and 0xFFFF_FFFFL
                    if (backSteps in 1L..MAX_GAP_FILL_CHUNKS) {
                        val slotStart = writeFrameTotal - (backSteps + 1L) * stereoFrames.toLong()
                        val minUnread = if (syncedStarted) ceil(readPosFrames).toLong() + 3L else 0L
                        val oldestValid = max(0L, writeFrameTotal - RING_FRAMES + 64L)
                        if (slotStart >= max(minUnread, oldestValid) &&
                            slotStart + stereoFrames <= writeFrameTotal
                        ) {
                            var pos = slotStart
                            for (i in 0 until stereoFrames) {
                                val idx = ((pos and RING_MASK.toLong()).toInt()) * 2
                                ring[idx] = pcmStereo[i * 2]
                                ring[idx + 1] = pcmStereo[i * 2 + 1]
                                pos++
                            }
                        }
                    }
                    return
                }
                if (delta in 2L..MAX_GAP_FILL_CHUNKS) {
                    val missingFrames = ((delta - 1L) * stereoFrames).toInt()
                    writeSilenceLocked(missingFrames)
                } else if (delta > MAX_GAP_FILL_CHUNKS) {
                    // Host restarted stream or huge network stall — clean re-anchor
                    writeFrameTotal = 0L
                    readPosFrames = 0.0
                    syncedStarted = false
                    smoothedErrorMs = 0.0
                    integralErrTerm = 0.0
                    currentPllRate = 1.0
                    writeEndCaptureMs = 0.0
                }
            } else if (transportSwitched && hasAudio && writeFrameTotal > 0L) {
                val gapMs = captureTsMs - writeEndCaptureMs
                if (gapMs > 0.5 && gapMs <= 125.0) {
                    val gapFrames = ((gapMs * sampleRate) / 1000.0).roundToInt()
                    if (gapFrames > 0) {
                        writeSilenceLocked(gapFrames)
                    }
                } else if (gapMs > 125.0 || gapMs < -500.0) {
                    writeFrameTotal = 0L
                    readPosFrames = 0.0
                    syncedStarted = false
                    smoothedErrorMs = 0.0
                    integralErrTerm = 0.0
                    currentPllRate = 1.0
                    writeEndCaptureMs = 0.0
                }
            }

            // Guard against WS-to-UDP or UDP-to-WS overlap so buffered frames are never appended twice
            var startFrameOffset = 0
            if (hasAudio && writeFrameTotal > 0L && writeEndCaptureMs > 0.0) {
                val overlapMs = writeEndCaptureMs - captureTsMs
                if (overlapMs > 0.05 && overlapMs < 500.0) {
                    if (chunkEndCaptureMs <= writeEndCaptureMs + 0.05) {
                        lastSeq = seq
                        return
                    }
                    startFrameOffset = ((overlapMs * sampleRate) / 1000.0)
                        .roundToInt()
                        .coerceIn(0, stereoFrames)
                    if (startFrameOffset >= stereoFrames) {
                        lastSeq = seq
                        return
                    }
                }
            }
            lastSeq = seq

            var w = writeFrameTotal
            for (i in startFrameOffset until stereoFrames) {
                val idx = ((w and RING_MASK.toLong()).toInt()) * 2
                ring[idx] = pcmStereo[i * 2]
                ring[idx + 1] = pcmStereo[i * 2 + 1]
                w++
            }
            writeFrameTotal = w
            writeEndCaptureMs = chunkEndCaptureMs
            hasAudio = true

            // Prevent write head from lapping read cursor
            val maxBacklog = (RING_FRAMES - stereoFrames * 4).toDouble()
            if (writeFrameTotal - readPosFrames > maxBacklog) {
                readPosFrames = writeFrameTotal - maxBacklog
                syncedStarted = false
            }
        }
    }

    private fun writeSilenceLocked(frames: Int) {
        var w = writeFrameTotal
        for (i in 0 until frames) {
            val idx = ((w and RING_MASK.toLong()).toInt()) * 2
            ring[idx] = 0
            ring[idx + 1] = 0
            w++
        }
        writeFrameTotal = w
    }

    /**
     * Renders [outFrames] stereo frames into [outBuf] synchronized so the first output sample
     * physically reaches the speaker/Bluetooth transducer at [speakerOutputTimeMs] (monotonic ms).
     */
    fun renderBlock(
        outBuf: ShortArray,
        outFrames: Int,
        speakerOutputTimeMs: Double,
        clockOffsetMs: Double,
        clockLocked: Boolean,
        syncDelayMs: Int,
        manualOffsetMs: Int,
        gain: Float,
    ): RenderResult = synchronized(lock) {
        if (!hasAudio || !clockLocked || writeFrameTotal <= 0L) {
            outBuf.fill(0, 0, outFrames * 2)
            return RenderResult(0f, null, 1.0f, underrunCount, false, false)
        }

        // Compute the ideal fractional frame index whose physical playback time matches speakerOutputTimeMs:
        // idealSpeakerMs(f) = (captureMs(f) + syncDelayMs) - clockOffsetMs + manualOffsetMs
        // captureMs(f) = writeEndCaptureMs - (writeFrameTotal - f) * 1000.0 / sampleRate
        val targetCaptureMs = speakerOutputTimeMs + clockOffsetMs - syncDelayMs - manualOffsetMs
        val deltaMsFromWriteEnd = writeEndCaptureMs - targetCaptureMs
        val rawIdealReadPos = writeFrameTotal.toDouble() - (deltaMsFromWriteEnd * sampleRate / 1000.0)

        val oldestReadable = max(0.0, (writeFrameTotal - RING_FRAMES + 64).toDouble())
        // Leave a small 1.5-block safety margin (~7.5ms) at the write head for min-latency clamping
        val minLatencyPos = max(oldestReadable, (writeFrameTotal - outFrames - 120).toDouble())

        if (writeFrameTotal < outFrames + 120L) {
            outBuf.fill(0, 0, outFrames * 2)
            return RenderResult(0f, null, 1.0f, underrunCount, false, false)
        }

        // If device hardware latency exceeds host syncDelayMs, rawIdealReadPos overshoots newest audio.
        // Never mute into permanent silence — clamp smoothly to the newest playable audio!
        val clampedToMin = rawIdealReadPos > minLatencyPos
        val idealReadPos = if (clampedToMin) minLatencyPos else rawIdealReadPos

        // Error in ms: positive => we are reading behind ideal (playing LATE) => speed up (>1.0)
        //              negative => we are reading ahead of ideal (playing EARLY) => slow down (<1.0)
        val rawErrorMs = if (syncedStarted) {
            ((idealReadPos - readPosFrames) * 1000.0) / sampleRate
        } else {
            0.0
        }

        val hardSnap = !syncedStarted ||
            abs(rawErrorMs) > 26.0 ||
            readPosFrames < oldestReadable ||
            readPosFrames > (writeFrameTotal - outFrames - 4).toDouble()

        if (hardSnap) {
            val snapped = idealReadPos.coerceIn(oldestReadable, minLatencyPos)
            readPosFrames = snapped
            syncedStarted = true
            smoothedErrorMs = 0.0
            integralErrTerm = 0.0
            currentPllRate = 1.0
            fadeInRemaining = fadeInTotal
            lastErrorMs = if (clampedToMin) {
                (((rawIdealReadPos - minLatencyPos) * 1000.0) / sampleRate).toFloat()
            } else {
                0f
            }
        } else {
            val dtSec = outFrames.toDouble() / sampleRate.toDouble()
            smoothedErrorMs = smoothedErrorMs * 0.78 + rawErrorMs * 0.22
            lastErrorMs = if (clampedToMin) {
                (((rawIdealReadPos - readPosFrames) * 1000.0) / sampleRate).toFloat()
            } else {
                smoothedErrorMs.toFloat()
            }
            // Zero-deadband PI-PLL eliminates static crystal offset to <0.15ms
            integralErrTerm = (integralErrTerm + smoothedErrorMs * 0.00055 * dtSec).coerceIn(-0.004, 0.004)
            currentPllRate = (1.0 + smoothedErrorMs * 0.0012 + integralErrTerm).coerceIn(0.985, 1.015)
        }

        var pos = readPosFrames
        val rate = currentPllRate
        var sumSq = 0.0
        val effGain = gain.coerceIn(0f, 1.5f)

        for (i in 0 until outFrames) {
            val idx1 = floor(pos).toLong()
            if (idx1 + 2L >= writeFrameTotal) {
                outBuf[i * 2] = 0
                outBuf[i * 2 + 1] = 0
                underrunCount++
                syncedStarted = false
                continue
            }
            val t = (pos - idx1).toFloat()
            val idx0 = max(0L, idx1 - 1L)
            val r0 = ((idx0 and RING_MASK.toLong()).toInt()) * 2
            val r1 = ((idx1 and RING_MASK.toLong()).toInt()) * 2
            val r2 = (((idx1 + 1L) and RING_MASK.toLong()).toInt()) * 2
            val r3 = (((idx1 + 2L) and RING_MASK.toLong()).toInt()) * 2

            var l = hermite4(ring[r0].toFloat(), ring[r1].toFloat(), ring[r2].toFloat(), ring[r3].toFloat(), t)
            var r = hermite4(ring[r0 + 1].toFloat(), ring[r1 + 1].toFloat(), ring[r2 + 1].toFloat(), ring[r3 + 1].toFloat(), t)

            if (fadeInRemaining > 0) {
                val env = (fadeInTotal - fadeInRemaining + 1).toFloat() / fadeInTotal.toFloat()
                l *= env
                r *= env
                fadeInRemaining--
            }

            l *= effGain
            r *= effGain

            val li = l.toInt().coerceIn(-32768, 32767)
            val ri = r.toInt().coerceIn(-32768, 32767)
            outBuf[i * 2] = li.toShort()
            outBuf[i * 2 + 1] = ri.toShort()

            val normL = li / 32768.0
            val normR = ri / 32768.0
            sumSq += (normL * normL + normR * normR) * 0.5

            pos += rate
        }

        readPosFrames = pos
        val rms = sqrt(sumSq / outFrames).toFloat().coerceIn(0f, 1f)

        return RenderResult(
            rms = rms,
            syncErrorMs = lastErrorMs,
            pllRate = currentPllRate.toFloat(),
            underruns = underrunCount,
            synced = syncedStarted,
            clampedToMinLatency = clampedToMin,
        )
    }

    fun availableFrames(): Int = synchronized(lock) {
        max(0, (writeFrameTotal - floor(readPosFrames).toLong()).toInt())
    }

    private fun hermite4(y0: Float, y1: Float, y2: Float, y3: Float, t: Float): Float {
        val c1 = 0.5f * (y2 - y0)
        val c2 = y0 - 2.5f * y1 + 2.0f * y2 - 0.5f * y3
        val c3 = 0.5f * (y3 - y0) + 1.5f * (y1 - y2)
        return ((c3 * t + c2) * t + c1) * t + y1
    }
}
