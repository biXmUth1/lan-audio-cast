package com.lanaudiocast.audio

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.MediaPlayer
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.support.v4.media.MediaMetadataCompat
import android.support.v4.media.session.MediaSessionCompat
import android.support.v4.media.session.PlaybackStateCompat
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import androidx.core.net.toUri
import com.lanaudiocast.MainActivity
import com.lanaudiocast.R
import com.lanaudiocast.data.SecureTokenStore
import com.lanaudiocast.model.AudioRouteInfo
import com.lanaudiocast.model.HostEndpoint
import com.lanaudiocast.model.PlaybackPhase
import com.lanaudiocast.model.StreamMode
import com.lanaudiocast.model.SyncTelemetry
import com.lanaudiocast.net.AudioUdpClient
import com.lanaudiocast.net.AudioWebSocketClient
import com.lanaudiocast.net.PairResult
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.min
import kotlin.math.pow

data class CastSessionState(
    val host: HostEndpoint? = null,
    val phase: PlaybackPhase = PlaybackPhase.IDLE,
    val statusMessage: String = "Tap listen to lock onto laptop audio",
    val mode: StreamMode = StreamMode.SYNCED_NATIVE,
    val volume: Float = 1.0f,
    val muted: Boolean = false,
    val manualOffsetMs: Int = 0,
    val autoHwComp: Boolean = true,
    val autoReconnect: Boolean = true,
    val route: AudioRouteInfo = AudioRouteInfo(),
    val telemetry: SyncTelemetry = SyncTelemetry(),
    val pinPromptRequired: Boolean = false,
    val pinErrorMessage: String? = null,
    val pairingInProgress: Boolean = false,
    val blockedByHost: Boolean = false,
)

/**
 * Process-scoped reactive hub shared between MainActivity / Compose UI and AudioCastService.
 */
object AudioCastController {
    private val _state = MutableStateFlow(CastSessionState())
    val state: StateFlow<CastSessionState> = _state.asStateFlow()

    internal var activeService: AudioCastService? = null

    fun selectHost(host: HostEndpoint) {
        val current = _state.value
        val changed = current.host?.addressKey != host.addressKey
        if (changed && current.phase != PlaybackPhase.IDLE) {
            activeService?.stopPlaybackInternal()
        }
        _state.update {
            it.copy(
                host = host,
                phase = if (changed) PlaybackPhase.IDLE else it.phase,
                statusMessage = if (host.live) "Host is live — tap listen to sync" else "Ready to connect",
                pinPromptRequired = false,
                pinErrorMessage = null,
                pairingInProgress = false,
                blockedByHost = false,
            )
        }
    }

    fun startPlayback(context: Context, host: HostEndpoint, keepPinPromptOpen: Boolean = false) {
        _state.update {
            it.copy(
                host = host.copy(pairingPin = null),
                phase = PlaybackPhase.CONNECTING,
                statusMessage = "Connecting to ${host.hostName}…",
                pinPromptRequired = keepPinPromptOpen,
                pinErrorMessage = null,
                pairingInProgress = !host.pairingPin.isNullOrBlank(),
                blockedByHost = false,
            )
        }
        val intent = Intent(context.applicationContext, AudioCastService::class.java).apply {
            action = AudioCastService.ACTION_START
            putExtra(AudioCastService.EXTRA_IP, host.ip)
            putExtra(AudioCastService.EXTRA_PORT, host.port)
            putExtra(AudioCastService.EXTRA_NAME, host.hostName)
            host.hostId?.let { putExtra(AudioCastService.EXTRA_HOST_ID, it) }
            host.pairingPin?.let { putExtra(AudioCastService.EXTRA_PAIRING_PIN, it) }
        }
        runCatching {
            ContextCompat.startForegroundService(context.applicationContext, intent)
        }.onFailure { err ->
            _state.update {
                it.copy(
                    phase = PlaybackPhase.ERROR,
                    pairingInProgress = false,
                    statusMessage = "Open LAN Audio Cast to start playback (${err.javaClass.simpleName})",
                )
            }
        }
    }

    fun submitPairingPin(context: Context, pin: String) {
        val cleanPin = pin.filter { it.isDigit() }.take(6)
        if (cleanPin.length != 6) {
            _state.update { it.copy(pinErrorMessage = "Enter all 6 digits from the desktop app.") }
            return
        }
        val host = _state.value.host ?: return
        startPlayback(context, host.copy(pairingPin = cleanPin), keepPinPromptOpen = true)
    }

    fun dismissPinPrompt(context: Context) {
        stopPlayback(context)
        _state.update {
            it.copy(
                pinPromptRequired = false,
                pinErrorMessage = null,
                pairingInProgress = false,
                statusMessage = "Pairing cancelled — tap listen when ready",
            )
        }
    }

