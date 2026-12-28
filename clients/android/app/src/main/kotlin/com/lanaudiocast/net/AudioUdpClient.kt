package com.lanaudiocast.net

import com.lanaudiocast.model.DecodedAudioFrame
import com.lanaudiocast.model.PcmFrameParser
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.PortUnreachableException
import java.net.SocketTimeoutException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * Optional UDP fast-path audio receiver on port 48292:
 * - Eliminates Wi-Fi TCP Head-of-Line blocking stalls via 5ms (976B) MTU-safe datagrams
 * - Probes with 12-byte LACU+<token> heartbeats and awaits LACA ACK or audio within 650ms
 * - Automatically hands back cleanly to WebSocket binary frames if UDP is firewalled or stalls
 */
class AudioUdpClient(
    private val onAudioFrame: (DecodedAudioFrame) -> Unit,
    private val onUdpActive: (Boolean) -> Unit,
    private val onFallbackToWs: () -> Unit,
) {
    companion object {
        private val HEARTBEAT_MAGIC = byteArrayOf('L'.code.toByte(), 'A'.code.toByte(), 'C'.code.toByte(), 'U'.code.toByte())
        private val ACK_MAGIC = byteArrayOf('L'.code.toByte(), 'A'.code.toByte(), 'C'.code.toByte(), 'A'.code.toByte())

        fun buildHeartbeatPacket(tokenHex: String): ByteArray? {
            val clean = tokenHex.trim()
            if (clean.isEmpty()) return null
            val token = runCatching { java.lang.Long.parseUnsignedLong(clean, 16) }.getOrNull() ?: return null
            return ByteBuffer.allocate(12).order(ByteOrder.LITTLE_ENDIAN).apply {
                put(HEARTBEAT_MAGIC)
                putLong(token)
            }.array()
        }
    }

    private var job: Job? = null
    private var socketRef: DatagramSocket? = null
    private val udpHealthy = AtomicBoolean(false)
    private val lastAudioRxMs = AtomicLong(0L)

    fun isHealthy(): Boolean = udpHealthy.get()

    fun start(hostIp: String, udpPort: Int, tokenHex: String, scope: CoroutineScope) {
        stop()
        val hbBytes = buildHeartbeatPacket(tokenHex) ?: return
        udpHealthy.set(false)
        lastAudioRxMs.set(0L)

        job = scope.launch(Dispatchers.IO) {
            val hostAddr = runCatching { InetAddress.getByName(hostIp) }.getOrNull() ?: run {
                onFallbackToWs()
                return@launch
            }
            var socket: DatagramSocket? = null
            try {
                socket = DatagramSocket().apply {
                    soTimeout = 250
                    receiveBufferSize = 128 * 1024
                    connect(hostAddr, udpPort)
                }
                socketRef = socket

                val startedAtMs = System.currentTimeMillis()
                var fellBack = false

                val hbJob = launch {
                    while (isActive) {
                        runCatching {
                            socket.send(DatagramPacket(hbBytes, hbBytes.size, hostAddr, udpPort))
                        }
                        delay(if (udpHealthy.get()) 1_500L else 120L)
                    }
                }

                val buf = ByteArray(1536)
                val pkt = DatagramPacket(buf, buf.size)
                while (isActive && !fellBack) {
                    try {
                        socket.receive(pkt)
                        if (pkt.address != null && pkt.address != hostAddr) {
                            continue
                        }
                        val len = pkt.length
                        if (len >= 12 && buf[0] == ACK_MAGIC[0] && buf[1] == ACK_MAGIC[1] &&
                            buf[2] == ACK_MAGIC[2] && buf[3] == ACK_MAGIC[3]
                        ) {
                            if (udpHealthy.compareAndSet(false, true)) {
                                lastAudioRxMs.set(System.currentTimeMillis())
                                onUdpActive(true)
                            }
                            continue
                        }
                        val copy = buf.copyOfRange(pkt.offset, pkt.offset + len)
                        val frame = PcmFrameParser.parseBinaryFrame(copy)
                        if (frame != null) {
                            if (udpHealthy.compareAndSet(false, true)) {
                                onUdpActive(true)
                            }
                            lastAudioRxMs.set(System.currentTimeMillis())
                            onAudioFrame(frame)
                        }
                    } catch (_: PortUnreachableException) {
                        fellBack = true
                    } catch (_: SocketTimeoutException) {
                        val now = System.currentTimeMillis()
                        val everGotUdp = udpHealthy.get()
                        val lastAudio = lastAudioRxMs.get()
                        if (!everGotUdp && now - startedAtMs > 650L) {
                            fellBack = true
                        } else if (everGotUdp && lastAudio > 0L && now - lastAudio > 700L) {
                            fellBack = true
                        }
                    }
                }

                hbJob.cancel()
                if (fellBack) {
                    udpHealthy.set(false)
                    onUdpActive(false)
                    onFallbackToWs()
                }
            } catch (_: Throwable) {
                udpHealthy.set(false)
                onUdpActive(false)
            } finally {
                runCatching { socket?.close() }
                if (socketRef === socket) socketRef = null
            }
        }
    }

    fun stop() {
        udpHealthy.set(false)
        job?.cancel()
        job = null
        runCatching { socketRef?.close() }
        socketRef = null
        onUdpActive(false)
    }
}
