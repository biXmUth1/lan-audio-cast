package com.lanaudiocast

import com.lanaudiocast.audio.AudioCastService
import com.lanaudiocast.audio.ChirpMatchedFilter
import com.lanaudiocast.audio.ChirpScheduleDto
import com.lanaudiocast.audio.HwLatencyFilter
import com.lanaudiocast.audio.NtpClockSync
import com.lanaudiocast.audio.RingPcmBuffer
import com.lanaudiocast.model.AudioRouteInfo
import com.lanaudiocast.model.HostUrlParser
import com.lanaudiocast.model.OutputRouteType
import com.lanaudiocast.model.PcmFrameParser
import com.lanaudiocast.net.AudioUdpClient
import com.lanaudiocast.net.AudioWebSocketClient
import com.lanaudiocast.net.LanDiscoveryClient
import com.lanaudiocast.ui.components.YuvLuminanceExtractor
import com.lanaudiocast.update.GitHubReleaseParser
import com.lanaudiocast.update.SemVer
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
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
    private val testJson = Json { ignoreUnknownKeys = true }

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

    @Test
    fun ringPcmBufferBackfillsOutOfOrderUdpPacketsWithoutSilenceGap() {
        val ring = RingPcmBuffer(sampleRate = 48_000)
        val chunkFrames = 240 // 5ms UDP packet
        val steady = ShortArray(chunkFrames * 2) { 10_000 }
        val lateAccent = ShortArray(chunkFrames * 2) { 22_000 }

        // Push 10..=19 (50ms), skip 20, push 21..=30 (so chunk 20 sits at 50..55ms unread)
        for (seq in 10L..19L) {
            ring.pushChunk(seq = seq, captureTsUs = (seq - 10L) * 5_000L, pcmStereo = steady, stereoFrames = chunkFrames, fromUdp = true)
        }
        // Packet 21 arrives before packet 20 -> pre-zeroes slot 20
        ring.pushChunk(seq = 21L, captureTsUs = 11L * 5_000L, pcmStereo = steady, stereoFrames = chunkFrames, fromUdp = true)
        // Late packet 20 arrives while still far ahead of read head -> backfills slot 20 in-place
        ring.pushChunk(seq = 20L, captureTsUs = 10L * 5_000L, pcmStereo = lateAccent, stereoFrames = chunkFrames, fromUdp = true)
        // Push 22..=30 so sync window has plenty of audio
        for (seq in 22L..30L) {
            ring.pushChunk(seq = seq, captureTsUs = (seq - 10L) * 5_000L, pcmStereo = steady, stereoFrames = chunkFrames, fromUdp = true)
        }

        // Render starting right at capture time 50.0ms (chunk 20's backfilled slot):
        // targetCaptureMs = speakerOutputTimeMs + clockOffset - syncDelay = 130 + 0 - 80 = 50.0ms
        val out = ShortArray(chunkFrames * 2)
        val res = ring.renderBlock(
            outBuf = out,
            outFrames = chunkFrames,
            speakerOutputTimeMs = 130.0,
            clockOffsetMs = 0.0,
            clockLocked = true,
            syncDelayMs = 80,
            manualOffsetMs = 0,
            gain = 1.0f,
        )
        assertTrue(res.synced)
        // Expected RMS of 22000/32768 = ~0.67 (vs 0.0 if dropped as silence)
        assertTrue("Expected backfilled UDP chunk energy > 0.45, got ${res.rms}", res.rms > 0.45f)
    }

    @Test
    fun ringPcmBufferDeduplicatesWsToUdpHandoffOverlap() {
        val ring = RingPcmBuffer(sampleRate = 48_000)
        val wsFrames = 480 // 10ms WS chunk
        val udpFrames = 240 // 5ms UDP sub-chunk
        val wsPcm = ShortArray(wsFrames * 2) { 8_000 }
        val udpPcm = ShortArray(udpFrames * 2) { 8_000 }

        // WS delivers 0..10ms (seq 1) and 10..20ms (seq 2) -> 960 frames buffered
        ring.pushChunk(seq = 1L, captureTsUs = 0L, pcmStereo = wsPcm, stereoFrames = wsFrames, fromUdp = false)
        ring.pushChunk(seq = 2L, captureTsUs = 10_000L, pcmStereo = wsPcm, stereoFrames = wsFrames, fromUdp = false)
        assertEquals(960, ring.availableFrames())

        // UDP activates and delivers overlapping [10..15ms] and [15..20ms], then fresh [20..25ms]
        ring.pushChunk(seq = 2L, captureTsUs = 10_000L, pcmStereo = udpPcm, stereoFrames = udpFrames, fromUdp = true)
        ring.pushChunk(seq = 3L, captureTsUs = 15_000L, pcmStereo = udpPcm, stereoFrames = udpFrames, fromUdp = true)
        assertEquals("Overlapping UDP chunks must not duplicate buffered frames", 960, ring.availableFrames())

        ring.pushChunk(seq = 4L, captureTsUs = 20_000L, pcmStereo = udpPcm, stereoFrames = udpFrames, fromUdp = true)
        assertEquals("Only fresh 5ms UDP chunk should advance ring by 240 frames", 1200, ring.availableFrames())
    }

    @Test
    fun ringPcmBufferPreservesContinuousUdpWaveformUnderTimestampJitter() {
        val sr = 48_000
        val ring = RingPcmBuffer(sampleRate = sr)
        val chunkFrames = 240 // 5ms UDP chunk
        val pcm = ShortArray(chunkFrames * 2)
        // Deterministic ±3.5ms host timestamp jitter including >5ms peak-to-peak negative swings
        val jitterPatternUs = longArrayOf(0L, -3_500L, 3_500L, -2_800L, 2_100L, -3_400L, 3_200L, -1_500L)
        val baseStartUs = 100_000L

        fun pushJitteredUdpChunk(chunkIdx: Int) {
            val seq = chunkIdx.toLong() + 1L
            for (f in 0 until chunkFrames) {
                val t = (chunkIdx.toLong() * chunkFrames + f) / sr.toDouble()
                val s = (sin(2.0 * Math.PI * 440.0 * t) * 18_000.0).toInt().toShort()
                pcm[f * 2] = s
                pcm[f * 2 + 1] = s
            }
            val jitterUs = jitterPatternUs[chunkIdx % jitterPatternUs.size]
            val captureTsUs = baseStartUs + chunkIdx.toLong() * 5_000L + jitterUs
            val before = ring.availableFrames()
            ring.pushChunk(
                seq = seq,
                captureTsUs = captureTsUs,
                pcmStereo = pcm,
                stereoFrames = chunkFrames,
                fromUdp = true,
            )
            assertEquals(
                "UDP chunk $chunkIdx must advance availableFrames by exact $chunkFrames despite ${jitterUs}us jitter",
                before + chunkFrames,
                ring.availableFrames(),
            )
        }

        // Warm up with 20 chunks (100ms: nominal capture 100ms..200ms)
        var nextChunk = 0
        repeat(20) { pushJitteredUdpChunk(nextChunk++) }

        val out = ShortArray(chunkFrames * 2)
        val renderedLeft = ArrayList<Short>(60 * chunkFrames)
        // Target capture time 150ms (syncDelay=80ms, clockOffset=0 => speakerOutputTimeMs=230ms)
        var spkTimeMs = 230.0
        var lastUnderruns = 0
        for (block in 0 until 60) {
            pushJitteredUdpChunk(nextChunk++)
            val res = ring.renderBlock(
                outBuf = out,
                outFrames = chunkFrames,
                speakerOutputTimeMs = spkTimeMs,
                clockOffsetMs = 0.0,
                clockLocked = true,
                syncDelayMs = 80,
                manualOffsetMs = 0,
                gain = 1.0f,
            )
            assertTrue("Expected continuous sync lock at block $block", res.synced)
            assertEquals("Expected zero underruns at block $block", 0, res.underruns)
            if (block > 0) {
                assertTrue("Expected audible 440Hz sine at block $block (rms=${res.rms})", res.rms > 0.3f)
            }
            lastUnderruns = res.underruns
            for (i in 0 until chunkFrames) {
                renderedLeft.add(out[i * 2])
            }
            spkTimeMs += 5.0
        }

        assertEquals(0, lastUnderruns)
        // Skip initial 4ms fade-in (192 frames); normal 440Hz step at 48kHz is ~1,037/sample
        var maxStep = 0
        for (i in 220 until renderedLeft.size) {
            val step = abs(renderedLeft[i].toInt() - renderedLeft[i - 1].toInt())
            if (step > maxStep) maxStep = step
        }
        assertTrue(
            "Expected continuous glitch-free 440Hz sine under ±3.5ms jitter (maxStep=$maxStep)",
            maxStep < 2_200,
        )
    }

    @Test
    fun pcmBinaryFrameParserRejectsMalformedAlignmentSampleRateAndNegativeTimestamp() {
        // Odd byte length (19 bytes) -> not 4-byte stereo frame aligned
        assertNull(PcmFrameParser.parseBinaryFrame(ByteArray(19)))
        // 18 bytes -> 2 bytes payload (not stereo 4-byte aligned)
        assertNull(PcmFrameParser.parseBinaryFrame(ByteArray(18)))

        fun makeFrame(rate: Int, tsUs: Long): ByteArray =
            ByteBuffer.allocate(20).order(ByteOrder.LITTLE_ENDIAN).apply {
                putInt(1)
                putInt(rate)
                putLong(tsUs)
                putShort(100)
                putShort(-100)
            }.array()

        assertNull(PcmFrameParser.parseBinaryFrame(makeFrame(rate = 1, tsUs = 1000L)))
        assertNull(PcmFrameParser.parseBinaryFrame(makeFrame(rate = 999_999, tsUs = 1000L)))
        assertNull(PcmFrameParser.parseBinaryFrame(makeFrame(rate = 48_000, tsUs = -10L)))

        val defaulted = PcmFrameParser.parseBinaryFrame(makeFrame(rate = 0, tsUs = 1000L))
        assertNotNull(defaulted)
        assertEquals(48_000, defaulted!!.sampleRate)
    }

    @Test
    fun hostUrlParserHandlesCaseInsensitiveSchemesStrictIpv4AndIpv6() {
        val upper = HostUrlParser.parse("HTTP://192.168.1.14:8080/")
        assertNotNull(upper)
        assertEquals("192.168.1.14", upper!!.ip)
        assertEquals(8080, upper.port)

        val custom = HostUrlParser.parse("LAN-AUDIO-CAST://10.0.0.5:9090?foo=bar")
        assertNotNull(custom)
        assertEquals("10.0.0.5", custom!!.ip)
        assertEquals(9090, custom.port)

        val mdns = HostUrlParser.parse("studio-pc.local:8080")
        assertNotNull(mdns)
        assertEquals("studio-pc.local", mdns!!.ip)

        val ipv6 = HostUrlParser.parse("[fe80::1]:8080")
        assertNotNull(ipv6)
        assertEquals("[fe80::1]", ipv6!!.ip)
        assertEquals(8080, ipv6.port)

        assertNull(HostUrlParser.parse("999.999.999.999"))
        assertNull(HostUrlParser.parse("192.168.1"))
        assertNull(HostUrlParser.parse("192.168.1.1:8080:9999"))
        assertNull(HostUrlParser.parse("192.168.1.1:0"))
        assertNull(HostUrlParser.parse("192.168.1.1:70000"))
        assertNull(HostUrlParser.parse(""))
    }

    @Test
    fun gitHubReleaseParserRejectsNonHttpsAndSanitizesAssetFilename() {
        val insecureJson = """
        {
          "tag_name": "v0.9.0",
          "draft": false,
          "prerelease": false,
          "assets": [
            {"name": "app.apk", "size": 1000, "browser_download_url": "http://insecure.example/app.apk"}
          ]
        }
        """.trimIndent()
        assertNull(GitHubReleaseParser.parseLatestApkRelease(insecureJson, "0.3.0"))

        val traversalJson = """
        {
          "tag_name": "v0.9.0",
          "html_url": "https://github.com/biXmUth1/lan-audio-cast/releases/tag/v0.9.0",
          "draft": false,
          "prerelease": false,
          "assets": [
            {"name": "../../weird name.apk", "size": 1000, "browser_download_url": "https://github.com/releases/app.apk"}
          ]
        }
        """.trimIndent()
        val parsed = GitHubReleaseParser.parseLatestApkRelease(traversalJson, "0.3.0")
        assertNotNull(parsed)
        assertEquals("weird_name.apk", parsed!!.apkFileName)
    }

    @Test
    fun reconnectBackoffProgressesExponentiallyAndCapsAtFiveSeconds() {
        assertEquals(1_000L, AudioCastService.computeReconnectDelayMs(-1))
        assertEquals(1_000L, AudioCastService.computeReconnectDelayMs(0))
        assertEquals(1_600L, AudioCastService.computeReconnectDelayMs(1))
        assertEquals(2_560L, AudioCastService.computeReconnectDelayMs(2))
        assertEquals(4_096L, AudioCastService.computeReconnectDelayMs(3))
        assertEquals(5_000L, AudioCastService.computeReconnectDelayMs(4))
        assertEquals(5_000L, AudioCastService.computeReconnectDelayMs(15))
    }

    @Test
    fun discoveryBeaconRejectsOutOfRangePortAndTelemetryEscapesControlChars() {
        assertNull(
            LanDiscoveryClient.parseBeacon(
                """{"app":"lan-audio-cast","host_name":"PC","ip":"192.168.1.10","port":0,"live":true}""",
                senderIp = "192.168.1.10",
            )
        )
        assertNull(
            LanDiscoveryClient.parseBeacon(
                """{"app":"lan-audio-cast","host_name":"PC","ip":"192.168.1.10","port":70000,"live":true}""",
                senderIp = "192.168.1.10",
            )
        )

        val encoded = AudioWebSocketClient.encodeTelemetryJson(
            deviceName = "Pixel \"8\"\nLine2\tTab",
            snap = AudioWebSocketClient.TelemetrySnapshot(
                route = AudioRouteInfo(
                    type = OutputRouteType.BLUETOOTH,
                    name = "BT\r\nHeadset\\Pro",
                    deviceKey = "bt:headset",
                ),
                hwLatencyMs = 172.34f,
                syncErrorMs = -0.45f,
                rttMs = Float.NaN,
            ),
        )
        val parsed = Json.parseToJsonElement(encoded).jsonObject
        assertEquals("client_telemetry", parsed["type"]?.jsonPrimitive?.content)
        assertEquals("Pixel \"8\"\nLine2\tTab", parsed["device_name"]?.jsonPrimitive?.content)
        assertEquals("BT\r\nHeadset\\Pro", parsed["output_name"]?.jsonPrimitive?.content)
        assertEquals("0.0", parsed["rtt_ms"]?.jsonPrimitive?.content)
    }

    @Test
    fun hostUrlParserExtractsQrPinFragmentWithoutLeakingIntoUrlsOrSerialization() {
        val parsed = HostUrlParser.parse("http://192.168.1.44:8080/#pin=482910")
        assertNotNull(parsed)
        assertEquals("192.168.1.44", parsed!!.ip)
        assertEquals(8080, parsed.port)
        assertEquals("482910", parsed.pairingPin)
        assertEquals("http://192.168.1.44:8080", parsed.httpBaseUrl)
        assertEquals("ws://192.168.1.44:8080/ws/audio", parsed.wsAudioUrl)
        assertEquals("http://192.168.1.44:8080/stream.mp3", parsed.mp3StreamUrl)

        // @Transient guarantees pairingPin is NEVER serialized into persistent recent_hosts storage.
        val encoded = Json.encodeToString(com.lanaudiocast.model.HostEndpoint.serializer(), parsed)
        assertFalse("pairingPin must never be serialized to disk", encoded.contains("482910"))

        // Non-6-digit or missing PIN fragment returns null pairingPin.
        assertNull(HostUrlParser.parse("http://192.168.1.44:8080/#pin=12345")!!.pairingPin)
        assertNull(HostUrlParser.parse("http://192.168.1.44:8080/#pin=abcdef")!!.pairingPin)
        assertNull(HostUrlParser.parse("http://192.168.1.44:8080")!!.pairingPin)
    }

    @Test
    fun discoveryBeaconAndPublicStatusDecodeV040PairingFields() {
        val beacon = LanDiscoveryClient.parseBeacon(
            """{"app":"lan-audio-cast","version":"0.4.0","protocol_version":2,"host_id":"host-uuid-42","pin_required":true,"host_name":"STUDIO-PC","ip":"192.168.1.14","port":8080,"live":true,"sample_rate":48000,"channels":2}""",
            senderIp = "192.168.1.14",
        )
        assertNotNull(beacon)
        assertEquals("host-uuid-42", beacon!!.hostId)
        assertTrue(beacon.pinRequired)

        val status = testJson.decodeFromString(
            com.lanaudiocast.model.PublicStatusDto.serializer(),
            """{"version":"0.4.0","protocol_version":2,"host_id":"host-uuid-42","pin_required":true,"paired":true,"blocked":false,"live":true,"sample_rate":48000,"channels":2,"sync_delay_ms":80,"auto_sync_delay":true,"master_delay_ms":0,"mp3_available":true,"client_count":1,"kicked":false}""",
        )
        assertEquals("0.4.0", status.version)
        assertEquals(2, status.protocolVersion)
        assertEquals("host-uuid-42", status.hostId)
        assertTrue(status.pinRequired)
        assertTrue(status.paired)
        assertFalse(status.blocked)
    }

    @Test
    fun ringPcmBufferMinLatencyClampNeverRewindsOrBuzzesAcrossBurstJitter() {
        val sr = 48_000
        val ring = RingPcmBuffer(sampleRate = sr)
        val chunkFrames = 480 // 10ms host chunk
        val pcm = ShortArray(chunkFrames * 2)

        fun pushSineChunk(seq: Long) {
            for (f in 0 until chunkFrames) {
                val t = ((seq - 1L) * chunkFrames + f) / sr.toDouble()
                val s = (sin(2.0 * Math.PI * 440.0 * t) * 18_000.0).toInt().toShort()
                pcm[f * 2] = s
                pcm[f * 2 + 1] = s
            }
            ring.pushChunk(seq = seq, captureTsUs = (seq - 1L) * 10_000L, pcmStereo = pcm, stereoFrames = chunkFrames)
        }

        // Warm up with 80ms of continuous 440Hz sine
        var nextSeq = 1L
        repeat(8) { pushSineChunk(nextSeq++) }

        val out = ShortArray(240 * 2) // 5ms render blocks
        val renderedLeft = ArrayList<Short>(60 * 240)
        // Simulate Pixel 8 Pro speaker hwLatencyMs (140ms) exceeding syncDelayMs (80ms)
        var spkTimeMs = 220.0
        var lastUnderruns = 0
        for (block in 0 until 60) {
            // Bursty Wi-Fi delivery: 20ms pairs every 4th 5ms render block (20ms jitter bursts)
            if (block > 0 && block % 4 == 0) {
                pushSineChunk(nextSeq++)
                pushSineChunk(nextSeq++)
            }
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
            assertTrue("Expected clamped min-latency mode at block $block", res.clampedToMinLatency)
            assertTrue("Expected continuous sync lock at block $block", res.synced)
            lastUnderruns = res.underruns
            for (i in 0 until 240) {
                renderedLeft.add(out[i * 2])
            }
            spkTimeMs += 5.0
        }

        assertEquals("32ms min-latency cushion must prevent underruns across 20ms bursts", 0, lastUnderruns)
        // Check waveform smoothness after initial 4ms fade-in (normal 440Hz slope is ~1,037/sample)
        var maxStep = 0
        for (i in 220 until renderedLeft.size) {
            val step = abs(renderedLeft[i].toInt() - renderedLeft[i - 1].toInt())
            if (step > maxStep) maxStep = step
        }
        assertTrue(
            "Expected glitch-free 440Hz sine without backward grain-replay buzz (maxStep=$maxStep)",
            maxStep < 2_200,
        )
    }

    @Test
    fun ringPcmBufferConcealsBriefWifiUnderrunWithoutDroppingSyncOrClicking() {
        val sr = 48_000
        val ring = RingPcmBuffer(sampleRate = sr)
        val chunkFrames = 480
        val pcm = ShortArray(chunkFrames * 2)

        fun pushSineChunk(seq: Long) {
            for (f in 0 until chunkFrames) {
                val t = ((seq - 1L) * chunkFrames + f) / sr.toDouble()
                val s = (sin(2.0 * Math.PI * 440.0 * t) * 18_000.0).toInt().toShort()
                pcm[f * 2] = s
                pcm[f * 2 + 1] = s
            }
            ring.pushChunk(seq = seq, captureTsUs = (seq - 1L) * 10_000L, pcmStereo = pcm, stereoFrames = chunkFrames)
        }

        var nextSeq = 1L
        repeat(6) { pushSineChunk(nextSeq++) } // 60ms buffered

        val out = ShortArray(240 * 2)
        val renderedLeft = ArrayList<Short>(20 * 240)
        // Start near capture=35ms (speaker=115ms, syncDelay=80ms) so 25ms remains before exhaustion
        var spkTimeMs = 115.0
        var sawUnderrun = false
        for (block in 0 until 8) {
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
            assertTrue("Brief 15ms Wi-Fi stall must keep synced=true (block $block)", res.synced)
            if (res.underruns > 0) sawUnderrun = true
            for (i in 0 until 240) renderedLeft.add(out[i * 2])
            spkTimeMs += 5.0
        }
        assertTrue("Expected brief underrun during 40ms packet drought", sawUnderrun)

        // Deliver delayed Wi-Fi burst and verify click-free crossfade recovery
        repeat(6) { pushSineChunk(nextSeq++) }
        for (block in 0 until 4) {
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
            assertTrue(res.synced)
            for (i in 0 until 240) renderedLeft.add(out[i * 2])
            spkTimeMs += 5.0
        }

        var maxStep = 0
        for (i in 220 until renderedLeft.size) {
            val step = abs(renderedLeft[i].toInt() - renderedLeft[i - 1].toInt())
            if (step > maxStep) maxStep = step
        }
        assertTrue(
            "Expected smooth underrun decay and crossfade recovery without full-scale click (maxStep=$maxStep)",
            maxStep < 2_800,
        )
    }

    @Test
    fun hwLatencyFilterRejectsHalTimestampSpikesAndEliminatesFastJitter() {
        val filter = HwLatencyFilter(initialMs = 32.0)
        // Warm-up on 78ms Pixel speaker baseline
        repeat(15) { filter.update(78.0) }
        assertTrue(filter.locked)
        assertEquals(78.0, filter.smoothedMs, 0.5)

        // Pollute steady-state with ±18ms alternating DMA jitter and isolated +65ms HAL spikes
        var minOut = Double.MAX_VALUE
        var maxOut = Double.MIN_VALUE
        var prev = filter.smoothedMs
        var maxDelta = 0.0
        for (i in 0 until 40) {
            val sample = when {
                i % 9 == 0 -> 143.0 // isolated +65ms spike
                i % 2 == 0 -> 96.0  // +18ms DMA burst
                else -> 60.0        // -18ms DMA burst
            }
            val out = filter.update(sample)
            minOut = minOf(minOut, out)
            maxOut = maxOf(maxOut, out)
            maxDelta = maxOf(maxDelta, abs(out - prev))
            prev = out
        }
        assertTrue("Isolated spikes must not pull latency toward 143ms (got $maxOut)", maxOut < 82.0)
        assertTrue("Steady-state per-step ripple must stay <0.35ms (got $maxDelta)", maxDelta < 0.35)

        // Genuine sustained shift to 185ms (Bluetooth switch) steps cleanly after >= 12 samples
        repeat(18) { filter.update(185.0) }
        assertTrue(
            "Expected filter to track sustained 185ms route shift (got ${filter.smoothedMs})",
            filter.smoothedMs in 180.0..190.0,
        )
    }
}
