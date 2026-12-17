package com.lanaudiocast.net

import android.os.Build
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
import kotlinx.serialization.json.doubleOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference

/**
 * High-precision WebSocket client for /ws/audio:
 * - Handles 16-byte LE binary PCM frames
 * - Runs rapid 8-ping NTP burst on connect, then 1.5s steady-state sync probes
 * - Pushes optional client_telemetry frames so the Windows desktop UI shows real hardware metrics
 */
class AudioWebSocketClient(
    private val clockSync: NtpClockSync,
    private val onAudioFrame: (DecodedAudioFrame) -> Unit,
    private val onSyncConfig: (Int) -> Unit,
    private val onClockUpdated: (NtpClockSync.State) -> Unit,
    private val onConnected: () -> Unit,
    private val onKicked: (String) -> Unit,
    private val onDisconnected: (String) -> Unit,
) {
    companion object {
        const val CLOSE_CODE_KICKED = 4000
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

    fun fetchHostStatus(host: HostEndpoint): PublicStatusDto? {
        val req = Request.Builder()
            .url("${host.httpBaseUrl}/api/status")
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
                delay(if (burst < 8) 100L else 1_500L)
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
                val deviceName = escapeJson(Build.MODEL ?: "Android Phone")
                val outName = escapeJson(snap.route.name)
                val payload = buildString {
                    append("""{"type":"client_telemetry",""")
                    append(""""client_kind":"android_native",""")
                    append(""""device_name":"$deviceName",""")
                    append(""""output_route":"${snap.route.type.protocolKey}",""")
                    append(""""output_name":"$outName",""")
                    append(""""hw_latency_ms":${"%.1f".format(java.util.Locale.US, snap.hwLatencyMs)},""")
                    append(""""sync_error_ms":${"%.2f".format(java.util.Locale.US, snap.syncErrorMs)},""")
                    append(""""rtt_ms":${"%.1f".format(java.util.Locale.US, snap.rttMs)}}""")
                }
                ws.send(payload)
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
                obj["sync_delay_ms"]?.jsonPrimitive?.intOrNull?.let(onSyncConfig)
                val clkState = clockSync.onPong(t1, t2, t3, t4)
                onClockUpdated(clkState)
            }
            "sync_config" -> {
                obj["sync_delay_ms"]?.jsonPrimitive?.intOrNull?.let(onSyncConfig)
            }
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
        "LanAudioCast-Android/0.2.0 (${Build.MODEL}; Android ${Build.VERSION.RELEASE})"

    private fun escapeJson(raw: String): String =
        raw.replace("\\", "\\\\").replace("\"", "\\\"")
}