    fun stopPlayback(context: Context) {
        activeService?.stopPlaybackInternal()
        val intent = Intent(context, AudioCastService::class.java).apply {
            action = AudioCastService.ACTION_STOP
        }
        runCatching { context.stopService(intent) }
        _state.update {
            it.copy(
                phase = PlaybackPhase.IDLE,
                statusMessage = "Stopped — tap listen to resume sync",
                pinPromptRequired = false,
                pinErrorMessage = null,
                pairingInProgress = false,
                telemetry = it.telemetry.copy(
                    clockLocked = false,
                    lockSamples = 0,
                    syncErrorMs = null,
                    audioRms = 0f,
                ),
            )
        }
    }

    fun setVolume(volume: Float) {
        val clamped = volume.coerceIn(0f, 1f)
        _state.update { it.copy(volume = clamped, muted = if (clamped > 0f) false else it.muted) }
        activeService?.applyGain()
    }

    fun toggleMute() {
        _state.update { it.copy(muted = !it.muted) }
        activeService?.applyGain()
    }

    fun setManualOffsetMs(offsetMs: Int) {
        val clamped = offsetMs.coerceIn(-250, 250)
        _state.update { it.copy(manualOffsetMs = clamped) }
        activeService?.applyManualOffset(clamped)
    }

    fun setAutoHwComp(enabled: Boolean) {
        _state.update { it.copy(autoHwComp = enabled) }
        activeService?.applyAutoHwComp(enabled)
    }

    fun setAutoReconnect(enabled: Boolean) {
        _state.update { it.copy(autoReconnect = enabled) }
    }

    fun startAcousticCalibration(onCalibrated: (Int) -> Unit) {
        val svc = activeService
        if (svc == null) {
            _state.update {
                it.copy(telemetry = it.telemetry.copy(calibrationStatus = "Connect to a live host first"))
            }
            return
        }
        svc.startAcousticCalibration(onCalibrated)
    }

    fun clearCalibrationMessage() {
        _state.update { it.copy(telemetry = it.telemetry.copy(calibrationStatus = null)) }
    }

    fun setCalibrationStatusMessage(message: String) {
        _state.update {
            it.copy(
                telemetry = it.telemetry.copy(
                    calibrating = false,
                    calibrationStatus = message,
                )
            )
        }
    }

    fun setStreamMode(context: Context, mode: StreamMode) {
        val prev = _state.value
        if (prev.mode == mode) return
        _state.update { it.copy(mode = mode) }
        if (prev.phase != PlaybackPhase.IDLE && prev.host != null) {
            startPlayback(context, prev.host)
        }
    }

    internal fun updateState(transform: (CastSessionState) -> CastSessionState) {
        _state.update(transform)
    }
}

/**
 * Foreground MediaPlayback Service that keeps low-latency synced audio streaming cleanly
 * with the phone screen off via PARTIAL_WAKE_LOCK, WIFI_MODE_FULL_LOW_LATENCY, and MediaSession.
 */
class AudioCastService : Service() {
    companion object {
        const val ACTION_START = "com.lanaudiocast.action.START"
        const val ACTION_STOP = "com.lanaudiocast.action.STOP"
        const val EXTRA_IP = "extra_ip"
        const val EXTRA_PORT = "extra_port"
        const val EXTRA_NAME = "extra_name"
        const val EXTRA_HOST_ID = "extra_host_id"
        const val EXTRA_PAIRING_PIN = "extra_pairing_pin"
        private const val CHANNEL_ID = "lan_audio_cast_playback"
        private const val NOTIFICATION_ID = 4829
        private const val WAKE_LOCK_LEASE_MS = 4 * 60 * 60 * 1000L
        private const val WAKE_LOCK_RENEW_INTERVAL_MS = 60 * 60 * 1000L

        internal fun computeReconnectDelayMs(attempt: Int): Long {
            val safeAttempt = attempt.coerceIn(0, 12)
            return min(5_000L, (1_000.0 * 1.6.pow(safeAttempt.toDouble())).toLong())
        }
    }

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val clockSync = NtpClockSync()
    private val ringBuffer = RingPcmBuffer(48_000)

    private var audioPlayer: LowLatencyAudioPlayer? = null
    private var wsClient: AudioWebSocketClient? = null
    private var udpClient: AudioUdpClient? = null
    private var mp3Player: MediaPlayer? = null
    private var routeMonitor: HardwareRouteMonitor? = null
    private var mediaSession: MediaSessionCompat? = null

