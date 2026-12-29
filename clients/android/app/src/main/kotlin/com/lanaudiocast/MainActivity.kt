package com.lanaudiocast

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.core.content.ContextCompat
import androidx.lifecycle.lifecycleScope
import com.lanaudiocast.audio.AudioCastController
import com.lanaudiocast.data.HostRepository
import com.lanaudiocast.model.HostEndpoint
import com.lanaudiocast.model.PlaybackPhase
import com.lanaudiocast.net.LanDiscoveryClient
import com.lanaudiocast.ui.components.AppUpdateSheetContent
import com.lanaudiocast.ui.screens.DiscoverScreen
import com.lanaudiocast.ui.screens.ReceiverScreen
import com.lanaudiocast.ui.theme.ObsidianColors
import com.lanaudiocast.ui.theme.ObsidianTheme
import com.lanaudiocast.update.AppUpdateManager
import com.lanaudiocast.update.UpdateUiState
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch

@OptIn(ExperimentalMaterial3Api::class)
class MainActivity : ComponentActivity() {
    private lateinit var discoveryClient: LanDiscoveryClient
    private lateinit var hostRepository: HostRepository
    private lateinit var updateManager: AppUpdateManager

    private val runtimePermsLauncher = registerForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions(),
    ) { /* Foreground playback & route detection adapt gracefully to granted permissions */ }

    private var pendingCalibrationAction: (() -> Unit)? = null
    private val micPermLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { granted ->
        val action = pendingCalibrationAction
        pendingCalibrationAction = null
        if (granted) {
            action?.invoke()
        } else {
            AudioCastController.setCalibrationStatusMessage(
                "Microphone permission is required for acoustic auto-calibration"
            )
        }
    }

    private val installPermLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult(),
    ) {
        updateManager.resumePendingInstallIfPermitted()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
        )
        super.onCreate(savedInstanceState)

        discoveryClient = LanDiscoveryClient(applicationContext)
        hostRepository = HostRepository(applicationContext)
        updateManager = AppUpdateManager(applicationContext)

        if (savedInstanceState == null) {
            // Hydrate saved preferences into AudioCastController once per app launch
            lifecycleScope.launch {
                AudioCastController.setAutoHwComp(hostRepository.autoHwComp.first())
                AudioCastController.setAutoReconnect(hostRepository.autoReconnect.first())
                val savedMode = hostRepository.streamMode.first()
                AudioCastController.setStreamMode(this@MainActivity, savedMode)
            }
        }

        lifecycleScope.launch {
            updateManager.checkForUpdates(force = false)
        }

        requestRuntimePermissionsIfNeeded()

        setContent {
            ObsidianTheme {
                val scope = rememberCoroutineScope()
                val session by AudioCastController.state.collectAsState()
                val discoveredHosts by discoveryClient.hosts.collectAsState()
                val isScanning by discoveryClient.scanning.collectAsState()
                val recentHosts by hostRepository.recentHosts.collectAsState(initial = emptyList())
                val updateState by updateManager.state.collectAsState()
                val skippedTag by hostRepository.skippedUpdateTag.collectAsState(initial = null)
                var showUpdateSheet by rememberSaveable { mutableStateOf(false) }

                var onReceiverScreen by rememberSaveable {
                    mutableStateOf(session.host != null && session.phase != PlaybackPhase.IDLE)
                }
                var savedHostIp by rememberSaveable { mutableStateOf(session.host?.ip ?: "") }
                var savedHostPort by rememberSaveable { mutableIntStateOf(session.host?.port ?: 8080) }
                var savedHostName by rememberSaveable { mutableStateOf(session.host?.hostName ?: "") }

                BackHandler(enabled = onReceiverScreen) {
                    onReceiverScreen = false
                }

                // Re-hydrate selected host cleanly after Activity rotation or background process death
                LaunchedEffect(onReceiverScreen, session.host, savedHostIp, savedHostPort, recentHosts, discoveredHosts) {
                    val activeHost = session.host
                    if (activeHost != null) {
                        savedHostIp = activeHost.ip
                        savedHostPort = activeHost.port
                        savedHostName = activeHost.hostName
                    } else if (onReceiverScreen) {
                        if (savedHostIp.isNotBlank()) {
                            val key = "$savedHostIp:$savedHostPort"
                            val matched = discoveredHosts.firstOrNull { it.addressKey == key }
                                ?: recentHosts.firstOrNull { it.addressKey == key }
                                ?: HostEndpoint(
                                    ip = savedHostIp,
                                    port = savedHostPort,
                                    hostName = savedHostName.ifBlank { savedHostIp },
                                )
                            AudioCastController.selectHost(matched)
                        } else {
                            onReceiverScreen = false
                        }
                    }
                }

                // Auto-open update sheet once if a non-skipped release was discovered
                LaunchedEffect(updateState, skippedTag) {
                    if (updateState is UpdateUiState.NeedsInstallPermission) {
                        showUpdateSheet = true
                    } else if (updateState is UpdateUiState.Available &&
                        (updateState as UpdateUiState.Available).release.tagName != skippedTag
                    ) {
                        // Subtle badge on Discover handles discovery without interrupting active audio
                    }
                }

                // Manage UDP MulticastLock cleanly: scan on Discover screen, pause when listening
                LaunchedEffect(onReceiverScreen) {
                    if (!onReceiverScreen) {
                        discoveryClient.start(lifecycleScope)
                    } else {
                        discoveryClient.stop()
                    }
                }

                // Automatically restore per-output-device saved fine-tune offset on route changes
                LaunchedEffect(session.route.deviceKey) {
                    val savedOffset = hostRepository.getOffsetForDevice(session.route.deviceKey)
                    AudioCastController.setManualOffsetMs(savedOffset)
                }

                fun openHost(host: HostEndpoint) {
                    savedHostIp = host.ip
                    savedHostPort = host.port
                    savedHostName = host.hostName
                    AudioCastController.selectHost(host)
                    scope.launch { hostRepository.rememberHost(host.copy(pairingPin = null)) }
                    onReceiverScreen = true
                    if (!host.pairingPin.isNullOrBlank()) {
                        AudioCastController.startPlayback(this@MainActivity, host)
                    }
                }

                fun triggerAcousticCalibration() {
                    val runCalib = {
                        AudioCastController.startAcousticCalibration { calibratedOffsetMs ->
                            scope.launch {
                                hostRepository.saveOffsetForDevice(session.route.deviceKey, calibratedOffsetMs)
                            }
                        }
                    }
                    if (ContextCompat.checkSelfPermission(this@MainActivity, Manifest.permission.RECORD_AUDIO) ==
                        PackageManager.PERMISSION_GRANTED
                    ) {
                        runCalib()
                    } else {
                        pendingCalibrationAction = runCalib
                        micPermLauncher.launch(Manifest.permission.RECORD_AUDIO)
                    }
                }

                AnimatedContent(
                    targetState = onReceiverScreen,
                    transitionSpec = {
                        if (targetState) {
                            (slideInHorizontally(tween(260)) { it / 5 } + fadeIn(tween(220))) togetherWith
                                (fadeOut(tween(160)))
                        } else {
                            (slideInHorizontally(tween(240)) { -it / 5 } + fadeIn(tween(220))) togetherWith
                                (fadeOut(tween(160)))
                        }
                    },
                    label = "screenTransition",
                ) { inReceiver ->
                    if (!inReceiver) {
                        DiscoverScreen(
                            discoveredHosts = discoveredHosts,
                            recentHosts = recentHosts,
                            isScanning = isScanning,
                            currentVersion = updateManager.currentVersionName(),
                            updateState = updateState,
                            onRefreshScan = { discoveryClient.triggerProbe(lifecycleScope) },
                            onSelectHost = ::openHost,
                            onForgetHost = { key -> scope.launch { hostRepository.forgetHost(key) } },
                            onOpenUpdates = {
                                showUpdateSheet = true
                                scope.launch { updateManager.checkForUpdates(force = true) }
                            },
                        )
                    } else {
                        ReceiverScreen(
                            session = session,
                            onBack = { onReceiverScreen = false },
                            onToggleListen = {
                                val host = session.host ?: return@ReceiverScreen
                                if (session.phase == PlaybackPhase.IDLE || session.phase == PlaybackPhase.ERROR) {
                                    AudioCastController.startPlayback(this@MainActivity, host)
                                } else {
                                    AudioCastController.stopPlayback(this@MainActivity)
                                }
                            },
                            onSelectMode = { mode ->
                                AudioCastController.setStreamMode(this@MainActivity, mode)
                                scope.launch { hostRepository.setStreamMode(mode) }
                            },
                            onVolumeChange = { AudioCastController.setVolume(it) },
                            onToggleMute = { AudioCastController.toggleMute() },
                            onManualOffsetChange = { ms ->
                                AudioCastController.setManualOffsetMs(ms)
                                scope.launch {
                                    hostRepository.saveOffsetForDevice(session.route.deviceKey, ms)
                                }
                            },
                            onAutoHwCompChange = { enabled ->
                                AudioCastController.setAutoHwComp(enabled)
                                scope.launch { hostRepository.setAutoHwComp(enabled) }
                            },
                            onAutoReconnectChange = { enabled ->
                                AudioCastController.setAutoReconnect(enabled)
                                scope.launch { hostRepository.setAutoReconnect(enabled) }
                            },
                            onStartAcousticCalibration = ::triggerAcousticCalibration,
                            onOpenUpdates = {
                                showUpdateSheet = true
                                scope.launch { updateManager.checkForUpdates(force = true) }
                            },
                            onResetAllCalibrations = {
                                AudioCastController.setManualOffsetMs(0)
                                scope.launch { hostRepository.clearAllOffsets() }
                            },
                            onSubmitPairingPin = { pin ->
                                AudioCastController.submitPairingPin(this@MainActivity, pin)
                            },
                            onDismissPinPrompt = {
                                AudioCastController.dismissPinPrompt(this@MainActivity)
                            },
                        )
                    }
                }

                if (showUpdateSheet) {
                    ModalBottomSheet(
                        onDismissRequest = { showUpdateSheet = false },
                        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
                        containerColor = ObsidianColors.Plate,
                    ) {
                        AppUpdateSheetContent(
                            currentVersion = updateManager.currentVersionName(),
                            updateState = updateState,
                            onCheckNow = { scope.launch { updateManager.checkForUpdates(force = true) } },
                            onDownloadAndInstall = { rel -> scope.launch { updateManager.downloadAndInstall(rel) } },
                            onRequestInstallPermission = {
                                runCatching { installPermLauncher.launch(updateManager.buildInstallPermissionIntent()) }
                            },
                            onOpenApkInstaller = { file -> updateManager.launchInstaller(file) },
                            onSkipRelease = { tag -> scope.launch { hostRepository.setSkippedUpdateTag(tag) } },
                            onDismiss = { showUpdateSheet = false },
                        )
                    }
                }
            }
        }
    }

    override fun onDestroy() {
        discoveryClient.stop()
        super.onDestroy()
    }

    private fun requestRuntimePermissionsIfNeeded() {
        val missing = mutableListOf<String>()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            if (ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
                missing += Manifest.permission.POST_NOTIFICATIONS
            }
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            if (ContextCompat.checkSelfPermission(this, Manifest.permission.BLUETOOTH_CONNECT) != PackageManager.PERMISSION_GRANTED) {
                missing += Manifest.permission.BLUETOOTH_CONNECT
            }
        }
        if (missing.isNotEmpty()) {
            runtimePermsLauncher.launch(missing.toTypedArray())
        }
    }
}
