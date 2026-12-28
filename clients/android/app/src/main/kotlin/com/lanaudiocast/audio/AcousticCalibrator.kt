package com.lanaudiocast.audio

import android.annotation.SuppressLint
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.AudioTimestamp
import android.media.MediaRecorder
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.exp
import kotlin.math.ln
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import kotlin.math.sin
import kotlin.math.sqrt

data class ChirpScheduleDto(
    val requestId: Long,
    val chirpTsUs: List<Long>,
    val sampleRate: Int = 48_000,
    val durationMs: Int = 18,
    val f0Hz: Int = 1800,
    val f1Hz: Int = 6200,
)

/**
 * Pure matched-filter cross-correlator + acoustic calibration math matching Rust `audio/chirp.rs`.
 * Separated for deterministic JVM unit testing without hardware mic dependency.
 */
object ChirpMatchedFilter {
    fun generateTemplate(
        sampleRate: Int = 48_000,
        durationMs: Int = 18,
        f0Hz: Float = 1800f,
        f1Hz: Float = 6200f,
    ): FloatArray {
        val n = max(16, (sampleRate * durationMs) / 1000)
        val k = ln((f1Hz / f0Hz).toDouble())
        val totalT = n.toDouble() / sampleRate.toDouble()
        val tpl = FloatArray(n)
        var energy = 0.0
        for (i in 0 until n) {
            val frac = i.toDouble() / max(1, n - 1).toDouble()
            val hann = 0.5 * (1.0 - cos(2.0 * PI * frac))
            val phase = 2.0 * PI * f0Hz.toDouble() * totalT * (exp(k * frac) - 1.0) / k
            val s = (sin(phase) * hann).toFloat()
            tpl[i] = s
            energy += s * s
        }
        val norm = sqrt(energy).toFloat().coerceAtLeast(1e-6f)
        for (i in 0 until n) {
            tpl[i] /= norm
        }
        return tpl
    }

    /**
     * Searches `[searchStartIdx, searchEndIdx)` inside normalized recording [signal]
     * for the strongest normalized correlation peak against [unitTemplate].
     * Returns `(peakSampleIndex, snrRatio)`.
     */
    fun findBestPeak(
        signal: FloatArray,
        unitTemplate: FloatArray,
        searchStartIdx: Int,
        searchEndIdx: Int,
    ): Pair<Int, Float>? {
        val m = unitTemplate.size
        val start = searchStartIdx.coerceIn(0, max(0, signal.size - m))
        val end = min(searchEndIdx, signal.size - m)
        if (end <= start) return null

        val prefixSq = DoubleArray(signal.size + 1)
        for (k in signal.indices) {
            val v = signal[k].toDouble()
            prefixSq[k + 1] = prefixSq[k] + v * v
        }

        var bestIdx = start
        var bestScore = -1f
        var sumAbs = 0.0
        var count = 0

        for (i in start..end) {
            var dot = 0.0
            for (j in 0 until m) {
                dot += signal[i + j].toDouble() * unitTemplate[j].toDouble()
            }
            val segEnergy = (prefixSq[i + m] - prefixSq[i]).coerceAtLeast(0.0)
            val denom = sqrt(segEnergy).toFloat().coerceAtLeast(1e-5f)
            val corr = (abs(dot).toFloat() / denom)
            sumAbs += corr
            count++
            if (corr > bestScore) {
                bestScore = corr
                bestIdx = i
            }
        }

        val mean = (sumAbs / max(1, count)).toFloat().coerceAtLeast(1e-4f)
        return bestIdx to (bestScore / mean)
    }

    /**
     * Computes residual manual offset correction (ms) from recorded 48kHz mono capture
     * and the host's scheduled chirp timestamps.
     * Returns `null` if SNR or inter-pulse agreement fails quality checks.
     */
    fun computeResidualOffsetMs(
        recordedMono: FloatArray,
        recStartLocalMs: Double,
        schedule: ChirpScheduleDto,
        clockOffsetMs: Double,
        syncDelayMs: Int,
        currentManualOffsetMs: Int,
    ): Int? {
        val sr = schedule.sampleRate.coerceAtLeast(8_000)
        val tpl = generateTemplate(sr, schedule.durationMs, schedule.f0Hz.toFloat(), schedule.f1Hz.toFloat())
        val measuredResiduals = mutableListOf<Double>()

        for (tsUs in schedule.chirpTsUs) {
            // Expected acoustic air emission time in phone monotonic clock without manual adjustment
            val expectedLocalMs = ((tsUs / 1000.0) + syncDelayMs) - clockOffsetMs
            val centerIdx = ((expectedLocalMs + currentManualOffsetMs - recStartLocalMs) * sr / 1000.0).toInt()
            val windowSamples = (0.190 * sr).toInt() // search +/-190ms around predicted moment
            val peak = findBestPeak(
                signal = recordedMono,
                unitTemplate = tpl,
                searchStartIdx = centerIdx - windowSamples,
                searchEndIdx = centerIdx + windowSamples,
            ) ?: continue

            val (peakIdx, snr) = peak
            if (snr < 2.2f) continue

            val detectedLocalMs = recStartLocalMs + (peakIdx * 1000.0 / sr)
            // Residual > 0 means phone played late -> subtract from manualOffsetMs (negative shifts earlier)
            val errMs = detectedLocalMs - (expectedLocalMs + currentManualOffsetMs)
            measuredResiduals += errMs
        }

        if (measuredResiduals.size < 2) return null
        val sorted = measuredResiduals.sorted()
        if (sorted.last() - sorted.first() > 4.0) return null

        val medianResidual = sorted[sorted.size / 2]
        // Desired new manual offset cancels the measured air-arrival residual
        return (currentManualOffsetMs - medianResidual).roundToInt().coerceIn(-250, 250)
    }
}