    private var wakeLock: PowerManager.WakeLock? = null
    private var lastWakeLockRenewMs = 0L
    private var wifiLock: WifiManager.WifiLock? = null
    private var audioFocusRequest: AudioFocusRequest? = null
    private var focusPaused = false
    private var focusDucked = false
    private val audioFocusListener = AudioManager.OnAudioFocusChangeListener { focusChange ->
        when (focusChange) {
            AudioManager.AUDIOFOCUS_LOSS -> {
                focusPaused = false
                focusDucked = false
                if (wantsPlayback) {
                    AudioCastController.stopPlayback(this@AudioCastService)
                    AudioCastController.updateState {
                        it.copy(statusMessage = "Paused — another app took audio focus")
                    }
                }
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                focusPaused = true
                focusDucked = false
                applyGain()
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                focusPaused = false
                focusDucked = true
                applyGain()
            }
            AudioManager.AUDIOFOCUS_GAIN -> {
                val wasPaused = focusPaused
                focusPaused = false
                focusDucked = false
                applyGain()
                if (wasPaused && wantsPlayback) {
                    ringBuffer.requestResync()
                    wsClient?.sendImmediateSyncPing()
                    runCatching {
                        if (mp3Player != null && mp3Player?.isPlaying == false) {
                            mp3Player?.start()
                        }
                    }
                }
            }
        }
    }
    private var reconnectJob: Job? = null
    private var connectJob: Job? = null
    private var watchdogJob: Job? = null
    private var calibrationJob: Job? = null
    private var pendingChirpDeferred: CompletableDeferred<ChirpScheduleDto>? = null
    private val lastPcmFrameMs = AtomicLong(0L)
    private var reconnectAttempt = 0
    private var wantsPlayback = false
    private var activeHost: HostEndpoint? = null
    private val calibrator = AcousticCalibrator()
    private lateinit var tokenStore: SecureTokenStore

    override fun onCreate() {
        super.onCreate()
        AudioCastController.activeService = this
        tokenStore = SecureTokenStore(applicationContext)
        ensureNotificationChannel()
        setupMediaSession()

        routeMonitor = HardwareRouteMonitor(this) { route ->
            AudioCastController.updateState { it.copy(route = route) }
            audioPlayer?.updateRoute(route)
            wsClient?.sendImmediateSyncPing()
        }.also { monitor ->
            monitor.start()
            AudioCastController.updateState { it.copy(route = monitor.route.value) }
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                stopPlaybackInternal()
                stopSelf()
                return START_NOT_STICKY
            }
            ACTION_START -> {
                val ip = intent.getStringExtra(EXTRA_IP)?.trim()
                if (ip.isNullOrEmpty()) {
                    startForegroundSafe(buildNotification("Stopping…"))
                    stopForeground(STOP_FOREGROUND_REMOVE)
                    stopSelf()
                    return START_NOT_STICKY
                }
                val port = intent.getIntExtra(EXTRA_PORT, 8080)
                val name = intent.getStringExtra(EXTRA_NAME)?.takeIf { it.isNotBlank() } ?: ip
                val hostId = intent.getStringExtra(EXTRA_HOST_ID)?.takeIf { it.isNotBlank() }
                val pairingPin = intent.getStringExtra(EXTRA_PAIRING_PIN)?.takeIf { it.isNotBlank() }
                val host = HostEndpoint(
                    ip = ip,
                    port = port,
                    hostName = name,
                    hostId = hostId,
                    live = true,
                )
                if (!startForegroundSafe(buildNotification("Connecting to $name…"))) {
                    stopSelf()
                    return START_NOT_STICKY
                }
                startPlaybackInternal(host, isRetry = false, scannedPin = pairingPin)
            }
            else -> {
                if (!wantsPlayback) {
                    stopSelf()
                }
            }
        }
        return START_NOT_STICKY
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onTaskRemoved(rootIntent: Intent?) {
        // If not actively live (e.g. stuck reconnecting or idle), tear down cleanly so reopening starts fresh
        val phase = AudioCastController.state.value.phase
        if (phase != PlaybackPhase.LIVE) {
            stopPlaybackInternal()
            stopSelf()
        }
        super.onTaskRemoved(rootIntent)
    }

    override fun onDestroy() {
        stopPlaybackInternal()
        routeMonitor?.stop()
        mediaSession?.release()
        scope.cancel()
        if (AudioCastController.activeService === this) {
            AudioCastController.activeService = null
        }
        super.onDestroy()
    }

