package com.lanaudiocast.net

import android.os.Build
import com.lanaudiocast.BuildConfig
import com.lanaudiocast.audio.ChirpScheduleDto
import com.lanaudiocast.audio.NtpClockSync
import com.lanaudiocast.model.AudioRouteInfo
import com.lanaudiocast.model.DecodedAudioFrame
import com.lanaudiocast.model.HostEndpoint
import com.lanaudiocast.model.PcmFrameParser
import com.lanaudiocast.model.PublicStatusDto
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.doubleOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.put
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference

data class SyncConfigPayload(
    val syncDelayMs: Int,
    val autoSyncDelay: Boolean? = null,
    val udpAudioPort: Int? = null,
    val udpToken: String? = null,
)

/**
 * High-precision WebSocket client for /ws/audio:
 * - Handles 16-byte LE binary PCM frames (fallback when UDP fast-path unavailable)
 * - Runs rapid 12-ping NTP burst on connect, then 1.0s steady-state sync probes
 * - Coordinates UDP :48292 fast-path handoff, Auto Fleet Sync updates, and acoustic chirps
 */
class AudioWebSocketClient(
    private val clockSync: NtpClockSync,
    private val onAudioFrame: (DecodedAudioFrame) -> Unit,
    private val onSyncConfig: (SyncConfigPayload) -> Unit,
    private val onClockUpdated: (NtpClockSync.State) -> Unit,
    private val onChirpSchedule: (ChirpScheduleDto) -> Unit = {},
    private val onChirpBusy: () -> Unit = {},
    private val onConnected: () -> Unit,
    private val onKicked: (String) -> Unit,
    private val onDisconnected: (String) -> Unit,
) {
    companion object {
        const val CLOSE_CODE_KICKED = 4000

        internal fun encodeTelemetryJson(deviceName: String, snap: TelemetrySnapshot): String {
            return buildJsonObject {
                put("type", "client_telemetry")
                put("client_kind", "android_native")
                put("device_name", deviceName)
                put("output_route", snap.route.type.protocolKey)
                put("output_name", snap.route.name)
                put("hw_latency_ms", if (snap.hwLatencyMs.isFinite()) (snap.hwLatencyMs * 10.0).toInt() / 10.0 else 0.0)
                put("sync_error_ms", if (snap.syncErrorMs.isFinite()) (snap.syncErrorMs * 100.0).toInt() / 100.0 else 0.0)
                put("rtt_ms", if (snap.rttMs.isFinite()) (snap.rttMs * 10.0).toInt() / 10.0 else 0.0)
            }.toString()
        }
    }

    private val json = Json { ignoreUnknownKeys = true }
    private val httpClient = OkHttpClient.Builder()
        .connectTimeout(4, TimeUnit.SECONDS)
        .readTimeout(0, TimeUnit.MILLISECONDS) // WebSocket stays open indefinitely
        .pingInterval(15, TimeUnit.SECONDS)
        .build()

    private val activeSocket = AtomicReference<WebSocket?>(null)
    private val kickedByHost = AtomicBoolean(false)
    private var pingJob: Job? = null
    private var telemetryJob: Job? = null

    fun fetchHostStatus(host: HostEndpoint, checkKick: Boolean = false): PublicStatusDto? {
        val url = if (checkKick) {
            "${host.httpBaseUrl}/api/status?check_kick=1"
        } else {
            "${host.httpBaseUrl}/api/status"
        }
        val req = Request.Builder()
            .url(url)
            .header("Cache-Control", "no-store")
            .header("User-Agent", userAgent())
            .build()
        return runCatching {
            httpClient.newCall(req).execute().use { resp ->
                if (!resp.isSuccessful) return null
                val body = resp.body?.string() ?: return null
                json.decodeFromString<PublicStatusDto>(body)
            }
        }.getOrNull()
    }

    fun connect(
        host: HostEndpoint,
        scope: CoroutineScope,
        telemetryProvider: () -> TelemetrySnapshot,
    ) {
        disconnect()
        clockSync.reset()
        kickedByHost.set(false)

        val req = Request.Builder()
            .url(host.wsAudioUrl)
            .header("User-Agent", userAgent())
            .build()

        val ws = httpClient.newWebSocket(req, object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) {
                if (activeSocket.get() !== webSocket) return
                onConnected()
                startPingLoop(webSocket, scope)
                startTelemetryLoop(webSocket, scope, telemetryProvider)
            }

            override fun onMessage(webSocket: WebSocket, text: String) {
                if (activeSocket.get() !== webSocket) return
                handleTextMessage(text)
            }

            override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
                if (activeSocket.get() !== webSocket) return
                val frame = PcmFrameParser.parseBinaryFrame(bytes.toByteArray()) ?: return
                onAudioFrame(frame)
            }

            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                if (code == CLOSE_CODE_KICKED || reason == "kicked_by_host") {
                    if (kickedByHost.compareAndSet(false, true) && activeSocket.compareAndSet(webSocket, null)) {
                        stopLoops()
                        webSocket.close(1000, null)
                        onKicked("Disconnected by host")
                        return
                    }
                }
                webSocket.close(1000, null)
            }

            override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
                if (code == CLOSE_CODE_KICKED || reason == "kicked_by_host" || kickedByHost.get()) {
                    val wasActive = activeSocket.compareAndSet(webSocket, null)
                    if (kickedByHost.compareAndSet(false, true) || wasActive) {
                        stopLoops()
                        if (wasActive) onKicked("Disconnected by host")
                    }
                    return
                }
                if (activeSocket.compareAndSet(webSocket, null)) {
                    stopLoops()
                    onDisconnected(reason.ifBlank { "Stream closed" })
                }
            }

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                if (kickedByHost.get()) {
                    activeSocket.compareAndSet(webSocket, null)
                    stopLoops()
                    return
                }
                if (activeSocket.compareAndSet(webSocket, null)) {
                    stopLoops()
                    onDisconnected(t.message ?: "Connection lost")
                }
            }
        })
        activeSocket.set(ws)
    }

    fun sendImmediateSyncPing() {
        val ws = activeSocket.get() ?: return
        val t1 = monotonicNowMs()
        ws.send("""{"type":"sync_ping","t1":$t1}""")
    }

    fun sendUdpFallback() {
        activeSocket.get()?.send("""{"type":"udp_fallback"}""")
    }

    fun sendRequestAcousticChirp(): Boolean {
        return activeSocket.get()?.send("""{"type":"request_acoustic_chirp"}""") == true
    }

    fun disconnect() {
        stopLoops()
        val old = activeSocket.getAndSet(null)
        runCatching { old?.close(1000, "User stopped") }
    }

    private fun stopLoops() {
        pingJob?.cancel()
        pingJob = null
        telemetryJob?.cancel()
        telemetryJob = null
    }

    private fun startPingLoop(ws: WebSocket, scope: CoroutineScope) {
        pingJob?.cancel()
        pingJob = scope.launch(Dispatchers.IO) {
            var burst = 0
            while (isActive && activeSocket.get() === ws) {
                val t1 = monotonicNowMs()
                ws.send("""{"type":"sync_ping","t1":$t1}""")
                burst++
                delay(if (burst < 12) 60L else 1_000L)
            }
        }
    }

    private fun startTelemetryLoop(
        ws: WebSocket,
        scope: CoroutineScope,
        provider: () -> TelemetrySnapshot,
    ) {
        telemetryJob?.cancel()
        telemetryJob = scope.launch(Dispatchers.IO) {
            delay(500L)
            while (isActive && activeSocket.get() === ws) {
                val snap = provider()
                val deviceName = Build.MODEL ?: "Android Phone"
                ws.send(encodeTelemetryJson(deviceName, snap))
                delay(1_000L)
            }
        }
    }

    private fun handleTextMessage(text: String) {
        val obj = runCatching { json.parseToJsonElement(text).jsonObject }.getOrNull() ?: return
        when (obj["type"]?.jsonPrimitive?.content) {
            "sync_pong" -> {
                val t4 = monotonicNowMs()
                val t1 = obj["t1"]?.jsonPrimitive?.doubleOrNull ?: return
                val t2 = obj["t2"]?.jsonPrimitive?.doubleOrNull ?: return
                val t3 = obj["t3"]?.jsonPrimitive?.doubleOrNull ?: return
                obj["sync_delay_ms"]?.jsonPrimitive?.intOrNull?.let { delayMs ->
                    onSyncConfig(SyncConfigPayload(syncDelayMs = delayMs))
                }
                val clkState = clockSync.onPong(t1, t2, t3, t4)
                onClockUpdated(clkState)
            }
            "sync_config" -> {
                val delayMs = obj["sync_delay_ms"]?.jsonPrimitive?.intOrNull ?: return
                val autoSync = obj["auto_sync_delay"]?.jsonPrimitive?.booleanOrNull ?: true
                val udpPort = obj["udp_audio_port"]?.jsonPrimitive?.intOrNull
                val udpToken = obj["udp_token"]?.jsonPrimitive?.content
                onSyncConfig(
                    SyncConfigPayload(
                        syncDelayMs = delayMs,
                        autoSyncDelay = autoSync,
                        udpAudioPort = udpPort,
                        udpToken = udpToken,
                    )
                )
            }
            "acoustic_chirp_schedule" -> {
                val reqId = obj["request_id"]?.jsonPrimitive?.longOrNull ?: 0L
                val tsList = obj["chirp_ts_us"]?.jsonArray?.mapNotNull { it.jsonPrimitive.longOrNull }.orEmpty()
                if (tsList.isNotEmpty()) {
                    onChirpSchedule(
                        ChirpScheduleDto(
                            requestId = reqId,
                            chirpTsUs = tsList,
                            sampleRate = obj["sample_rate"]?.jsonPrimitive?.intOrNull ?: 48_000,
                            durationMs = obj["duration_ms"]?.jsonPrimitive?.intOrNull ?: 18,
                            f0Hz = obj["f0_hz"]?.jsonPrimitive?.intOrNull ?: 1800,
                            f1Hz = obj["f1_hz"]?.jsonPrimitive?.intOrNull ?: 6200,
                        )
                    )
                }
            }
            "acoustic_chirp_busy" -> onChirpBusy()
            "kicked" -> {
                val reason = obj["reason"]?.jsonPrimitive?.content ?: "Disconnected by host"
                if (kickedByHost.compareAndSet(false, true)) {
                    val old = activeSocket.getAndSet(null)
                    stopLoops()
                    runCatching { old?.close(1000, "kicked") }
                    onKicked(reason)
                }
            }
        }
    }

    data class TelemetrySnapshot(
        val route: AudioRouteInfo,
        val hwLatencyMs: Float,
        val syncErrorMs: Float,
        val rttMs: Float,
    )

    private fun monotonicNowMs(): Double = System.nanoTime() / 1_000_000.0

    private fun userAgent(): String =
        "LanAudioCast-Android/${BuildConfig.VERSION_NAME} (${Build.MODEL}; Android ${Build.VERSION.RELEASE})"
}
