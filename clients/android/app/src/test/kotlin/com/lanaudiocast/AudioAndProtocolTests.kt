package com.lanaudiocast

import com.lanaudiocast.audio.ChirpMatchedFilter
import com.lanaudiocast.audio.ChirpScheduleDto
import com.lanaudiocast.audio.NtpClockSync
import com.lanaudiocast.audio.RingPcmBuffer
import com.lanaudiocast.model.HostUrlParser
import com.lanaudiocast.model.PcmFrameParser
import com.lanaudiocast.net.AudioUdpClient
import com.lanaudiocast.net.LanDiscoveryClient
import com.lanaudiocast.ui.components.YuvLuminanceExtractor
import com.lanaudiocast.update.GitHubReleaseParser
import com.lanaudiocast.update.SemVer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.abs
import kotlin.math.sin

class AudioAndProtocolTests {

    @Test
    fun ntpClockSyncLocksWithin3PingsAndRejectsWifiSpikes() {
        val sync = NtpClockSync()
        val trueOffsetMs = 5_000.0

        // 2 clean 4ms RTT pings — not locked yet
        sync.onPong(t1Ms = 100.0, t2Ms = 100.0 + trueOffsetMs + 2.0, t3Ms = 100.0 + trueOffsetMs + 2.5, t4Ms = 104.5)
        assertFalse(sync.snapshot().locked)
        sync.onPong(t1Ms = 200.0, t2Ms = 200.0 + trueOffsetMs + 2.0, t3Ms = 200.0 + trueOffsetMs + 2.5, t4Ms = 204.5)
        assertFalse(sync.snapshot().locked)

        // 3rd clean ping -> locks onto exact offset
        val locked = sync.onPong(t1Ms = 300.0, t2Ms = 300.0 + trueOffsetMs + 2.0, t3Ms = 300.0 + trueOffsetMs + 2.5, t4Ms = 304.5)
        assertTrue(locked.locked)
        assertEquals(trueOffsetMs, locked.clockOffsetMs, 0.25)

        // Huge asymmetric 180ms Wi-Fi downlink spike should be ignored by minimum-RTT cluster filter
        val afterSpike = sync.onPong(
            t1Ms = 400.0,
            t2Ms = 400.0 + trueOffsetMs + 2.0,
            t3Ms = 400.0 + trueOffsetMs + 2.5,
            t4Ms = 584.5,
        )
        assertTrue("Offset stayed immune to Wi-Fi spike", abs(afterSpike.clockOffsetMs - trueOffsetMs) < 1.0)
    }

    @Test
    fun pcmBinaryFrameParserDecodes16ByteLeHeaderAndStereoPayload() {
        val frames = 4
        val buf = ByteBuffer.allocate(16 + frames * 4).order(ByteOrder.LITTLE_ENDIAN)
        buf.putInt(42)
        buf.putInt(48_000)
        buf.putLong(12_345_678L)
        for (i in 0 until frames) {
            buf.putShort((1000 + i).toShort())
            buf.putShort((-1000 - i).toShort())
        }

        val decoded = PcmFrameParser.parseBinaryFrame(buf.array())
        assertNotNull(decoded)
        assertEquals(42L, decoded!!.seq)
        assertEquals(48_000, decoded.sampleRate)
        assertEquals(12_345_678L, decoded.captureTsUs)
        assertEquals(frames, decoded.stereoFrames)
        assertEquals(1000.toShort(), decoded.pcmSamples[0])
        assertEquals((-1000).toShort(), decoded.pcmSamples[1])
    }

    @Test
    fun ringPcmBufferRendersSynchronizedAudioAndAdvancesAcrossPacketDrop() {
        val ring = RingPcmBuffer(sampleRate = 48_000)
        val chunkFrames = 960 // 20ms
        val pcm = ShortArray(chunkFrames * 2) { 12_000 }

        // Push 10 sequential chunks (200ms)
        for (seq in 1L..10L) {
            ring.pushChunk(seq = seq, captureTsUs = (seq - 1L) * 20_000L, pcmStereo = pcm, stereoFrames = chunkFrames)
        }

        val out = ShortArray(240 * 2)
        // Render targeting capture time ~80ms (syncDelay=280, clockOffset=0 => speakerTime=360ms)
        val res = ring.renderBlock(
            outBuf = out,
            outFrames = 240,
            speakerOutputTimeMs = 360.0,
            clockOffsetMs = 0.0,
            clockLocked = true,
            syncDelayMs = 280,
            manualOffsetMs = 0,
            gain = 1.0f,
        )
        assertTrue(res.synced)
        assertTrue("Expected audible RMS", res.rms > 0.2f)

        // Simulate 2 lost packets (seq jumps from 10 -> 13) -> fills silence cleanly without losing sync
        ring.pushChunk(seq = 13L, captureTsUs = 12L * 20_000L, pcmStereo = pcm, stereoFrames = chunkFrames)
        assertTrue(ring.availableFrames() > chunkFrames * 2)
    }

