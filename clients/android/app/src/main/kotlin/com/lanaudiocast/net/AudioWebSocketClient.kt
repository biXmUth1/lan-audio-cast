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
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference

sealed class PairResult {
    data class Success(val token: String, val hostId: String, val deviceId: String) : PairResult()
    data class InvalidPin(val message: String) : PairResult()
    data class Blocked(val message: String) : PairResult()
    data class RateLimited(val retryAfterSecs: Int, val message: String) : PairResult()
    data class NetworkError(val message: String) : PairResult()
}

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
 * - Authenticates via X-Listener-Token / X-Device-Id headers and handles PIN / blocked responses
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
    private val onAuthRequired: (String) -> Unit = {},
    private val onBlocked: (String) -> Unit = {},
    private val onDisconnected: (String) -> Unit,
) {
    companion object {
        const val CLOSE_CODE_KICKED = 4000
        const val CLOSE_CODE_PAIRING_RESET = 4001
        private val JSON_MEDIA_TYPE = "application/json; charset=utf-8".toMediaType()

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

    fun fetchHostStatus(
        host: HostEndpoint,
        checkKick: Boolean = false,
        listenerToken: String? = null,
        deviceId: String? = null,
    ): PublicStatusDto? {
        val url = if (checkKick) {
            "${host.httpBaseUrl}/api/status?check_kick=1"
        } else {
            "${host.httpBaseUrl}/api/status"
        }
        val reqBuilder = Request.Builder()
            .url(url)
            .header("Cache-Control", "no-store")
            .header("User-Agent", userAgent())
        if (!listenerToken.isNullOrBlank()) {
            reqBuilder.header("X-Listener-Token", listenerToken)
        }
        if (!deviceId.isNullOrBlank()) {
            reqBuilder.header("X-Device-Id", deviceId)
        }
        return runCatching {
            httpClient.newCall(reqBuilder.build()).execute().use { resp ->
                if (!resp.isSuccessful) return null
                val body = resp.body?.string() ?: return null
                json.decodeFromString<PublicStatusDto>(body)
            }
        }.getOrNull()
    }

    fun pairWithPin(
        host: HostEndpoint,
        pin: String,
        deviceId: String,
        deviceName: String = Build.MODEL ?: "Android Phone",
    ): PairResult {
        val payload = buildJsonObject {
            put("pin", pin.trim())
            put("device_id", deviceId)
            put("device_name", deviceName)
        }.toString()
        val req = Request.Builder()
            .url("${host.httpBaseUrl}/api/pair")
            .header("User-Agent", userAgent())
            .header("X-Device-Id", deviceId)
            .post(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        return runCatching {
            httpClient.newCall(req).execute().use { resp ->
                val rawBody = resp.body?.string().orEmpty()
                val parsed = runCatching { json.parseToJsonElement(rawBody).jsonObject }.getOrNull()
                val errText = parsed?.get("error")?.jsonPrimitive?.content
                when (resp.code) {
                    200 -> {
                        val tok = parsed?.get("token")?.jsonPrimitive?.content
                        val hostId = parsed?.get("host_id")?.jsonPrimitive?.content ?: host.hostId ?: host.addressKey
                        val devId = parsed?.get("device_id")?.jsonPrimitive?.content ?: deviceId
                        if (tok.isNullOrBlank()) {
                            PairResult.NetworkError("Host returned an empty pairing token")
                        } else {
                            PairResult.Success(token = tok, hostId = hostId, deviceId = devId)
                        }
                    }
                    401 -> PairResult.InvalidPin(errText ?: "Incorrect pairing PIN.")
                    403 -> PairResult.Blocked(
                        errText ?: "This device was blocked by the host. Allow it on the desktop app first."
                    )
                    429 -> {
                        val retry = resp.header("Retry-After")?.toIntOrNull()
                            ?: parsed?.get("retry_after_secs")?.jsonPrimitive?.intOrNull
                            ?: 60
                        PairResult.RateLimited(
                            retryAfterSecs = retry,
                            message = errText ?: "Too many incorrect PIN attempts. Wait ${retry}s and try again.",
                        )
                    }
                    else -> PairResult.NetworkError(errText ?: "Pairing failed (HTTP ${resp.code})")
                }
            }
        }.getOrElse { err ->
            PairResult.NetworkError(err.message ?: "Could not reach host to pair")
        }
    }

    fun connect(
        host: HostEndpoint,
        scope: CoroutineScope,
        listenerToken: String? = null,
        deviceId: String? = null,
        telemetryProvider: () -> TelemetrySnapshot,
    ) {
        disconnect()
        clockSync.reset()
        kickedByHost.set(false)

        val reqBuilder = Request.Builder()
            .url(host.wsAudioUrl)
            .header("User-Agent", userAgent())
        if (!listenerToken.isNullOrBlank()) {
            reqBuilder.header("X-Listener-Token", listenerToken)
        }
        if (!deviceId.isNullOrBlank()) {
            reqBuilder.header("X-Device-Id", deviceId)
        }
        val req = reqBuilder.build()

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
                if (code == CLOSE_CODE_PAIRING_RESET || reason == "pairing_reset") {
                    if (kickedByHost.compareAndSet(false, true) && activeSocket.compareAndSet(webSocket, null)) {
                        stopLoops()
                        webSocket.close(1000, null)
                        onAuthRequired("Host forgot all paired devices — enter the new pairing PIN.")
                        return
                    }
                }
                if (code == CLOSE_CODE_KICKED || reason == "kicked_by_host") {
                    if (kickedByHost.compareAndSet(false, true) && activeSocket.compareAndSet(webSocket, null)) {
                        stopLoops()
                        webSocket.close(1000, null)
                        onKicked("Blocked by host — allow this device on the desktop app to reconnect.")
                        return
                    }
                }
                webSocket.close(1000, null)
            }

            override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
                if (code == CLOSE_CODE_PAIRING_RESET || reason == "pairing_reset") {
                    val wasActive = activeSocket.compareAndSet(webSocket, null)
                    if (kickedByHost.compareAndSet(false, true) || wasActive) {
                        stopLoops()
                        if (wasActive) onAuthRequired("Host forgot all paired devices — enter the new pairing PIN.")
                    }
                    return
                }
                if (code == CLOSE_CODE_KICKED || reason == "kicked_by_host" || kickedByHost.get()) {
                    val wasActive = activeSocket.compareAndSet(webSocket, null)
                    if (kickedByHost.compareAndSet(false, true) || wasActive) {
                        stopLoops()
                        if (wasActive) onKicked("Blocked by host — allow this device on the desktop app to reconnect.")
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
                    val code = response?.code
                    if (code == 401) {
                        onAuthRequired("Pairing PIN required.")
                    } else if (code == 403) {
                        onBlocked("Blocked by host — allow this device on the desktop app to reconnect.")
                    } else {
                        onDisconnected(t.message ?: "Connection lost")
                    }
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
                val reason = obj["reason"]?.jsonPrimitive?.content ?: "Blocked by host"
                if (kickedByHost.compareAndSet(false, true)) {
                    val old = activeSocket.getAndSet(null)
                    stopLoops()
                    runCatching { old?.close(1000, "kicked") }
                    onKicked(reason)
                }
            }
            "pairing_reset" -> {
                val reason = obj["reason"]?.jsonPrimitive?.content
                    ?: "Host forgot all paired devices — enter the new pairing PIN."
                if (kickedByHost.compareAndSet(false, true)) {
                    val old = activeSocket.getAndSet(null)
                    stopLoops()
                    runCatching { old?.close(1000, "pairing_reset") }
                    onAuthRequired(reason)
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

    fun userAgent(): String =
        "LanAudioCast-Android/${BuildConfig.VERSION_NAME} (${Build.MODEL}; Android ${Build.VERSION.RELEASE})"
}