    private fun startPlaybackInternal(
        host: HostEndpoint,
        isRetry: Boolean = false,
        scannedPin: String? = null,
    ) {
        stopTransportsOnly()
        activeHost = host
        wantsPlayback = true
        if (!isRetry) {
            reconnectAttempt = 0
        }
        acquireLocks()
        requestAudioFocus()

        connectJob = scope.launch {
            val probeClient = ensureWsClient()
            val deviceId = tokenStore.getOrCreateDeviceId()
            var resolvedHostId = host.hostId?.takeIf { it.isNotBlank() }
            var storedToken = resolvedHostId?.let { tokenStore.getToken(it) }

            var status = withContext(Dispatchers.IO) {
                probeClient.fetchHostStatus(
                    host = host,
                    checkKick = isRetry,
                    listenerToken = storedToken,
                    deviceId = deviceId,
                )
            }
            if (!wantsPlayback) return@launch

            if (status == null) {
                scheduleReconnect("Cannot reach ${host.hostName}")
                return@launch
            }

            resolvedHostId = status.hostId.ifBlank { resolvedHostId ?: host.addressKey }
            val resolvedHost = host.copy(
                hostId = resolvedHostId,
                pinRequired = status.pinRequired,
                pairingPin = null,
            )
            activeHost = resolvedHost
            AudioCastController.updateState { it.copy(host = resolvedHost) }

            if (status.blocked || status.kicked) {
                tokenStore.removeToken(resolvedHostId)
                handleBlockedByHost("Blocked by host — allow this device on the desktop app")
                return@launch
            }

            // If hostId wasn't known before /api/status (e.g. manual IP or host IP changed), check Keystore now.
            if (storedToken == null) {
                storedToken = tokenStore.getToken(resolvedHostId)
                if (storedToken != null && status.pinRequired && !status.paired) {
                    val rechecked = withContext(Dispatchers.IO) {
                        probeClient.fetchHostStatus(
                            host = resolvedHost,
                            checkKick = false,
                            listenerToken = storedToken,
                            deviceId = deviceId,
                        )
                    }
                    if (!wantsPlayback) return@launch
                    if (rechecked != null) {
                        status = rechecked
                        if (rechecked.blocked || rechecked.kicked) {
                            tokenStore.removeToken(resolvedHostId)
                            handleBlockedByHost("Blocked by host — allow this device on the desktop app")
                            return@launch
                        }
                    }
                }
            }

            if (status.pinRequired && !status.paired) {
                if (!scannedPin.isNullOrBlank()) {
                    AudioCastController.updateState {
                        it.copy(
                            pairingInProgress = true,
                            pinErrorMessage = null,
                            statusMessage = "Pairing with ${resolvedHost.hostName}…",
                        )
                    }
                    val pairRes = withContext(Dispatchers.IO) {
                        probeClient.pairWithPin(
                            host = resolvedHost,
                            pin = scannedPin,
                            deviceId = deviceId,
                            deviceName = Build.MODEL ?: "Android Phone",
                        )
                    }
                    if (!wantsPlayback) return@launch
                    when (pairRes) {
                        is PairResult.Success -> {
                            tokenStore.saveToken(pairRes.hostId, pairRes.token)
                            storedToken = pairRes.token
                            resolvedHostId = pairRes.hostId
                            activeHost = resolvedHost.copy(hostId = pairRes.hostId)
                            AudioCastController.updateState {
                                it.copy(
                                    host = activeHost,
                                    pinPromptRequired = false,
                                    pinErrorMessage = null,
                                    pairingInProgress = false,
                                    blockedByHost = false,
                                )
                            }
                        }
                        is PairResult.Blocked -> {
                            tokenStore.removeToken(resolvedHostId)
                            handleBlockedByHost(pairRes.message)
                            return@launch
                        }
                        is PairResult.InvalidPin -> {
                            promptForPin(pairRes.message)
                            return@launch
                        }
                        is PairResult.RateLimited -> {
                            promptForPin(pairRes.message)
                            return@launch
                        }
                        is PairResult.NetworkError -> {
                            promptForPin(pairRes.message)
                            return@launch
                        }
                    }
                } else {
                    if (storedToken != null) {
                        tokenStore.removeToken(resolvedHostId)
                    }
                    promptForPin(null)
                    return@launch
                }
            }

            AudioCastController.updateState {
                it.copy(
                    pinPromptRequired = false,
                    pinErrorMessage = null,
                    pairingInProgress = false,
                    telemetry = it.telemetry.copy(
                        syncDelayMs = status.syncDelayMs,
                        autoSyncDelay = status.autoSyncDelay,
                        mp3Available = status.mp3Available,
                    ),
                )
            }

            if (!status.live) {
                scheduleReconnect("${resolvedHost.hostName} is idle")
                return@launch
            }

            val currentMode = AudioCastController.state.value.mode
            if (currentMode == StreamMode.MP3_FALLBACK && status.mp3Available) {
                startMp3Transport(resolvedHost, listenerToken = storedToken, deviceId = deviceId)
            } else {
                startSyncedNativeTransport(
                    host = resolvedHost,
                    syncDelayMs = status.syncDelayMs,
                    listenerToken = storedToken,
                    deviceId = deviceId,
                )
            }
        }
    }

