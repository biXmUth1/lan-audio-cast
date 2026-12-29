package com.lanaudiocast.model

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.Transient
import java.nio.ByteBuffer
import java.nio.ByteOrder

@Serializable
data class HostEndpoint(
    val ip: String,
    val port: Int = 8080,
    val hostName: String = ip,
    val hostId: String? = null,
    val pinRequired: Boolean = true,
    val live: Boolean = false,
    val sampleRate: Int = 48_000,
    val channels: Int = 2,
    val lastSeenMs: Long = 0L,
    val isRecentOnly: Boolean = false,
    @Transient val pairingPin: String? = null,
) {
    val addressKey: String get() = "$ip:$port"
    val httpBaseUrl: String get() = "http://$ip:$port"
    val wsAudioUrl: String get() = "ws://$ip:$port/ws/audio"
    val mp3StreamUrl: String get() = "http://$ip:$port/stream.mp3"
}

@Serializable
data class DiscoveryBeaconDto(
    val app: String = "",
    val version: String = "",
    @SerialName("protocol_version") val protocolVersion: Int = 1,
    @SerialName("host_id") val hostId: String = "",
    @SerialName("pin_required") val pinRequired: Boolean = false,
    @SerialName("host_name") val hostName: String = "",
    val ip: String = "",
    val port: Int = 8080,
    val live: Boolean = false,
    @SerialName("sample_rate") val sampleRate: Int = 48_000,
    val channels: Int = 2,
)

@Serializable
data class PublicStatusDto(
    val version: String = "",
    @SerialName("protocol_version") val protocolVersion: Int = 1,
    @SerialName("host_id") val hostId: String = "",
    @SerialName("pin_required") val pinRequired: Boolean = false,
    val paired: Boolean = false,
    val blocked: Boolean = false,
    val live: Boolean = false,
    @SerialName("sample_rate") val sampleRate: Int = 48_000,
    val channels: Int = 2,
    @SerialName("sync_delay_ms") val syncDelayMs: Int = 80,
    @SerialName("auto_sync_delay") val autoSyncDelay: Boolean = true,
    @SerialName("master_delay_ms") val masterDelayMs: Int = 0,
    @SerialName("mp3_available") val mp3Available: Boolean = false,
    @SerialName("client_count") val clientCount: Int = 0,
    val kicked: Boolean = false,
)

enum class OutputRouteType(val protocolKey: String, val label: String, val baselineLatencyMs: Float) {
    SPEAKER("speaker", "Phone speaker", 32f),
    WIRED("wired", "Wired headphones", 16f),
    USB("usb", "USB audio DAC", 20f),
    BLUETOOTH("bluetooth", "Bluetooth audio", 165f),
    UNKNOWN("unknown", "Audio output", 35f),
}

data class AudioRouteInfo(
    val type: OutputRouteType = OutputRouteType.SPEAKER,
    val name: String = "Phone speaker",
    val deviceKey: String = "speaker:builtin",
)

enum class StreamMode {
    SYNCED_NATIVE,
    MP3_FALLBACK,
}

enum class PlaybackPhase {
    IDLE,
    CONNECTING,
    LOCKING_CLOCK,
    BUFFERING,
    LIVE,
    RECONNECTING,
    ERROR,
}

data class SyncTelemetry(
    val clockOffsetMs: Double = 0.0,
    val minRttMs: Double? = null,
    val lockSamples: Int = 0,
    val clockLocked: Boolean = false,
    val hwLatencyMs: Float = 0f,
    val hwTimestampActive: Boolean = false,
    val clampedToMinLatency: Boolean = false,
    val syncErrorMs: Float? = null,
    val pllRate: Float = 1.0f,
    val underruns: Int = 0,
    val audioRms: Float = 0f,
    val syncDelayMs: Int = 80,
    val mp3Available: Boolean = true,
    val udpActive: Boolean = false,
    val autoSyncDelay: Boolean = true,
    val calibrating: Boolean = false,
    val calibrationStatus: String? = null,
)

data class DecodedAudioFrame(
    val seq: Long,
    val sampleRate: Int,
    val captureTsUs: Long,
    val pcmSamples: ShortArray,
    val stereoFrames: Int,
)

object PcmFrameParser {
    const val HEADER_BYTES = 16