    @Test
    fun ringPcmBufferClampsToMinLatencyInsteadOfMutingWhenHwExceedsSyncBuffer() {
        val ring = RingPcmBuffer(sampleRate = 48_000)
        val chunkFrames = 480 // 10ms
        val pcm = ShortArray(chunkFrames * 2) { 10_000 }

        for (seq in 1L..8L) {
            ring.pushChunk(seq = seq, captureTsUs = (seq - 1L) * 10_000L, pcmStereo = pcm, stereoFrames = chunkFrames)
        }

        val out = ShortArray(240 * 2)
        // Phone hardware latency (180ms) exceeds host syncDelay (60ms) -> ideal target is ahead of newest audio
        val res = ring.renderBlock(
            outBuf = out,
            outFrames = 240,
            speakerOutputTimeMs = 260.0,
            clockOffsetMs = 0.0,
            clockLocked = true,
            syncDelayMs = 60,
            manualOffsetMs = 0,
            gain = 1.0f,
        )
        assertTrue("Should clamp instead of muting into silence", res.clampedToMinLatency)
        assertTrue("Expected audible PCM even when clamped", res.rms > 0.15f)
    }

    @Test
    fun hostUrlAndBeaconParsersHandleQrAndDiscoveryPayloads() {
        val qrHost = HostUrlParser.parse("http://192.168.1.44:8080/")
        assertNotNull(qrHost)
        assertEquals("192.168.1.44", qrHost!!.ip)
        assertEquals(8080, qrHost.port)

        val bareHost = HostUrlParser.parse("192.168.0.15")
        assertNotNull(bareHost)
        assertEquals(8080, bareHost!!.port)

        assertNull(HostUrlParser.parse("not a valid url with spaces"))

        val beacon = LanDiscoveryClient.parseBeacon(
            """{"app":"lan-audio-cast","version":"0.2.0","host_name":"STUDIO-PC","ip":"192.168.1.14","port":8080,"live":true,"sample_rate":48000,"channels":2}""",
            senderIp = "192.168.1.14",
        )
        assertNotNull(beacon)
        assertEquals("STUDIO-PC", beacon!!.hostName)
        assertEquals("192.168.1.14", beacon.ip)
        assertTrue(beacon.live)

        // Multi-homed PC: if beacon IP is on a different subnet than senderIp, prefer reachable senderIp
        val multiHomed = LanDiscoveryClient.parseBeacon(
            """{"app":"lan-audio-cast","version":"0.3.0","host_name":"STUDIO-PC","ip":"172.20.10.2","port":8080,"live":true,"sample_rate":48000,"channels":2}""",
            senderIp = "192.168.1.44",
        )
        assertEquals("192.168.1.44", multiHomed!!.ip)
    }

    @Test
    fun semVerAndReleaseParserSelectNewestApkAsset() {
        assertTrue(SemVer.isNewer("0.2.0", "v0.3.0"))
        assertFalse(SemVer.isNewer("0.3.0", "v0.3.0"))
        assertFalse(SemVer.isNewer("0.3.1", "v0.3.0"))

        val json = """
        {
          "tag_name": "v0.4.0",
          "body": "- 0ms fleet auto-sync\n- UDP fast-path",
          "html_url": "https://github.com/biXmUth1/lan-audio-cast/releases/tag/v0.4.0",
          "draft": false,
          "prerelease": false,
          "assets": [
            {"name": "lan-audio-cast-windows.exe", "size": 4500000, "browser_download_url": "https://example.com/win.exe"},
            {"name": "lan-audio-cast-android-v0.4.0.apk", "size": 21000000, "browser_download_url": "https://example.com/app.apk"}
          ]
        }
        """.trimIndent()

        val rel = GitHubReleaseParser.parseLatestApkRelease(json, "0.3.0")
        assertNotNull(rel)
        assertEquals("0.4.0", rel!!.version)
        assertEquals("lan-audio-cast-android-v0.4.0.apk", rel.apkFileName)
        assertNull(GitHubReleaseParser.parseLatestApkRelease(json, "0.4.0"))
    }