    private fun startSyncedNativeTransport(
        host: HostEndpoint,
        syncDelayMs: Int,
        listenerToken: String?,
        deviceId: String,
    ) {
        ringBuffer.reset()
        clockSync.reset()

        val snap = AudioCastController.state.value
        val player = LowLatencyAudioPlayer(
            sampleRate = 48_000,
            clockSync = clockSync,
            ringBuffer = ringBuffer,
        ) { stats ->
            AudioCastController.updateState { st ->
                val phase = when {
                    !wantsPlayback -> PlaybackPhase.IDLE
                    !st.telemetry.clockLocked -> PlaybackPhase.LOCKING_CLOCK
                    !stats.synced -> PlaybackPhase.BUFFERING
                    else -> PlaybackPhase.LIVE
                }
                val msg = when {
                    phase == PlaybackPhase.LIVE && stats.clampedToMinLatency ->
                        "Min-latency mode (raise PC Sync Buffer for 0ms lock)"
                    phase == PlaybackPhase.LIVE -> "Locked to ${host.hostName}"
                    phase == PlaybackPhase.BUFFERING -> "Filling sync buffer…"
                    phase == PlaybackPhase.LOCKING_CLOCK -> "Locking clock (${st.telemetry.lockSamples.coerceAtMost(12)}/12)…"
                    else -> st.statusMessage
                }
                st.copy(
                    phase = phase,
                    statusMessage = msg,
                    telemetry = st.telemetry.copy(
                        hwLatencyMs = stats.hwLatencyMs,
                        hwTimestampActive = stats.hwTimestampActive,
                        clampedToMinLatency = stats.clampedToMinLatency,
                        syncErrorMs = stats.syncErrorMs,
                        pllRate = stats.pllRate,
                        underruns = stats.underruns,
                        audioRms = stats.audioRms,
                    ),
                )
            }
        }

        player.setSyncDelayMs(syncDelayMs)
        player.setManualOffsetMs(snap.manualOffsetMs)
        player.setAutoHardwareCompensation(snap.autoHwComp)
        player.setGain(effectiveGain())
        player.updateRoute(snap.route)
        player.start()
        audioPlayer = player

        AudioCastController.updateState {
            it.copy(
                phase = PlaybackPhase.LOCKING_CLOCK,
                statusMessage = "Locking clock to ${host.hostName}…",
            )
        }
        updateNotification("Syncing with ${host.hostName}…")
        updateMediaSessionState(isPlaying = true, hostName = host.hostName)

        ensureWsClient().connect(
            host = host,
            scope = scope,
            listenerToken = listenerToken,
            deviceId = deviceId,
        ) {
            val st = AudioCastController.state.value
            AudioWebSocketClient.TelemetrySnapshot(
                route = st.route,
                hwLatencyMs = st.telemetry.hwLatencyMs,
                syncErrorMs = st.telemetry.syncErrorMs ?: 0f,
                rttMs = st.telemetry.minRttMs?.toFloat() ?: 0f,
            )
        }

        // PCM & render flow watchdog: recover automatically if network stream or AudioTrack HAL stalls >4s
        lastPcmFrameMs.set(System.currentTimeMillis())
        watchdogJob?.cancel()
        watchdogJob = scope.launch {
            while (isActive && wantsPlayback) {
                delay(1_500L)
                val now = System.currentTimeMillis()
                renewWakeLockIfNeeded(now)
                val silentFor = now - lastPcmFrameMs.get()
                val curPlayer = audioPlayer
                val renderStalled = curPlayer != null &&
                    (!curPlayer.isAlive() || (now - curPlayer.lastHeartbeatMs() > 4_000L))
                if (silentFor > 4_000L && wantsPlayback) {
                    scheduleReconnect("Audio stream stalled")
                    break
                } else if (renderStalled && wantsPlayback) {
                    scheduleReconnect("Audio output reset — recovering")
                    break
                }
            }
        }
    }

