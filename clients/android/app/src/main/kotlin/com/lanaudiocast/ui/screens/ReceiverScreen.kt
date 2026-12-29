package com.lanaudiocast.ui.screens

import android.content.Context
import android.content.Intent
import android.os.PowerManager
import android.provider.Settings
import androidx.core.net.toUri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.BluetoothAudio
import androidx.compose.material.icons.rounded.GraphicEq
import androidx.compose.material.icons.rounded.Headphones
import androidx.compose.material.icons.rounded.Info
import androidx.compose.material.icons.rounded.Speaker
import androidx.compose.material.icons.rounded.Usb
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.lanaudiocast.audio.CastSessionState
import com.lanaudiocast.model.OutputRouteType
import com.lanaudiocast.model.PlaybackPhase
import com.lanaudiocast.model.StreamMode
import com.lanaudiocast.ui.components.GlidingPillSegmentedControl
import com.lanaudiocast.ui.components.HoldToConfirmButton
import com.lanaudiocast.ui.components.LiquidSyncHeroControl
import com.lanaudiocast.ui.components.SquashToggle
import com.lanaudiocast.ui.components.VelocityTiltFader
import com.lanaudiocast.ui.theme.ObsidianColors
import com.lanaudiocast.ui.theme.TelemetryMonoStyle
import java.util.Locale
import kotlin.math.abs
import kotlin.math.roundToInt

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ReceiverScreen(
    session: CastSessionState,
    onBack: () -> Unit,
    onToggleListen: () -> Unit,
    onSelectMode: (StreamMode) -> Unit,
    onVolumeChange: (Float) -> Unit,
    onToggleMute: () -> Unit,
    onManualOffsetChange: (Int) -> Unit,
    onAutoHwCompChange: (Boolean) -> Unit,
    onAutoReconnectChange: (Boolean) -> Unit,
    onStartAcousticCalibration: () -> Unit,
    onOpenUpdates: () -> Unit,
    onResetAllCalibrations: () -> Unit,
    onSubmitPairingPin: (String) -> Unit,
    onDismissPinPrompt: () -> Unit,
) {
    var showInspector by remember { mutableStateOf(false) }
    val host = session.host

    val lockBadgeText = when {
        session.phase == PlaybackPhase.LIVE && session.mode == StreamMode.SYNCED_NATIVE -> {
            val err = session.telemetry.syncErrorMs
            if (err != null) {
                val sign = if (err >= 0f) "+" else ""
                "Locked ${sign}${"%.1f".format(Locale.US, err)} ms"
            } else {
                "Locked"
            }
        }
        session.phase == PlaybackPhase.LIVE -> "Live MP3"
        session.phase == PlaybackPhase.LOCKING_CLOCK -> "Locking ${session.telemetry.lockSamples.coerceAtMost(12)}/12"
        session.phase == PlaybackPhase.RECONNECTING -> "Reconnecting"
        session.phase == PlaybackPhase.CONNECTING || session.phase == PlaybackPhase.BUFFERING -> "Syncing"
        else -> "Standby"
    }

    val badgeAccent = when (session.phase) {
        PlaybackPhase.LIVE -> ObsidianColors.Signal
        PlaybackPhase.CONNECTING, PlaybackPhase.LOCKING_CLOCK, PlaybackPhase.BUFFERING,
        PlaybackPhase.RECONNECTING -> ObsidianColors.Tungsten
        else -> ObsidianColors.InkMuted
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(ObsidianColors.Chassis)
            .statusBarsPadding()
            .navigationBarsPadding()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Spacer(Modifier.height(10.dp))

        // Compact Top Navigation Bar
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            IconButton(onClick = onBack, modifier = Modifier.size(38.dp)) {
                Icon(
                    imageVector = Icons.AutoMirrored.Rounded.ArrowBack,
                    contentDescription = "Hosts",
                    tint = ObsidianColors.Ink,
                )
            }

            // Live lock readout pill (tap to open Hardware Latency Inspector)
            Row(
                modifier = Modifier
                    .clip(CircleShape)
                    .background(ObsidianColors.Plate)
                    .border(1.dp, badgeAccent.copy(alpha = 0.55f), CircleShape)
                    .clickable { showInspector = true }
                    .padding(horizontal = 12.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(
                    modifier = Modifier
                        .size(7.dp)
                        .clip(CircleShape)
                        .background(badgeAccent),
                )
                Spacer(Modifier.width(7.dp))
                Text(
                    text = lockBadgeText,
                    style = TelemetryMonoStyle.copy(fontSize = 12.sp, color = ObsidianColors.Ink),
                )
            }

            IconButton(onClick = { showInspector = true }, modifier = Modifier.size(38.dp)) {
                Icon(
                    imageVector = Icons.Rounded.Info,
                    contentDescription = "Hardware latency inspector",
                    tint = ObsidianColors.InkSecondary,
                )
            }
        }

        Spacer(Modifier.height(10.dp))

        // Hero Liquid Sync Lock Orb + Button-to-Progress Actuator
        LiquidSyncHeroControl(
            phase = session.phase,
            lockSamples = session.telemetry.lockSamples,
            audioRms = session.telemetry.audioRms,
            syncErrorMs = session.telemetry.syncErrorMs,
            onToggle = onToggleListen,
        )

        Text(
            text = host?.hostName ?: "No host selected",
            color = ObsidianColors.Ink,
            fontSize = 18.sp,
            fontWeight = FontWeight.SemiBold,
            letterSpacing = (-0.2).sp,
        )
        Spacer(Modifier.height(4.dp))
        Text(
            text = session.statusMessage,
            color = ObsidianColors.InkMuted,
            fontSize = 13.sp,
            textAlign = TextAlign.Center,
        )

        Spacer(Modifier.height(22.dp))

        // Mode Switcher with Tap Pill Glide
        GlidingPillSegmentedControl(
            options = listOf(
                "Synced native" to "Hardware clock lock",
                "MP3 radio" to "Unsynced fallback",
            ),
            selectedIndex = if (session.mode == StreamMode.SYNCED_NATIVE) 0 else 1,
            disabledIndices = if (session.telemetry.mp3Available) emptySet() else setOf(1),
            onSelect = { idx ->
                onSelectMode(if (idx == 0) StreamMode.SYNCED_NATIVE else StreamMode.MP3_FALLBACK)
            },
        )

        Spacer(Modifier.height(14.dp))

        // Hardware Output & Fine-Tune Calibration Plate
        if (session.mode == StreamMode.SYNCED_NATIVE) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(16.dp))
                    .background(ObsidianColors.Plate)
                    .border(1.dp, ObsidianColors.Hairline, RoundedCornerShape(16.dp))
                    .padding(16.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        val routeIcon = when (session.route.type) {
                            OutputRouteType.BLUETOOTH -> Icons.Rounded.BluetoothAudio
                            OutputRouteType.WIRED -> Icons.Rounded.Headphones
                            OutputRouteType.USB -> Icons.Rounded.Usb
                            else -> Icons.Rounded.Speaker
                        }
                        Icon(
                            imageVector = routeIcon,
                            contentDescription = null,
                            tint = ObsidianColors.Signal,
                            modifier = Modifier.size(18.dp),
                        )
                        Spacer(Modifier.width(8.dp))
                        Column {
                            Text(
                                text = session.route.name,
                                color = ObsidianColors.Ink,
                                fontSize = 14.sp,
                                fontWeight = FontWeight.SemiBold,
                            )
                            val hwLabel = if (session.telemetry.hwTimestampActive) {
                                "Hardware AudioTimestamp: ${"%.0f".format(Locale.US, session.telemetry.hwLatencyMs)} ms"
                            } else {
                                "Estimated route latency: ${"%.0f".format(Locale.US, session.route.type.baselineLatencyMs)} ms"
                            }
                            Text(
                                text = hwLabel,
                                color = ObsidianColors.InkMuted,
                                fontSize = 11.sp,
                            )
                        }
                    }

                    // Fine-tune badge + instant reset tap
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        val sign = if (session.manualOffsetMs > 0) "+" else ""
                        Text(
                            text = "${sign}${session.manualOffsetMs} ms",
                            style = TelemetryMonoStyle.copy(
                                fontSize = 12.sp,
                                color = if (session.manualOffsetMs == 0) ObsidianColors.InkSecondary else ObsidianColors.Signal,
                            ),
                        )
                        if (session.manualOffsetMs != 0) {
                            Box(
                                modifier = Modifier
                                    .clip(RoundedCornerShape(8.dp))
                                    .background(ObsidianColors.Control)
                                    .border(1.dp, ObsidianColors.Hairline, RoundedCornerShape(8.dp))
                                    .clickable { onManualOffsetChange(0) }
                                    .padding(horizontal = 8.dp, vertical = 4.dp),
                            ) {
                                Text("Reset", color = ObsidianColors.Ink, fontSize = 11.sp, fontWeight = FontWeight.Medium)
                            }
                        }
                    }
                }

                Spacer(Modifier.height(10.dp))

                VelocityTiltFader(
                    value = session.manualOffsetMs.toFloat(),
                    valueRange = -150f..150f,
                    centerZero = true,
                    onValueChange = { onManualOffsetChange(it.roundToInt()) },
                )

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text("-150 ms earlier", color = ObsidianColors.InkMuted, fontSize = 11.sp)
                    Text("Saved per device", color = ObsidianColors.InkMuted, fontSize = 11.sp)
                    Text("+150 ms later", color = ObsidianColors.InkMuted, fontSize = 11.sp)
                }

                Spacer(Modifier.height(12.dp))

                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(12.dp))
                        .background(ObsidianColors.Well)
                        .border(
                            1.dp,
                            if (session.telemetry.calibrating) ObsidianColors.Signal else ObsidianColors.HairlineStrong,
                            RoundedCornerShape(12.dp),
                        )
                        .clickable(
                            enabled = session.phase == PlaybackPhase.LIVE && !session.telemetry.calibrating,
                            onClick = onStartAcousticCalibration,
                        )
                        .padding(horizontal = 12.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Row(
                        modifier = Modifier.weight(1f),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.GraphicEq,
                            contentDescription = null,
                            tint = ObsidianColors.Signal,
                            modifier = Modifier.size(18.dp),
                        )
                        Spacer(Modifier.width(9.dp))
                        Column {
                            Text(
                                text = if (session.telemetry.calibrating) {
                                    "Listening for chirp sweep…"
                                } else {
                                    "Acoustic auto-calibrate (2s)"
                                },
                                color = ObsidianColors.Ink,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                            )
                            Text(
                                text = session.telemetry.calibrationStatus
                                    ?: "Measures true speaker + DSP latency via phone mic",
                                color = ObsidianColors.InkMuted,
                                fontSize = 11.sp,
                            )
                        }
                    }
                    Text(
                        text = if (session.telemetry.calibrating) "Active" else "Measure",
                        color = ObsidianColors.Signal,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Bold,
                    )
                }
            }

            Spacer(Modifier.height(12.dp))
        }

        // Volume Control Plate
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(16.dp))
                .background(ObsidianColors.Plate)
                .border(1.dp, ObsidianColors.Hairline, RoundedCornerShape(16.dp))
                .padding(16.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(
                    text = "Phone volume",
                    color = ObsidianColors.Ink,
                    fontSize = 14.sp,
                    fontWeight = FontWeight.Medium,
                )
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text(
                        text = if (session.muted) "Muted" else "${(session.volume * 100).roundToInt()}%",
                        style = TelemetryMonoStyle.copy(fontSize = 13.sp),
                    )
                    Box(
                        modifier = Modifier
                            .clip(RoundedCornerShape(8.dp))
                            .background(if (session.muted) ObsidianColors.Signal else ObsidianColors.Control)
                            .border(
                                1.dp,
                                if (session.muted) ObsidianColors.Signal else ObsidianColors.HairlineStrong,
                                RoundedCornerShape(8.dp),
                            )
                            .clickable(onClick = onToggleMute)
                            .padding(horizontal = 10.dp, vertical = 5.dp),
                    ) {
                        Text(
                            text = if (session.muted) "Unmute" else "Mute",
                            color = if (session.muted) ObsidianColors.Chassis else ObsidianColors.Ink,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
            }

            Spacer(Modifier.height(8.dp))

            VelocityTiltFader(
                value = if (session.muted) 0f else session.volume,
                valueRange = 0f..1f,
                accentColor = ObsidianColors.Ink,
                onValueChange = onVolumeChange,
            )
        }

        Spacer(Modifier.height(24.dp))
    }

    if (session.pinPromptRequired) {
        var pinDigits by remember { mutableStateOf("") }
        LaunchedEffect(session.pinPromptRequired) {
            if (session.pinPromptRequired) pinDigits = ""
        }
        AlertDialog(
            onDismissRequest = onDismissPinPrompt,
            containerColor = ObsidianColors.Plate,
            titleContentColor = ObsidianColors.Ink,
            textContentColor = ObsidianColors.InkSecondary,
            title = {
                Text(
                    text = "Enter pairing PIN",
                    fontWeight = FontWeight.SemiBold,
                    fontSize = 18.sp,
                )
            },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Text(
                        text = "Enter the 6-digit PIN shown in LAN Audio Cast on your desktop.",
                        color = ObsidianColors.InkMuted,
                        fontSize = 13.sp,
                    )
                    OutlinedTextField(
                        value = pinDigits,
                        onValueChange = { raw ->
                            pinDigits = raw.filter { it.isDigit() }.take(6)
                        },
                        singleLine = true,
                        enabled = !session.pairingInProgress,
                        placeholder = {
                            Text(
                                text = "000000",
                                modifier = Modifier.fillMaxWidth(),
                                textAlign = TextAlign.Center,
                                style = TelemetryMonoStyle.copy(fontSize = 20.sp, color = ObsidianColors.InkMuted),
                            )
                        },
                        textStyle = TelemetryMonoStyle.copy(
                            fontSize = 22.sp,
                            color = ObsidianColors.Ink,
                            textAlign = TextAlign.Center,
                            letterSpacing = 6.sp,
                        ),
                        keyboardOptions = KeyboardOptions(
                            keyboardType = KeyboardType.Number,
                            imeAction = ImeAction.Done,
                        ),
                        keyboardActions = KeyboardActions(
                            onDone = {
                                if (pinDigits.length == 6 && !session.pairingInProgress) {
                                    onSubmitPairingPin(pinDigits)
                                }
                            },
                        ),
                        colors = OutlinedTextFieldDefaults.colors(
                            focusedBorderColor = ObsidianColors.Signal,
                            unfocusedBorderColor = ObsidianColors.HairlineStrong,
                            focusedContainerColor = ObsidianColors.Well,
                            unfocusedContainerColor = ObsidianColors.Well,
                            cursorColor = ObsidianColors.Signal,
                        ),
                        modifier = Modifier.fillMaxWidth(),
                    )
                    if (!session.pinErrorMessage.isNullOrBlank()) {
                        Text(
                            text = session.pinErrorMessage,
                            color = ObsidianColors.Signal,
                            fontSize = 12.sp,
                        )
                    }
                    Text(
                        text = "Access control only — LAN audio traffic is not encrypted.",
                        color = ObsidianColors.InkMuted,
                        fontSize = 11.sp,
                    )
                }
            },
            confirmButton = {
                Button(
                    onClick = { onSubmitPairingPin(pinDigits) },
                    enabled = pinDigits.length == 6 && !session.pairingInProgress,
                    colors = ButtonDefaults.buttonColors(
                        containerColor = ObsidianColors.Signal,
                        contentColor = ObsidianColors.Chassis,
                    ),
                ) {
                    Text(
                        text = if (session.pairingInProgress) "Pairing…" else "Pair & Listen",
                        fontWeight = FontWeight.Bold,
                    )
                }
            },
            dismissButton = {
                TextButton(onClick = onDismissPinPrompt) {
                    Text("Cancel", color = ObsidianColors.InkSecondary)
                }
            },
        )
    }

    // Origin-Aware Hardware Latency Inspector Sheet
    if (showInspector) {
        ModalBottomSheet(
            onDismissRequest = { showInspector = false },
            sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
            containerColor = ObsidianColors.Plate,
        ) {
            HardwareInspectorSheet(
                session = session,
                onAutoHwCompChange = onAutoHwCompChange,
                onAutoReconnectChange = onAutoReconnectChange,
                onOpenUpdates = {
                    showInspector = false
                    onOpenUpdates()
                },
                onResetAllCalibrations = onResetAllCalibrations,
            )
        }
    }
}

