package com.lanaudiocast.net

import android.content.Context
import android.net.wifi.WifiManager
import com.lanaudiocast.model.DiscoveryBeaconDto
import com.lanaudiocast.model.HostEndpoint
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.serialization.json.Json
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.Inet4Address
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.NetworkInterface
import java.net.SocketTimeoutException
import java.util.concurrent.atomic.AtomicReference

/**
 * Physical-phone-safe UDP LAN host discovery:
 * - Acquires WifiManager.MulticastLock while active (Android Wi-Fi drivers otherwise drop UDP broadcasts)
 * - Listens on UDP 48291 for host beacons
 * - Sends active subnet-directed + global broadcast probes for <200ms host discovery
 */
class LanDiscoveryClient(
    private val context: Context,
) {
    companion object {
        const val DISCOVERY_PORT = 48_291
        const val PROBE_MAGIC = "LAN_AUDIO_CAST_DISCOVER"
        private const val HOST_STALE_MS = 6_500L

        private val json = Json { ignoreUnknownKeys = true }

        fun parseBeacon(payload: String, senderIp: String? = null, nowMs: Long = System.currentTimeMillis()): HostEndpoint? {
            val dto = runCatching { json.decodeFromString<DiscoveryBeaconDto>(payload.trim()) }.getOrNull()
                ?: return null
            if (dto.app != "lan-audio-cast") return null
            val dtoIp = dto.ip.trim().takeIf { it.isNotEmpty() && it != "127.0.0.1" }
            val cleanSender = senderIp?.trim()?.takeIf { it.isNotEmpty() && it != "127.0.0.1" && !it.contains(':') }
            val resolvedIp = when {
                dtoIp != null && cleanSender != null -> {
                    val dtoPrefix = dtoIp.substringBeforeLast('.', "")
                    val senderPrefix = cleanSender.substringBeforeLast('.', "")
                    if (dtoPrefix.isNotEmpty() && dtoPrefix == senderPrefix) dtoIp else cleanSender
                }
                dtoIp != null -> dtoIp
                cleanSender != null -> cleanSender
                else -> return null
            }
            val validPort = dto.port.takeIf { it in 1..65535 } ?: return null
            return HostEndpoint(
                ip = resolvedIp,
                port = validPort,
                hostName = dto.hostName.trim().ifEmpty { resolvedIp },
                hostId = dto.hostId.trim().takeIf { it.isNotEmpty() },
                pinRequired = dto.pinRequired,
                live = dto.live,
                sampleRate = dto.sampleRate,
                channels = dto.channels,
                lastSeenMs = nowMs,
                isRecentOnly = false,
            )
        }
    }

    private val _hosts = MutableStateFlow<List<HostEndpoint>>(emptyList())
    val hosts: StateFlow<List<HostEndpoint>> = _hosts.asStateFlow()

    private val _scanning = MutableStateFlow(false)
    val scanning: StateFlow<Boolean> = _scanning.asStateFlow()

    private var listenJob: Job? = null
    private val activeSocketRef = AtomicReference<DatagramSocket?>(null)
    private val discoveredMap = LinkedHashMap<String, HostEndpoint>()

    fun start(scope: CoroutineScope) {
        if (listenJob?.isActive == true) return
        _scanning.value = true

        listenJob = scope.launch(Dispatchers.IO) {
            val wifiManager = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            val multicastLock = wifiManager?.createMulticastLock("LanAudioCastDiscovery")?.apply {
                setReferenceCounted(false)
                runCatching { acquire() }
            }

            var socket: DatagramSocket? = null
            try {
                socket = DatagramSocket(null).apply {
                    reuseAddress = true
                    broadcast = true
                    soTimeout = 350
                    runCatching { bind(InetSocketAddress(DISCOVERY_PORT)) }
                        .onFailure { bind(InetSocketAddress(0)) }
                }
                activeSocketRef.set(socket)

                val probeJob = launch {
                    while (isActive) {
                        sendDiscoveryProbes(socket)
                        delay(1_800)
                    }
                }

                val buf = ByteArray(1024)
                val packet = DatagramPacket(buf, buf.size)
                var lastPruneMs = System.currentTimeMillis()

                while (isActive) {
                    try {
                        socket.receive(packet)
                        val text = String(packet.data, packet.offset, packet.length, Charsets.UTF_8)
                        val senderIp = packet.address?.hostAddress
                        val now = System.currentTimeMillis()
                        val host = parseBeacon(text, senderIp, now)
                        if (host != null) {
                            synchronized(discoveredMap) {
                                discoveredMap[host.addressKey] = host
                                _hosts.value = discoveredMap.values.sortedByDescending { it.live }
                            }
                        }
                    } catch (_: SocketTimeoutException) {
                        // Expected poll timeout for clean cancellation & pruning
                    } catch (_: Throwable) {
                        if (!isActive || socket.isClosed) break
                        delay(200)
                    }

                    val now = System.currentTimeMillis()
                    if (now - lastPruneMs >= 1_500L) {
                        lastPruneMs = now
                        synchronized(discoveredMap) {
                            val removed = discoveredMap.entries.removeIf { now - it.value.lastSeenMs > HOST_STALE_MS }
                            if (removed) {
                                _hosts.value = discoveredMap.values.sortedByDescending { it.live }
                            }
                        }
                    }
                }

                probeJob.cancel()
            } finally {
                activeSocketRef.compareAndSet(socket, null)
                runCatching { socket?.close() }
                runCatching {
                    if (multicastLock?.isHeld == true) multicastLock.release()
                }
                _scanning.value = false
            }
        }
    }

    fun triggerProbe(scope: CoroutineScope) {
        val activeSock = activeSocketRef.get()
        if (activeSock == null || activeSock.isClosed) {
            start(scope)
            return
        }
        scope.launch(Dispatchers.IO) {
            runCatching { sendDiscoveryProbes(activeSock) }
        }
    }

    fun stop() {
        listenJob?.cancel()
        listenJob = null
        runCatching { activeSocketRef.getAndSet(null)?.close() }
        _scanning.value = false
    }

    private fun sendDiscoveryProbes(socket: DatagramSocket) {
        val bytes = PROBE_MAGIC.toByteArray(Charsets.UTF_8)
        val targets = LinkedHashSet<InetAddress>()
        runCatching { targets.add(InetAddress.getByName("255.255.255.255")) }

        runCatching {
            val ifaces = NetworkInterface.getNetworkInterfaces() ?: return@runCatching
            for (iface in ifaces) {
                if (!iface.isUp || iface.isLoopback) continue
                for (ia in iface.interfaceAddresses) {
                    val bcast = ia.broadcast
                    if (bcast is Inet4Address && !bcast.isLoopbackAddress) {
                        targets.add(bcast)
                    }
                }
            }
        }

        for (target in targets) {
            runCatching {
                socket.send(DatagramPacket(bytes, bytes.size, target, DISCOVERY_PORT))
            }
        }
    }
}
