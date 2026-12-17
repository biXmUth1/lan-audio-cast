package com.lanaudiocast

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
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
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.core.content.ContextCompat
import androidx.lifecycle.lifecycleScope
import com.lanaudiocast.audio.AudioCastController
import com.lanaudiocast.data.HostRepository
import com.lanaudiocast.model.HostEndpoint
import com.lanaudiocast.model.PlaybackPhase
import com.lanaudiocast.net.LanDiscoveryClient
import com.lanaudiocast.ui.screens.DiscoverScreen
import com.lanaudiocast.ui.screens.ReceiverScreen
import com.lanaudiocast.ui.theme.ObsidianTheme
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch

class MainActivity : ComponentActivity() {
    private lateinit var discoveryClient: LanDiscoveryClient
    private lateinit var hostRepository: HostRepository

    private val runtimePermsLauncher = registerForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions(),
    ) { /* Foreground playback & route detection adapt gracefully to granted permissions */ }

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
        )
        super.onCreate(savedInstanceState)

        discoveryClient = LanDiscoveryClient(applicationContext)
        hostRepository = HostRepository(applicationContext)

        // Hydrate saved preferences into AudioCastController
        lifecycleScope.launch {
            AudioCastController.setAutoHwComp(hostRepository.autoHwComp.first())
            AudioCastController.setAutoReconnect(hostRepository.autoReconnect.first())
            val savedMode = hostRepository.streamMode.first()
            AudioCastController.setStreamMode(this@MainActivity, savedMode)
        }

        requestRuntimePermissionsIfNeeded()

        setContent {
            ObsidianTheme {
                val scope = rememberCoroutineScope()
                val session by AudioCastController.state.collectAsState()
                val discoveredHosts by discoveryClient.hosts.collectAsState()
                val isScanning by discoveryClient.scanning.collectAsState()
                val recentHosts by hostRepository.recentHosts.collectAsState(initial = emptyList())

                var onReceiverScreen by remember {
                    mutableStateOf(session.host != null && session.phase != PlaybackPhase.IDLE)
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
                    AudioCastController.selectHost(host)
                    scope.launch { hostRepository.rememberHost(host) }
                    onReceiverScreen = true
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
                            onRefreshScan = { discoveryClient.triggerProbe(lifecycleScope) },
                            onSelectHost = ::openHost,
                            onForgetHost = { key -> scope.launch { hostRepository.forgetHost(key) } },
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
                            onResetAllCalibrations = {
                                AudioCastController.setManualOffsetMs(0)
                                scope.launch { hostRepository.clearAllOffsets() }
                            },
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