/**
 * Captures ~1.5s of raw microphone audio using UNPROCESSED / VOICE_RECOGNITION and measures
 * exact speaker-to-air offset (eliminating hidden OEM DSP/BT codec lag).
 */
class AcousticCalibrator {
    @SuppressLint("MissingPermission")
    suspend fun captureAndCalibrate(
        scheduleProvider: suspend () -> ChirpScheduleDto?,
        clockSync: NtpClockSync,
        syncDelayMs: Int,
        currentManualOffsetMs: Int,
    ): Result<Int> = withContext(Dispatchers.IO) {
        val sampleRate = 48_000
        val minBuf = AudioRecord.getMinBufferSize(
            sampleRate,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
        ).coerceAtLeast(sampleRate / 10 * 2)

        val sources = listOf(
            MediaRecorder.AudioSource.UNPROCESSED,
            MediaRecorder.AudioSource.VOICE_RECOGNITION,
            MediaRecorder.AudioSource.MIC,
        )

        var recorder: AudioRecord? = null
        for (src in sources) {
            val candidate = runCatching {
                AudioRecord.Builder()
                    .setAudioSource(src)
                    .setAudioFormat(
                        AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(sampleRate)
                            .setChannelMask(AudioFormat.CHANNEL_IN_MONO)
                            .build()
                    )
                    .setBufferSizeInBytes(minBuf * 2)
                    .build()
            }.getOrNull()
            if (candidate != null && candidate.state == AudioRecord.STATE_INITIALIZED) {
                recorder = candidate
                break
            } else {
                runCatching { candidate?.release() }
            }
        }

        val ar = recorder ?: return@withContext Result.failure(
            IllegalStateException("Could not initialize microphone for acoustic calibration")
        )

        try {
            val totalFrames = (sampleRate * 1.55).toInt()
            val pcm = ShortArray(totalFrames)
            val ts = AudioTimestamp()
            ar.startRecording()

            // Wait for host chirp trigger after recorder is warm
            val schedule = scheduleProvider()
                ?: return@withContext Result.failure(
                    IllegalStateException("Host did not emit calibration sweep")
                )

            // Drain pre-schedule buffered mic samples so pcm[0] and fallbackStartMs align tightly
            var drainedPreFrames = 0L
            val drainScratch = ShortArray(1024)
            while (true) {
                val drained = ar.read(drainScratch, 0, drainScratch.size, AudioRecord.READ_NON_BLOCKING)
                if (drained <= 0) break
                drainedPreFrames += drained
            }

            var readFrames = 0
            var anchorLocalMs: Double? = null
            val fallbackStartMs = System.nanoTime() / 1_000_000.0

            while (readFrames < totalFrames) {
                val n = ar.read(pcm, readFrames, min(1024, totalFrames - readFrames))
                if (n <= 0) break
                if (anchorLocalMs == null && ar.getTimestamp(ts, AudioTimestamp.TIMEBASE_MONOTONIC) == AudioRecord.SUCCESS) {
                    if (ts.nanoTime > 0L && ts.framePosition >= drainedPreFrames) {
                        val framesSinceWindowStart = ts.framePosition - drainedPreFrames
                        anchorLocalMs =
                            (ts.nanoTime / 1_000_000.0) - (framesSinceWindowStart * 1000.0 / sampleRate)
                    }
                }
                readFrames += n
            }

            val recStartMs = anchorLocalMs ?: fallbackStartMs
            val floats = FloatArray(readFrames) { i -> pcm[i] / 32768f }
            val clk = clockSync.snapshot()
            if (!clk.locked) {
                return@withContext Result.failure(IllegalStateException("Clock sync not locked yet"))
            }

            val newOffset = ChirpMatchedFilter.computeResidualOffsetMs(
                recordedMono = floats,
                recStartLocalMs = recStartMs,
                schedule = schedule,
                clockOffsetMs = clk.clockOffsetMs,
                syncDelayMs = syncDelayMs,
                currentManualOffsetMs = currentManualOffsetMs,
            ) ?: return@withContext Result.failure(
                IllegalStateException("Chirp not detected clearly — turn up speaker volume slightly and retry")
            )

            Result.success(newOffset)
        } finally {
            runCatching { ar.stop() }
            runCatching { ar.release() }
        }
    }
}