    private fun startMp3Transport(
        host: HostEndpoint,
        listenerToken: String?,
        deviceId: String,
    ) {
        AudioCastController.updateState {
            it.copy(
                phase = PlaybackPhase.CONNECTING,
                statusMessage = "Opening MP3 radio stream…",
            )
        }
        val headers = buildMap {
            put("User-Agent", ensureWsClient().userAgent())
            put("X-Device-Id", deviceId)
            if (!listenerToken.isNullOrBlank()) {
                put("X-Listener-Token", listenerToken)
            }
        }
        val mp = MediaPlayer().apply {
            setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build()
            )
            setOnPreparedListener { player ->
                if (!wantsPlayback) return@setOnPreparedListener
                reconnectAttempt = 0
                val vol = effectiveGain()
                player.setVolume(vol, vol)
                if (!focusPaused) {
                    player.start()
                }
                AudioCastController.updateState {
                    it.copy(
                        phase = PlaybackPhase.LIVE,
                        statusMessage = "Live MP3 radio (unsynced fallback)",
                    )
                }
                updateNotification("MP3 Radio · ${host.hostName}")
                updateMediaSessionState(isPlaying = true, hostName = host.hostName)
                watchdogJob?.cancel()
                watchdogJob = scope.launch {
                    while (isActive && wantsPlayback) {
                        delay(60_000L)
                        renewWakeLockIfNeeded(System.currentTimeMillis())
                    }
                }
            }
            setOnErrorListener { _, _, _ ->
                scheduleReconnect("MP3 stream interrupted")
                true
            }
            setOnCompletionListener {
                scheduleReconnect("MP3 stream ended")
            }
            runCatching {
                val uri = "${host.mp3StreamUrl}?t=${System.currentTimeMillis()}".toUri()
                setDataSource(this@AudioCastService, uri, headers)
                prepareAsync()
            }.onFailure {
                scheduleReconnect("Could not open MP3 stream")
            }
        }
        mp3Player = mp
    }

    private fun ensureUdpClient(): AudioUdpClient {
        udpClient?.let { return it }
        return AudioUdpClient(
            onAudioFrame = { frame ->
                lastPcmFrameMs.set(System.currentTimeMillis())
                ringBuffer.pushChunk(
                    seq = frame.seq,
                    captureTsUs = frame.captureTsUs,
                    pcmStereo = frame.pcmSamples,
                    stereoFrames = frame.stereoFrames,
                    fromUdp = true,
                )
            },
            onUdpActive = { active ->
                AudioCastController.updateState {
                    it.copy(telemetry = it.telemetry.copy(udpActive = active))
                }
            },
            onFallbackToWs = {
                wsClient?.sendUdpFallback()
            },
        ).also { udpClient = it }
    }

    private fun ensureWsClient(): AudioWebSocketClient {
        wsClient?.let { return it }
        return AudioWebSocketClient(
            clockSync = clockSync,
            onAudioFrame = { frame ->
                if (udpClient?.isHealthy() == true) {
                    return@AudioWebSocketClient
                }
                lastPcmFrameMs.set(System.currentTimeMillis())
                ringBuffer.pushChunk(
                    seq = frame.seq,
                    captureTsUs = frame.captureTsUs,
                    pcmStereo = frame.pcmSamples,
                    stereoFrames = frame.stereoFrames,
                    fromUdp = false,
                )
            },
            onSyncConfig = { cfg ->
                audioPlayer?.setSyncDelayMs(cfg.syncDelayMs)
                AudioCastController.updateState {
                    it.copy(
                        telemetry = it.telemetry.copy(
                            syncDelayMs = cfg.syncDelayMs,
                            autoSyncDelay = cfg.autoSyncDelay ?: it.telemetry.autoSyncDelay,
                        )
                    )
                }
                val udpPort = cfg.udpAudioPort
                val udpToken = cfg.udpToken
                val hostIp = activeHost?.ip
                if (udpPort != null && !udpToken.isNullOrBlank() && !hostIp.isNullOrBlank() && wantsPlayback) {
                    ensureUdpClient().start(hostIp, udpPort, udpToken, scope)
                }
            },
            onClockUpdated = { clk ->
                AudioCastController.updateState { st ->
                    val newlyLocked = clk.locked && !st.telemetry.clockLocked
                    if (newlyLocked) {
                        activeHost?.let { updateNotification("Synced · ${it.hostName}") }
                    }
                    st.copy(
                        telemetry = st.telemetry.copy(
                            clockOffsetMs = clk.clockOffsetMs,
                            minRttMs = clk.minRttMs,
                            lockSamples = clk.sampleCount,
                            clockLocked = clk.locked,
                        )
                    )
                }
            },
            onChirpSchedule = { sched ->
                pendingChirpDeferred?.complete(sched)
            },
            onChirpBusy = {
                pendingChirpDeferred?.cancel()
            },
            onConnected = {
                scope.launch { reconnectAttempt = 0 }
            },
            onKicked = { reason ->
                scope.launch {
                    activeHost?.hostId?.let { tokenStore.removeToken(it) }
                    handleBlockedByHost(reason)
                }
            },
            onAuthRequired = { reason ->
                scope.launch {
                    activeHost?.hostId?.let { tokenStore.removeToken(it) }
                    promptForPin(reason)
                }
            },
            onBlocked = { reason ->
                scope.launch {
                    activeHost?.hostId?.let { tokenStore.removeToken(it) }
                    handleBlockedByHost(reason)
                }
            },
            onDisconnected = { reason ->
                scope.launch {
                    if (wantsPlayback) {
                        scheduleReconnect(reason)
                    }
                }
            },
        ).also { wsClient = it }
    }

    private fun promptForPin(errorMessage: String?) {
        wantsPlayback = false
        connectJob?.cancel()
        reconnectJob?.cancel()
        watchdogJob?.cancel()
        stopTransportsOnly()
        abandonAudioFocus()
        releaseLocks()
        updateMediaSessionState(isPlaying = false, hostName = "")
        stopForeground(STOP_FOREGROUND_REMOVE)
        AudioCastController.updateState {
            it.copy(
                phase = PlaybackPhase.IDLE,
                pinPromptRequired = true,
                pinErrorMessage = errorMessage,
                pairingInProgress = false,
                statusMessage = errorMessage ?: "Enter the 6-digit pairing PIN from the desktop app",
                telemetry = it.telemetry.copy(
                    clockLocked = false,
                    lockSamples = 0,
                    syncErrorMs = null,
                    audioRms = 0f,
                    udpActive = false,
                ),
            )
        }
    }

    private fun handleBlockedByHost(reason: String) {
        stopPlaybackInternal()
        AudioCastController.updateState {
            it.copy(
                phase = PlaybackPhase.ERROR,
                pinPromptRequired = false,
                pinErrorMessage = null,
                pairingInProgress = false,
                blockedByHost = true,
                statusMessage = reason,
                telemetry = it.telemetry.copy(
                    clockLocked = false,
                    lockSamples = 0,
                    syncErrorMs = null,
                    audioRms = 0f,
                    udpActive = false,
                ),
            )
        }
        stopSelf()
    }

    internal fun startAcousticCalibration(onCalibrated: (Int) -> Unit) {
        val st = AudioCastController.state.value
        if (st.phase != PlaybackPhase.LIVE || st.mode != StreamMode.SYNCED_NATIVE || !st.telemetry.clockLocked) {
            AudioCastController.updateState {
                it.copy(telemetry = it.telemetry.copy(calibrationStatus = "Wait for Live lock before calibrating"))
            }
            return
        }
        if (calibrationJob?.isActive == true) return
        calibrationJob = scope.launch {
            AudioCastController.updateState {
                it.copy(
                    telemetry = it.telemetry.copy(
                        calibrating = true,
                        calibrationStatus = "Playing 3 crisp chirps near phone mic…",
                    )
                )
            }
            val result = calibrator.captureAndCalibrate(
                scheduleProvider = {
                    val def = CompletableDeferred<ChirpScheduleDto>()
                    pendingChirpDeferred = def
                    if (wsClient?.sendRequestAcousticChirp() != true) {
                        pendingChirpDeferred = null
                        return@captureAndCalibrate null
                    }
                    withTimeoutOrNull(2_000L) { def.await() }.also {
                        pendingChirpDeferred = null
                    }
                },
                clockSync = clockSync,
                syncDelayMs = AudioCastController.state.value.telemetry.syncDelayMs,
                currentManualOffsetMs = AudioCastController.state.value.manualOffsetMs,
            )
            result.fold(
                onSuccess = { newOffsetMs ->
                    AudioCastController.setManualOffsetMs(newOffsetMs)
                    onCalibrated(newOffsetMs)
                    val sign = if (newOffsetMs > 0) "+" else ""
                    AudioCastController.updateState {
                        it.copy(
                            telemetry = it.telemetry.copy(
                                calibrating = false,
                                calibrationStatus = "Calibrated to $sign$newOffsetMs ms for ${it.route.name}",
                            )
                        )
                    }
                },
                onFailure = { err ->
                    AudioCastController.updateState {
                        it.copy(
                            telemetry = it.telemetry.copy(
                                calibrating = false,
                                calibrationStatus = err.message ?: "Calibration failed",
                            )
                        )
                    }
                },
            )
        }
    }

    private fun scheduleReconnect(reason: String) {
        if (!wantsPlayback) return
        stopTransportsOnly()
        val shouldRetry = AudioCastController.state.value.autoReconnect
        if (!shouldRetry) {
            wantsPlayback = false
            releaseLocks()
            AudioCastController.updateState {
                it.copy(
                    phase = PlaybackPhase.ERROR,
                    statusMessage = reason,
                )
            }
            updateNotification("Disconnected: $reason")
            return
        }

        val delayMs = computeReconnectDelayMs(reconnectAttempt)
        reconnectAttempt = min(reconnectAttempt + 1, 6)

        AudioCastController.updateState {
            it.copy(
                phase = PlaybackPhase.RECONNECTING,
                statusMessage = "$reason — retrying in ${"%.1f".format(delayMs / 1000.0)}s",
                telemetry = it.telemetry.copy(clockLocked = false, lockSamples = 0, audioRms = 0f),
            )
        }
        updateNotification("Reconnecting ($reason)…")

        reconnectJob?.cancel()
        reconnectJob = scope.launch {
            delay(delayMs)
            val host = activeHost
            if (wantsPlayback && host != null) {
                startPlaybackInternal(host, isRetry = true)
            }
        }
    }

    internal fun stopPlaybackInternal() {
        wantsPlayback = false
        connectJob?.cancel()
        reconnectJob?.cancel()
        watchdogJob?.cancel()
        calibrationJob?.cancel()
        pendingChirpDeferred?.cancel()
        stopTransportsOnly()
        abandonAudioFocus()
        releaseLocks()
        updateMediaSessionState(isPlaying = false, hostName = "")
        stopForeground(STOP_FOREGROUND_REMOVE)
    }

    private fun stopTransportsOnly() {
        connectJob?.cancel()
        reconnectJob?.cancel()
        watchdogJob?.cancel()
        udpClient?.stop()
        wsClient?.disconnect()
        audioPlayer?.stop()
        audioPlayer = null
        ringBuffer.reset()
        mp3Player?.let { mp ->
            runCatching { mp.stop() }
            runCatching { mp.release() }
        }
        mp3Player = null
    }

    private fun requestAudioFocus() {
        focusPaused = false
        focusDucked = false
        val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
        val req = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build()
            )
            .setAcceptsDelayedFocusGain(true)
            .setWillPauseWhenDucked(false)
            .setOnAudioFocusChangeListener(audioFocusListener, Handler(Looper.getMainLooper()))
            .build()
        audioFocusRequest = req
        runCatching { am.requestAudioFocus(req) }
    }

    private fun abandonAudioFocus() {
        focusPaused = false
        focusDucked = false
        val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
        audioFocusRequest?.let { req ->
            runCatching { am.abandonAudioFocusRequest(req) }
        }
        audioFocusRequest = null
    }

    private fun effectiveGain(): Float {
        val st = AudioCastController.state.value
        val base = if (st.muted || focusPaused) 0f else st.volume
        return if (focusDucked) base * 0.22f else base
    }

    internal fun applyGain() {
        val eff = effectiveGain()
        audioPlayer?.setGain(eff)
        runCatching {
            mp3Player?.setVolume(eff, eff)
            if (focusPaused && mp3Player?.isPlaying == true) {
                mp3Player?.pause()
            }
        }
    }

    internal fun applyManualOffset(offsetMs: Int) {
        audioPlayer?.setManualOffsetMs(offsetMs)
    }

    internal fun applyAutoHwComp(enabled: Boolean) {
        audioPlayer?.setAutoHardwareCompensation(enabled)
    }

    private fun acquireLocks() {
        if (wakeLock == null) {
            val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "LanAudioCast::AudioSync").apply {
                setReferenceCounted(false)
            }
        }
        runCatching {
            wakeLock?.acquire(WAKE_LOCK_LEASE_MS)
            lastWakeLockRenewMs = System.currentTimeMillis()
        }

        if (wifiLock == null) {
            val wm = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            val lockMode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                WifiManager.WIFI_MODE_FULL_LOW_LATENCY
            } else {
                @Suppress("DEPRECATION")
                WifiManager.WIFI_MODE_FULL_HIGH_PERF
            }
            wifiLock = wm?.createWifiLock(lockMode, "LanAudioCast::LowLatencyWifi")?.apply {
                setReferenceCounted(false)
            }
        }
        runCatching { if (wifiLock?.isHeld == false) wifiLock?.acquire() }
    }

    private fun renewWakeLockIfNeeded(nowMs: Long) {
        if (nowMs - lastWakeLockRenewMs >= WAKE_LOCK_RENEW_INTERVAL_MS) {
            runCatching {
                wakeLock?.acquire(WAKE_LOCK_LEASE_MS)
                lastWakeLockRenewMs = nowMs
            }
        }
    }

    private fun releaseLocks() {
        runCatching { if (wakeLock?.isHeld == true) wakeLock?.release() }
        runCatching { if (wifiLock?.isHeld == true) wifiLock?.release() }
    }

    private fun ensureNotificationChannel() {
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val channel = NotificationChannel(
            CHANNEL_ID,
            "LAN Audio Cast Playback",
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = "Keeps synchronized multi-phone audio active while screen is locked"
            setShowBadge(false)
        }
        nm.createNotificationChannel(channel)
    }

    private fun setupMediaSession() {
        mediaSession = MediaSessionCompat(this, "LanAudioCastSession").apply {
            setCallback(object : MediaSessionCompat.Callback() {
                override fun onStop() {
                    AudioCastController.stopPlayback(this@AudioCastService)
                }

                override fun onPause() {
                    AudioCastController.stopPlayback(this@AudioCastService)
                }

                override fun onPlay() {
                    val host = activeHost ?: AudioCastController.state.value.host
                    if (host != null) {
                        AudioCastController.startPlayback(this@AudioCastService, host)
                    }
                }
            })
            isActive = true
        }
    }

    private fun updateMediaSessionState(isPlaying: Boolean, hostName: String) {
        val state = if (isPlaying) PlaybackStateCompat.STATE_PLAYING else PlaybackStateCompat.STATE_STOPPED
        mediaSession?.setPlaybackState(
            PlaybackStateCompat.Builder()
                .setActions(PlaybackStateCompat.ACTION_STOP or PlaybackStateCompat.ACTION_PAUSE or PlaybackStateCompat.ACTION_PLAY)
                .setState(state, PlaybackStateCompat.PLAYBACK_POSITION_UNKNOWN, 1.0f)
                .build()
        )
        if (hostName.isNotEmpty()) {
            mediaSession?.setMetadata(
                MediaMetadataCompat.Builder()
                    .putString(MediaMetadataCompat.METADATA_KEY_TITLE, "LAN Audio Cast")
                    .putString(MediaMetadataCompat.METADATA_KEY_ARTIST, hostName)
                    .build()
            )
        }
    }

    private fun buildNotification(subtitle: String): Notification {
        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val stopIntent = PendingIntent.getService(
            this,
            1,
            Intent(this, AudioCastService::class.java).apply { action = ACTION_STOP },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setContentTitle("LAN Audio Cast")
            .setContentText(subtitle)
            .setSmallIcon(R.drawable.ic_stat_cast)
            .setContentIntent(openIntent)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .addAction(0, "Stop", stopIntent)
            .setStyle(
                androidx.media.app.NotificationCompat.MediaStyle()
                    .setMediaSession(mediaSession?.sessionToken)
                    .setShowActionsInCompactView(0)
            )
            .build()
    }

    private fun startForegroundSafe(notification: Notification): Boolean {
        return runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(
                    NOTIFICATION_ID,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK,
                )
            } else {
                startForeground(NOTIFICATION_ID, notification)
            }
        }.onFailure { err ->
            AudioCastController.updateState {
                it.copy(
                    phase = PlaybackPhase.ERROR,
                    statusMessage = "Foreground playback blocked by system (${err.javaClass.simpleName})",
                )
            }
        }.isSuccess
    }

    private fun updateNotification(subtitle: String) {
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        nm.notify(NOTIFICATION_ID, buildNotification(subtitle))
    }
}