    fun parseBinaryFrame(bytes: ByteArray): DecodedAudioFrame? {
        if (bytes.size <= HEADER_BYTES) return null
        val pcmByteLen = bytes.size - HEADER_BYTES
        if (pcmByteLen % 4 != 0) return null
        val stereoFrames = pcmByteLen / 4
        if (stereoFrames <= 0) return null

        val header = ByteBuffer.wrap(bytes, 0, HEADER_BYTES).order(ByteOrder.LITTLE_ENDIAN)
        val seq = header.int.toLong() and 0xFFFF_FFFFL
        val rawRate = header.int
        val sampleRate = when {
            rawRate == 0 -> 48_000
            rawRate in 8_000..192_000 -> rawRate
            else -> return null
        }
        val captureTsUs = header.long
        if (captureTsUs < 0L) return null

        val pcm = ShortArray(stereoFrames * 2)
        val pcmBuf = ByteBuffer.wrap(bytes, HEADER_BYTES, stereoFrames * 4).order(ByteOrder.LITTLE_ENDIAN)
        pcmBuf.asShortBuffer().get(pcm)

        return DecodedAudioFrame(
            seq = seq,
            sampleRate = sampleRate,
            captureTsUs = captureTsUs,
            pcmSamples = pcm,
            stereoFrames = stereoFrames,
        )
    }
}

object HostUrlParser {
    private val HOSTNAME_REGEX = Regex("^[A-Za-z0-9](?:[A-Za-z0-9._-]{0,251}[A-Za-z0-9])?$")
    private val IPV6_INNER_REGEX = Regex("^[0-9A-Fa-f:]+$")
    private val QR_PIN_FRAGMENT_REGEX = Regex("(?:^|&)pin=(\\d{6})(?:$|&)", RegexOption.IGNORE_CASE)
    private val SCHEMES = listOf("http://", "https://", "ws://", "wss://", "lan-audio-cast://")

    private fun isValidIpv4(candidate: String): Boolean {
        val octets = candidate.split(".")
        if (octets.size != 4) return false
        for (part in octets) {
            if (part.isEmpty() || part.length > 3 || !part.all { it.isDigit() }) return false
            val value = part.toIntOrNull() ?: return false
            if (value !in 0..255) return false
        }
        return true
    }

    /**
     * Accepts raw inputs from QR codes or manual entry:
     * - "http://192.168.1.14:8080/#pin=123456" (QR pairing with embedded 6-digit PIN fragment)
     * - "http://192.168.1.14:8080" (case-insensitive scheme)
     * - "https://192.168.1.14:8080/"
     * - "lan-audio-cast://192.168.1.14:8080"
     * - "192.168.1.14:8080"
     * - "192.168.1.14" (defaults to port 8080)
     */
    fun parse(raw: String): HostEndpoint? {
        val trimmedRaw = raw.trim()
        val fragment = trimmedRaw.substringAfter("#", "")
        val extractedPin = if (fragment.isNotEmpty()) {
            QR_PIN_FRAGMENT_REGEX.find(fragment)?.groupValues?.getOrNull(1)
        } else {
            null
        }

        var cleaned = trimmedRaw
        for (scheme in SCHEMES) {
            if (cleaned.startsWith(scheme, ignoreCase = true)) {
                cleaned = cleaned.substring(scheme.length)
                break
            }
        }
        cleaned = cleaned
            .substringBefore("#")
            .substringBefore("?")
            .substringBefore("/")
            .trim()
        if (cleaned.isEmpty()) return null

        val host: String
        val portStr: String?

        if (cleaned.startsWith("[")) {
            val closeIdx = cleaned.indexOf(']')
            if (closeIdx <= 1) return null
            val inner = cleaned.substring(1, closeIdx)
            if (!inner.contains(':') || !IPV6_INNER_REGEX.matches(inner)) return null
            host = "[$inner]"
            val rest = cleaned.substring(closeIdx + 1).trim()
            portStr = when {
                rest.isEmpty() -> null
                rest.startsWith(":") -> rest.substring(1)
                else -> return null
            }
        } else {
            val parts = cleaned.split(":")
            if (parts.size > 2) return null
            host = parts[0].trim()
            if (host.isEmpty()) return null
            val numericOrDotsOnly = host.all { it.isDigit() || it == '.' }
            if (numericOrDotsOnly) {
                if (!isValidIpv4(host)) return null
            } else {
                if (!HOSTNAME_REGEX.matches(host) || !host.any { it.isLetter() } || host.contains("..")) {
                    return null
                }
            }
            portStr = if (parts.size == 2) parts[1].trim() else null
        }

        val port = if (portStr != null) {
            portStr.toIntOrNull()?.takeIf { it in 1..65535 } ?: return null
        } else {
            8080
        }

        return HostEndpoint(
            ip = host,
            port = port,
            hostName = host,
            live = false,
            lastSeenMs = System.currentTimeMillis(),
            pairingPin = extractedPin,
        )
    }
}