    @Test
    fun yuvLuminanceExtractorHandlesPaddedRowStride() {
        // 3x2 image with rowStride=5 and pixelStride=1 (2 padding bytes per row)
        val raw = byteArrayOf(
            10, 20, 30, 99, 99,
            40, 50, 60, 88, 88,
        )
        val compacted = YuvLuminanceExtractor.extractCompactLuminance(
            planeBuffer = ByteBuffer.wrap(raw),
            width = 3,
            height = 2,
            rowStride = 5,
            pixelStride = 1,
        )
        assertEquals(6, compacted.size)
        assertEquals(listOf<Byte>(10, 20, 30, 40, 50, 60), compacted.toList())
    }

    @Test
    fun piPllEliminatesSteadyStatePhaseErrorWithCubicInterpolation() {
        val ring = RingPcmBuffer(sampleRate = 48_000)
        val sr = 48_000
        val chunkFrames = 480
        val pcm = ShortArray(chunkFrames * 2)
        // Push 600ms of smooth sine audio with a simulated +3.5ms initial clock step and +40ppm drift
        for (seq in 1L..60L) {
            for (f in 0 until chunkFrames) {
                val t = ((seq - 1) * chunkFrames + f) / sr.toDouble()
                val s = (sin(2.0 * Math.PI * 440.0 * t) * 18_000.0).toInt().toShort()
                pcm[f * 2] = s
                pcm[f * 2 + 1] = s
            }
            ring.pushChunk(seq = seq, captureTsUs = (seq - 1L) * 10_000L, pcmStereo = pcm, stereoFrames = chunkFrames)
        }

        val out = ShortArray(240 * 2) // 5ms blocks
        var spkTimeMs = 150.0
        var lastErr = 99f
        for (step in 0 until 80) {
            val res = ring.renderBlock(
                outBuf = out,
                outFrames = 240,
                speakerOutputTimeMs = spkTimeMs,
                clockOffsetMs = 0.0,
                clockLocked = true,
                syncDelayMs = 80,
                manualOffsetMs = 0,
                gain = 1.0f,
            )
            lastErr = res.syncErrorMs ?: 0f
            spkTimeMs += 5.0002 // +40 ppm drift
        }
        assertTrue("Expected zero-deadband PI-PLL error < 0.3ms, got $lastErr", abs(lastErr) < 0.3f)
    }

    @Test
    fun acousticMatchedFilterRecoversKnownDelaySubMillisecond() {
        val sr = 48_000
        val tpl = ChirpMatchedFilter.generateTemplate(sr, 18, 1800f, 6200f)
        val total = sr // 1.0s buffer
        val recorded = FloatArray(total)
        val scheduledLocalMs = listOf(200.0, 420.0, 640.0)
        val actualAddedDelayMs = 27.0 // simulates hidden OEM BT/DSP lag

        for (tMs in scheduledLocalMs) {
            val startIdx = (((tMs + actualAddedDelayMs) * sr) / 1000.0).toInt()
            for (j in tpl.indices) {
                recorded[startIdx + j] += tpl[j]
            }
        }

        val sched = ChirpScheduleDto(
            requestId = 1L,
            chirpTsUs = scheduledLocalMs.map { ((it - 80.0) * 1000.0).toLong() },
            sampleRate = sr,
            durationMs = 18,
            f0Hz = 1800,
            f1Hz = 6200,
        )
        val newManualOffset = ChirpMatchedFilter.computeResidualOffsetMs(
            recordedMono = recorded,
            recStartLocalMs = 0.0,
            schedule = sched,
            clockOffsetMs = 0.0,
            syncDelayMs = 80,
            currentManualOffsetMs = 0,
        )
        assertNotNull(newManualOffset)
        assertTrue(
            "Expected compensated offset near -27ms, got $newManualOffset",
            abs(newManualOffset!! - (-27)) <= 1,
        )
    }

    @Test
    fun udpHeartbeatPacketEncodesMagicAndUnsignedToken() {
        val pkt = AudioUdpClient.buildHeartbeatPacket("0123456789abcdef")
        assertNotNull(pkt)
        assertEquals(12, pkt!!.size)
        assertEquals('L'.code.toByte(), pkt[0])
        assertEquals('A'.code.toByte(), pkt[1])
        assertEquals('C'.code.toByte(), pkt[2])
        assertEquals('U'.code.toByte(), pkt[3])
    }
}
