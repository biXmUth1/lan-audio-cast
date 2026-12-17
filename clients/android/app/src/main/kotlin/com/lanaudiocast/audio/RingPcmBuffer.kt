package com.lanaudiocast.audio

import kotlin.math.abs
import kotlin.math.floor
import kotlin.math.max
import kotlin.math.min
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
    private var hasAudio: Boolean = false
    private var syncedStarted: Boolean = false

    // Server capture timestamp (ms) corresponding to the exact frame at `writeFrameTotal`
    private var writeEndCaptureMs: Double = 0.0

    // Smooth 3ms fade-in counter after hard snaps to guarantee zero clicks/pops
    private var fadeInRemaining: Int = 0
    private val fadeInTotal: Int = max(1, (sampleRate * 0.003).toInt())

    // PLL state
    private var smoothedErrorMs: Double = 0.0
    private var currentPllRate: Double = 1.0
    private var lastErrorMs: Float? = null
    private var underrunCount: Int = 0

    data class RenderResult(
        val rms: Float,
        val syncErrorMs: Float?,
        val pllRate: Float,
        val underruns: Int,
        val synced: Boolean,
    )

    fun reset() = synchronized(lock) {
        ring.fill(0)
        writeFrameTotal = 0L
        readPosFrames = 0.0
        lastSeq = null
        hasAudio = false
        syncedStarted = false
        writeEndCaptureMs = 0.0
        fadeInRemaining = 0
        smoothedErrorMs = 0.0
        currentPllRate = 1.0
        lastErrorMs = null
        underrunCount = 0
    }

    fun requestResync() = synchronized(lock) {
        syncedStarted = false
        smoothedErrorMs = 0.0
        currentPllRate = 1.0
    }

    fun pushChunk(
        seq: Long,
        captureTsUs: Long,
        pcmStereo: ShortArray,
        stereoFrames: Int,
    ) {
        synchronized(lock) {
            if (stereoFrames <= 0 || pcmStereo.size < stereoFrames * 2) return

            val captureTsMs = captureTsUs / 1000.0
            val prevSeq = lastSeq
            if (prevSeq != null) {
                val delta = (seq - prevSeq) and 0xFFFF_FFFFL
                if (delta == 0L) return
                if (delta in 2L..MAX_GAP_FILL_CHUNKS) {
                    val missingFrames = ((delta - 1L) * stereoFrames).toInt()
                    writeSilenceLocked(missingFrames)
                } else if (delta > MAX_GAP_FILL_CHUNKS) {
                    // Host restarted stream or huge network stall — clean re-anchor
                    writeFrameTotal = 0L
                    readPosFrames = 0.0
                    syncedStarted = false
                    smoothedErrorMs = 0.0
                    currentPllRate = 1.0
                }
            }
            lastSeq = seq

            var w = writeFrameTotal
            for (i in 0 until stereoFrames) {
                val idx = ((w and RING_MASK.toLong()).toInt()) * 2
                ring[idx] = pcmStereo[i * 2]
                ring[idx + 1] = pcmStereo[i * 2 + 1]
                w++
            }
            writeFrameTotal = w
            writeEndCaptureMs = captureTsMs + (stereoFrames * 1000.0 / sampleRate)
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
            return RenderResult(0f, null, 1.0f, underrunCount, false)
        }

        // Compute the ideal fractional frame index whose physical playback time matches speakerOutputTimeMs:
        // idealSpeakerMs(f) = (captureMs(f) + syncDelayMs) - clockOffsetMs + manualOffsetMs
        // captureMs(f) = writeEndCaptureMs - (writeFrameTotal - f) * 1000.0 / sampleRate
        val targetCaptureMs = speakerOutputTimeMs + clockOffsetMs - syncDelayMs - manualOffsetMs
        val deltaMsFromWriteEnd = writeEndCaptureMs - targetCaptureMs
        val idealReadPos = writeFrameTotal.toDouble() - (deltaMsFromWriteEnd * sampleRate / 1000.0)

        val oldestReadable = max(0.0, (writeFrameTotal - RING_FRAMES + 64).toDouble())
        val newestReadable = max(0.0, (writeFrameTotal - 4).toDouble())

        // Wait if target sample hasn't arrived from the network yet
        if (idealReadPos > newestReadable) {
            outBuf.fill(0, 0, outFrames * 2)
            if (syncedStarted) {
                underrunCount++
                syncedStarted = false
            }
            return RenderResult(0f, lastErrorMs, 1.0f, underrunCount, false)
        }

        // Error in ms: positive => we are reading behind ideal (playing LATE) => speed up (>1.0)
        //              negative => we are reading ahead of ideal (playing EARLY) => slow down (<1.0)
        val rawErrorMs = if (syncedStarted) {
            ((idealReadPos - readPosFrames) * 1000.0) / sampleRate
        } else {
            0.0
        }

        val hardSnap = !syncedStarted ||
            abs(rawErrorMs) > 38.0 ||
            readPosFrames < oldestReadable ||
            readPosFrames > newestReadable - outFrames * 0.5

        if (hardSnap) {
            val snapped = idealReadPos.coerceIn(oldestReadable, newestReadable)
            if (writeFrameTotal - snapped < outFrames + 16) {
                // Let a few more frames arrive before starting cleanly
                outBuf.fill(0, 0, outFrames * 2)
                return RenderResult(0f, null, 1.0f, underrunCount, false)
            }
            readPosFrames = snapped
            syncedStarted = true
            smoothedErrorMs = 0.0
            currentPllRate = 1.0
            fadeInRemaining = fadeInTotal
            lastErrorMs = 0f
        } else {
            smoothedErrorMs = smoothedErrorMs * 0.84 + rawErrorMs * 0.16
            lastErrorMs = smoothedErrorMs.toFloat()
            currentPllRate = if (abs(smoothedErrorMs) > 1.2) {
                (1.0 + smoothedErrorMs * 0.00085).coerceIn(0.985, 1.015)
            } else {
                1.0
            }
        }

        var pos = readPosFrames
        val rate = currentPllRate
        var sumSq = 0.0
        val effGain = gain.coerceIn(0f, 1.5f)

        for (i in 0 until outFrames) {
            val idx0 = floor(pos).toLong()
            if (idx0 + 1L >= writeFrameTotal) {
                outBuf[i * 2] = 0
                outBuf[i * 2 + 1] = 0
                underrunCount++
                syncedStarted = false
                continue
            }
            val frac = (pos - idx0).toFloat()
            val ring0 = ((idx0 and RING_MASK.toLong()).toInt()) * 2
            val ring1 = (((idx0 + 1L) and RING_MASK.toLong()).toInt()) * 2

            var l = ring[ring0] + (ring[ring1] - ring[ring0]) * frac
            var r = ring[ring0 + 1] + (ring[ring1 + 1] - ring[ring0 + 1]) * frac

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
        )
    }

    fun availableFrames(): Int = synchronized(lock) {
        max(0, (writeFrameTotal - floor(readPosFrames).toLong()).toInt())
    }
}