@Composable
private fun HardwareInspectorSheet(
    session: CastSessionState,
    onAutoHwCompChange: (Boolean) -> Unit,
    onAutoReconnectChange: (Boolean) -> Unit,
    onOpenUpdates: () -> Unit,
    onResetAllCalibrations: () -> Unit,
) {
    val tel = session.telemetry
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val pm = remember(context) { context.getSystemService(Context.POWER_SERVICE) as PowerManager }
    var batteryUnrestricted by remember {
        mutableStateOf(pm.isIgnoringBatteryOptimizations(context.packageName))
    }
    val batteryLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.StartActivityForResult(),
    ) {
        batteryUnrestricted = pm.isIgnoringBatteryOptimizations(context.packageName)
    }
    DisposableEffect(lifecycleOwner, pm) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_RESUME) {
                batteryUnrestricted = pm.isIgnoringBatteryOptimizations(context.packageName)
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
    }
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 20.dp, vertical = 8.dp)
            .navigationBarsPadding(),
    ) {
        Text(
            text = "Hardware latency inspector",
            color = ObsidianColors.Ink,
            fontSize = 18.sp,
            fontWeight = FontWeight.SemiBold,
        )
        Spacer(Modifier.height(4.dp))
        Text(
            text = "Native AudioTrack presentation clock & NTP sync telemetry",
            color = ObsidianColors.InkMuted,
            fontSize = 12.sp,
        )

        Spacer(Modifier.height(16.dp))

        // 2x3 recessed telemetry readout grid
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(14.dp))
                .background(ObsidianColors.Well)
                .border(1.dp, ObsidianColors.Hairline, RoundedCornerShape(14.dp))
                .padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Row(modifier = Modifier.fillMaxWidth()) {
                MetricCell(
                    label = "Hardware sink delay",
                    value = "${"%.1f".format(Locale.US, tel.hwLatencyMs)} ms",
                    highlight = tel.hwTimestampActive,
                    modifier = Modifier.weight(1f),
                )
                MetricCell(
                    label = "Wi-Fi min RTT",
                    value = tel.minRttMs?.let { "${"%.1f".format(Locale.US, it)} ms" } ?: "--",
                    modifier = Modifier.weight(1f),
                )
            }
            Row(modifier = Modifier.fillMaxWidth()) {
                val errText = tel.syncErrorMs?.let {
                    val s = if (it >= 0f) "+" else ""
                    "$s${"%.2f".format(Locale.US, it)} ms"
                } ?: "--"
                MetricCell(
                    label = "Phase error",
                    value = errText,
                    highlight = tel.syncErrorMs != null && abs(tel.syncErrorMs) <= 3.0f,
                    modifier = Modifier.weight(1f),
                )
                MetricCell(
                    label = "PLL slew rate",
                    value = "${"%.4f".format(Locale.US, tel.pllRate)}x",
                    modifier = Modifier.weight(1f),
                )
            }
            Row(modifier = Modifier.fillMaxWidth()) {
                MetricCell(
                    label = if (tel.autoSyncDelay) "Fleet sync buffer" else "Manual sync buffer",
                    value = "${tel.syncDelayMs} ms",
                    modifier = Modifier.weight(1f),
                )
                MetricCell(
                    label = "Transport · drops",
                    value = "${if (tel.udpActive) "UDP" else "WS"} · ${tel.underruns}",
                    highlight = tel.udpActive,
                    modifier = Modifier.weight(1f),
                )
            }
        }

        Spacer(Modifier.height(16.dp))

        // Toggle Squash controls
        ToggleSettingRow(
            title = "Auto hardware latency compensation",
            subtitle = "Use AudioTimestamp to remove Bluetooth and DAC pipeline delay",
            checked = session.autoHwComp,
            onCheckedChange = onAutoHwCompChange,
        )

        Spacer(Modifier.height(10.dp))

        ToggleSettingRow(
            title = "Auto-reconnect on Wi-Fi drop",
            subtitle = "Hold WakeLock & retry automatically if the laptop pauses",
            checked = session.autoReconnect,
            onCheckedChange = onAutoReconnectChange,
        )

        AnimatedVisibility(
            visible = !batteryUnrestricted,
            exit = fadeOut() + shrinkVertically(),
        ) {
            Column {
                Spacer(Modifier.height(10.dp))
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(12.dp))
                        .background(ObsidianColors.SignalGlow)
                        .border(1.dp, ObsidianColors.Signal, RoundedCornerShape(12.dp))
                        .clickable {
                            val intent = Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS).apply {
                                data = "package:${context.packageName}".toUri()
                            }
                            runCatching { batteryLauncher.launch(intent) }
                                .onFailure { runCatching { context.startActivity(intent) } }
                        }
                        .padding(horizontal = 14.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(modifier = Modifier.weight(1f).padding(end = 10.dp)) {
                        Text(
                            text = "Allow unrestricted background audio",
                            color = ObsidianColors.Ink,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Text(
                            text = "Prevents phone battery saver from throttling Wi-Fi sync when locked",
                            color = ObsidianColors.InkSecondary,
                            fontSize = 11.sp,
                        )
                    }
                    Text(
                        text = "Enable",
                        color = ObsidianColors.Signal,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Bold,
                    )
                }
            }
        }

        Spacer(Modifier.height(14.dp))

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(12.dp))
                .background(ObsidianColors.Well)
                .border(1.dp, ObsidianColors.Hairline, RoundedCornerShape(12.dp))
                .clickable(onClick = onOpenUpdates)
                .padding(horizontal = 14.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                text = "Check for app updates",
                color = ObsidianColors.Ink,
                fontSize = 13.sp,
                fontWeight = FontWeight.SemiBold,
            )
            Text(
                text = "GitHub",
                color = ObsidianColors.Signal,
                fontSize = 12.sp,
                fontWeight = FontWeight.Bold,
            )
        }

        Spacer(Modifier.height(18.dp))

        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                text = "Clear saved device offsets",
                color = ObsidianColors.InkMuted,
                fontSize = 12.sp,
            )
            HoldToConfirmButton(
                label = "Hold to reset",
                holdingLabel = "Resetting…",
                onConfirmed = onResetAllCalibrations,
            )
        }

        Spacer(Modifier.height(20.dp))
    }
}

@Composable
private fun MetricCell(
    label: String,
    value: String,
    modifier: Modifier = Modifier,
    highlight: Boolean = false,
) {
    Column(modifier = modifier) {
        Text(text = label, color = ObsidianColors.InkMuted, fontSize = 11.sp)
        Spacer(Modifier.height(2.dp))
        Text(
            text = value,
            style = TelemetryMonoStyle.copy(
                fontSize = 15.sp,
                color = if (highlight) ObsidianColors.Signal else ObsidianColors.Ink,
            ),
        )
    }
}

@Composable
private fun ToggleSettingRow(
    title: String,
    subtitle: String,
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(12.dp))
            .background(ObsidianColors.Well)
            .border(1.dp, ObsidianColors.Hairline, RoundedCornerShape(12.dp))
            .padding(horizontal = 14.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(modifier = Modifier.weight(1f).padding(end = 12.dp)) {
            Text(text = title, color = ObsidianColors.Ink, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
            Spacer(Modifier.height(2.dp))
            Text(text = subtitle, color = ObsidianColors.InkMuted, fontSize = 11.sp, lineHeight = 15.sp)
        }
        SquashToggle(checked = checked, onCheckedChange = onCheckedChange)
    }
}
