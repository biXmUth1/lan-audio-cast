package com.lanaudiocast.audio

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTimestamp
import android.media.AudioTrack
import android.os.Process
import com.lanaudiocast.model.AudioRouteInfo
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference
import kotlin.math.abs

/**
 * Low-latency native Android audio renderer backed by AudioTrack(PERFORMANCE_MODE_LOW_LATENCY)
 * and continuous AudioTrack.getTimestamp(AudioTimestamp) hardware presentation tracking.
 */
class LowLatencyAudioPlayer(
    private val sampleRate: Int = 48_000,
    private val clockSync: NtpClockSync,
    private val ringBuffer: RingPcmBuffer,
    private val onStats: (Stats) -> Unit,
) {
    data class Stats(
        val hwLatencyMs: Float,
        val hwTimestampActive: Boolean,
        val clampedToMinLatency: Boolean,
        val syncErrorMs: Float?,
        val pllRate: Float,
        val underruns: Int,
        val audioRms: Float,
        val synced: Boolean,
    )

    private val running = AtomicBoolean(false)
    private var renderThread: Thread? = null
    private val lastRenderHeartbeatMs = AtomicLong(0L)

    private val syncDelayMs = AtomicInteger(80)
    private val manualOffsetMs = AtomicInteger(0)
    private val gainBits = AtomicInteger(java.lang.Float.floatToIntBits(1.0f))
    private val autoHwCompEnabled = AtomicBoolean(true)
    private val routeRef = AtomicReference(AudioRouteInfo())

    fun isAlive(): Boolean = running.get()

    fun lastHeartbeatMs(): Long = lastRenderHeartbeatMs.get()

    fun setSyncDelayMs(ms: Int) {
        syncDelayMs.set(ms.coerceIn(25, 1200))
    }

    fun setManualOffsetMs(ms: Int) {
        manualOffsetMs.set(ms.coerceIn(-250, 250))
    }

    fun setGain(gain: Float) {
        gainBits.set(java.lang.Float.floatToIntBits(gain.coerceIn(0f, 1.5f)))
    }

    fun setAutoHardwareCompensation(enabled: Boolean) {
        autoHwCompEnabled.set(enabled)
        ringBuffer.requestResync()
    }

    fun updateRoute(route: AudioRouteInfo) {
        routeRef.set(route)
        ringBuffer.requestResync()
    }

    fun start() {
        if (!running.compareAndSet(false, true)) return
        lastRenderHeartbeatMs.set(System.currentTimeMillis())
        renderThread = Thread(::runRenderLoop, "lan-audio-render").apply {
            priority = Thread.MAX_PRIORITY
            start()
        }
    }

    fun stop() {
        if (!running.compareAndSet(true, false)) return
        renderThread?.interrupt()
        try {
            renderThread?.join(500)
        } catch (_: InterruptedException) {
        }
        renderThread = null
    }

    private fun createAudioTrack(
        bufferSizeBytes: Int,
        channelMask: Int,
        encoding: Int,
    ): AudioTrack {
        val attrs = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build()
        val format = AudioFormat.Builder()
            .setSampleRate(sampleRate)
            .setEncoding(encoding)
            .setChannelMask(channelMask)
            .build()

        val lowLatencyTrack = runCatching {
            AudioTrack.Builder()
                .setAudioAttributes(attrs)
                .setAudioFormat(format)
                .setBufferSizeInBytes(bufferSizeBytes)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                .build()
        }.getOrNull()

        if (lowLatencyTrack != null && lowLatencyTrack.state == AudioTrack.STATE_INITIALIZED) {
            return lowLatencyTrack
        }
        runCatching { lowLatencyTrack?.release() }

        val standardTrack = AudioTrack.Builder()
            .setAudioAttributes(attrs)
            .setAudioFormat(format)
            .setBufferSizeInBytes(bufferSizeBytes)
            .setTransferMode(AudioTrack.MODE_STREAM)
            .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_NONE)
            .build()
        check(standardTrack.state == AudioTrack.STATE_INITIALIZED) {
            "AudioTrack failed to initialize"
        }
        return standardTrack
    }

    private fun releaseTrackQuietly(track: AudioTrack?) {
        if (track == null) return
        try {
            track.pause()
        } catch (_: Throwable) {
        }
        try {
            track.flush()
        } catch (_: Throwable) {
        }
        try {
            track.release()
        } catch (_: Throwable) {
        }
    }

    private fun runRenderLoop() {
        try {
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        } catch (_: Throwable) {
        }

        val channelMask = AudioFormat.CHANNEL_OUT_STEREO
        val encoding = AudioFormat.ENCODING_PCM_16BIT
        val minBufBytes = AudioTrack.getMinBufferSize(sampleRate, channelMask, encoding)
            .coerceAtLeast(sampleRate / 40 * 4) // >= 25ms floor
        val bufferSizeBytes = maxOf(minBufBytes, 48 * 25 * 4) // 25ms ultra-low-latency stereo buffer

        // 5ms render blocks (240 stereo frames at 48kHz) -> ultra-tight timing & snappy RMS visuals
        val blockFrames = sampleRate / 200
        val outBuf = ShortArray(blockFrames * 2)
        val ts = AudioTimestamp()

        var totalFramesWritten = 0L
        var lastValidTsFramePos = -1L
        var stableTsHits = 0
        var smoothedHwLatencyMs = routeRef.get().type.baselineLatencyMs.toDouble()
        var hwTimestampLocked = false
        var lastStatsPushNs = 0L
        var lastRouteKey = routeRef.get().deviceKey
        var recreateFailures = 0
        var track: AudioTrack? = null

        try {
            val initialTrack = createAudioTrack(bufferSizeBytes, channelMask, encoding)
            track = initialTrack
            initialTrack.play()
            lastRenderHeartbeatMs.set(System.currentTimeMillis())

            while (running.get() && !Thread.currentThread().isInterrupted) {
                val activeTrack = track ?: break
                val nowNs = System.nanoTime()
                val nowMs = nowNs / 1_000_000.0
                val curRoute = routeRef.get()

                // Reset AudioTimestamp warm-up cleanly on output route transitions (e.g. BT connect)
                if (curRoute.deviceKey != lastRouteKey) {
                    lastRouteKey = curRoute.deviceKey
                    lastValidTsFramePos = -1L
                    stableTsHits = 0
                    hwTimestampLocked = false
                    smoothedHwLatencyMs = curRoute.type.baselineLatencyMs.toDouble()
                }

                // Query physical hardware AudioTimestamp with strict monotonic sanity gating
                if (activeTrack.getTimestamp(ts)) {
                    val tsDeltaNs = nowNs - ts.nanoTime
                    if (ts.framePosition > 0L && ts.nanoTime > 0L && tsDeltaNs in -5_000_000L..1_000_000_000L) {
                        if (ts.framePosition > lastValidTsFramePos) {
                            stableTsHits++
                            lastValidTsFramePos = ts.framePosition
                        }
                        if (stableTsHits >= 3) {
                            val framesInFlight = (totalFramesWritten - ts.framePosition).coerceAtLeast(0L)
                            val speakerAtNextWriteNs =
                                ts.nanoTime + (framesInFlight * 1_000_000_000L) / sampleRate
                            val measuredLatMs = ((speakerAtNextWriteNs - nowNs) / 1_000_000.0)
                                .coerceIn(0.0, 650.0)

                            if (!hwTimestampLocked || abs(measuredLatMs - smoothedHwLatencyMs) > 30.0) {
                                smoothedHwLatencyMs = measuredLatMs
                            } else {
                                smoothedHwLatencyMs = smoothedHwLatencyMs * 0.88 + measuredLatMs * 0.12
                            }
                            hwTimestampLocked = true
                        }
                    }
                }

                val effectiveHwLatencyMs = if (autoHwCompEnabled.get()) {
                    smoothedHwLatencyMs
                } else {
                    0.0
                }
                val speakerOutputTimeMs = nowMs + effectiveHwLatencyMs

                val clk = clockSync.snapshot()
                val gain = java.lang.Float.intBitsToFloat(gainBits.get())
                val res = ringBuffer.renderBlock(
                    outBuf = outBuf,
                    outFrames = blockFrames,
                    speakerOutputTimeMs = speakerOutputTimeMs,
                    clockOffsetMs = clk.clockOffsetMs,
                    clockLocked = clk.locked,
                    syncDelayMs = syncDelayMs.get(),
                    manualOffsetMs = manualOffsetMs.get(),
                    gain = gain,
                )

                val written = activeTrack.write(outBuf, 0, outBuf.size, AudioTrack.WRITE_BLOCKING)
                if (written > 0) {
                    totalFramesWritten += (written / 2)
                    recreateFailures = 0
                    lastRenderHeartbeatMs.set(System.currentTimeMillis())
                } else if (written < 0) {
                    if (!running.get() || Thread.currentThread().isInterrupted) break
                    releaseTrackQuietly(activeTrack)
                    track = null
                    recreateFailures++
                    if (recreateFailures > 5) {
                        break
                    }
                    Thread.sleep(60L)
                    val replacement = runCatching {
                        createAudioTrack(bufferSizeBytes, channelMask, encoding).also { it.play() }
                    }.getOrNull()
                    if (replacement == null) {
                        continue
                    }
                    track = replacement
                    totalFramesWritten = 0L
                    lastValidTsFramePos = -1L
                    stableTsHits = 0
                    hwTimestampLocked = false
                    ringBuffer.requestResync()
                    lastRenderHeartbeatMs.set(System.currentTimeMillis())
                    continue
                }

                // Publish UI stats at ~20 Hz (50ms) so Compose visuals glide effortlessly
                if (nowNs - lastStatsPushNs >= 50_000_000L) {
                    lastStatsPushNs = nowNs
                    onStats(
                        Stats(
                            hwLatencyMs = smoothedHwLatencyMs.toFloat(),
                            hwTimestampActive = hwTimestampLocked,
                            clampedToMinLatency = res.clampedToMinLatency,
                            syncErrorMs = res.syncErrorMs,
                            pllRate = res.pllRate,
                            underruns = res.underruns,
                            audioRms = res.rms,
                            synced = res.synced,
                        )
                    )
                }
            }
        } catch (_: Throwable) {
        } finally {
            running.set(false)
            releaseTrackQuietly(track)
        }
    }
}
