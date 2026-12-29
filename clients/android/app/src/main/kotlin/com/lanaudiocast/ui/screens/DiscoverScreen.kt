package com.lanaudiocast.ui.screens

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.ChevronRight
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.lanaudiocast.model.HostEndpoint
import com.lanaudiocast.model.HostUrlParser
import com.lanaudiocast.ui.components.HoldToConfirmButton
import com.lanaudiocast.ui.components.MachinedSkeletonCard
import com.lanaudiocast.ui.components.QrScannerSheetContent
import com.lanaudiocast.ui.components.SearchExpandBar
import com.lanaudiocast.ui.theme.ObsidianColors
import com.lanaudiocast.ui.theme.TelemetryMonoStyle
import com.lanaudiocast.update.UpdateUiState
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun DiscoverScreen(
    discoveredHosts: List<HostEndpoint>,
    recentHosts: List<HostEndpoint>,
    isScanning: Boolean,
    currentVersion: String,
    updateState: UpdateUiState,
    onRefreshScan: () -> Unit,
    onSelectHost: (HostEndpoint) -> Unit,
    onForgetHost: (String) -> Unit,
    onOpenUpdates: () -> Unit,
) {
    var searchExpanded by remember { mutableStateOf(false) }
    var manualQuery by remember { mutableStateOf("") }
    var inputError by remember { mutableStateOf<String?>(null) }
    var showQrSheet by remember { mutableStateOf(false) }
    var initialSkeletonWindow by remember { mutableStateOf(true) }

    LaunchedEffect(Unit) {
        delay(1200)
        initialSkeletonWindow = false
    }

    val discoveredKeys = remember(discoveredHosts) { discoveredHosts.map { it.addressKey }.toSet() }
    val filteredRecent = remember(recentHosts, discoveredKeys) {
        recentHosts.filterNot { it.addressKey in discoveredKeys }
    }

    fun submitManualAddress() {
        val parsed = HostUrlParser.parse(manualQuery)
        if (parsed == null) {
            inputError = "Enter a valid LAN IP such as 192.168.1.14 or 192.168.1.14:8080"
        } else {
            inputError = null
            searchExpanded = false
            manualQuery = ""
            onSelectHost(parsed)
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(ObsidianColors.Chassis)
            .statusBarsPadding()
            .padding(horizontal = 20.dp),
    ) {
        Spacer(Modifier.height(16.dp))

        // Top Bar with Search Expand (IP / QR)
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (!searchExpanded) {
                Row(
                    modifier = Modifier.weight(1f),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Box(
                        modifier = Modifier
                            .size(10.dp)
                            .clip(CircleShape)
                            .background(if (discoveredHosts.any { it.live }) ObsidianColors.Signal else ObsidianColors.InkMuted),
                    )
                    Spacer(Modifier.width(10.dp))
                    Text(
                        text = "LAN Audio Cast",
                        color = ObsidianColors.Ink,
                        fontSize = 19.sp,
                        fontWeight = FontWeight.SemiBold,
                        letterSpacing = (-0.3).sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }

            if (updateState is UpdateUiState.Available && !searchExpanded) {
                Box(
                    modifier = Modifier
                        .clip(CircleShape)
                        .background(ObsidianColors.SignalGlow)
                        .border(1.dp, ObsidianColors.Signal, CircleShape)
                        .clickable(onClick = onOpenUpdates)
                        .padding(horizontal = 9.dp, vertical = 5.dp),
                ) {
                    Text(
                        text = "Update ${updateState.release.tagName}",
                        color = ObsidianColors.Signal,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Bold,
                        maxLines = 1,
                    )
                }
            }

            SearchExpandBar(
                expanded = searchExpanded,
                query = manualQuery,
                onExpandedChange = {
                    searchExpanded = it
                    if (!it) inputError = null
                },
                onQueryChange = {
                    manualQuery = it
                    inputError = null
                },
                onSubmit = ::submitManualAddress,
                onOpenQr = {
                    searchExpanded = false
                    showQrSheet = true
                },
            )
        }

        AnimatedVisibility(visible = inputError != null) {
            Text(
                text = inputError.orEmpty(),
                color = ObsidianColors.Signal,
                fontSize = 12.sp,
                modifier = Modifier.padding(top = 8.dp),
            )
        }

        Spacer(Modifier.height(24.dp))

        // Section Header: Nearby on Wi-Fi
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                text = "Nearby on Wi-Fi",
                color = ObsidianColors.InkSecondary,
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
            )
            IconButton(onClick = onRefreshScan, modifier = Modifier.size(32.dp)) {
                Icon(
                    imageVector = Icons.Rounded.Refresh,
                    contentDescription = "Scan again",
                    tint = ObsidianColors.InkMuted,
                    modifier = Modifier.size(18.dp),
                )
            }
        }

        Spacer(Modifier.height(10.dp))

        LazyColumn(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(10.dp),
            contentPadding = PaddingValues(bottom = 28.dp),
        ) {
            // Skeleton Handoff -> Live Discovered Hosts
            item(key = "nearby_container") {
                AnimatedContent(
                    targetState = when {
                        discoveredHosts.isNotEmpty() -> "hosts"
                        isScanning && initialSkeletonWindow -> "skeleton"
                        else -> "empty"
                    },
                    transitionSpec = { fadeIn(tween(220)) togetherWith fadeOut(tween(160)) },
                    label = "skeletonHandoff",
                ) { state ->
                    when (state) {
                        "skeleton" -> {
                            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                                MachinedSkeletonCard()
                                MachinedSkeletonCard()
                            }
                        }
                        "hosts" -> {
                            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                                discoveredHosts.forEach { host ->
                                    HostCard(
                                        host = host,
                                        onClick = { onSelectHost(host) },
                                        onForget = null,
                                    )
                                }
                            }
                        }
                        else -> {
                            Column(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clip(RoundedCornerShape(16.dp))
                                    .background(ObsidianColors.Plate)
                                    .border(1.dp, ObsidianColors.Hairline, RoundedCornerShape(16.dp))
                                    .padding(20.dp),
                            ) {
                                Text(
                                    text = "Listening for your laptop on Wi-Fi",
                                    color = ObsidianColors.Ink,
                                    fontSize = 15.sp,
                                    fontWeight = FontWeight.SemiBold,
                                )
                                Spacer(Modifier.height(6.dp))
                                Text(
                                    text = "Open LAN Audio Cast on Windows on the same Wi-Fi router, or tap IP / QR above to pair directly.",
                                    color = ObsidianColors.InkMuted,
                                    fontSize = 13.sp,
                                    lineHeight = 19.sp,
                                )
                            }
                        }
                    }
                }
            }

            if (filteredRecent.isNotEmpty()) {
                item(key = "recent_hdr") {
                    Spacer(Modifier.height(14.dp))
                    Text(
                        text = "Recent hosts",
                        color = ObsidianColors.InkSecondary,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.Medium,
                    )
                }

                items(filteredRecent, key = { "recent_${it.addressKey}" }) { host ->
                    HostCard(
                        host = host,
                        onClick = { onSelectHost(host) },
                        onForget = { onForgetHost(host.addressKey) },
                    )
                }
            }

            item(key = "app_update_footer") {
                Spacer(Modifier.height(10.dp))
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(14.dp))
                        .background(ObsidianColors.Plate)
                        .border(1.dp, ObsidianColors.Hairline, RoundedCornerShape(14.dp))
                        .clickable(onClick = onOpenUpdates)
                        .padding(horizontal = 16.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column {
                        Text(
                            text = "LAN Audio Cast v$currentVersion",
                            color = ObsidianColors.Ink,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                        val sub = when (updateState) {
                            is UpdateUiState.Available -> "New release ${updateState.release.tagName} ready"
                            is UpdateUiState.Checking -> "Checking GitHub Releases…"
                            is UpdateUiState.UpToDate -> "Up to date · Tap to recheck"
                            else -> "Tap to check for app updates"
                        }
                        Text(
                            text = sub,
                            color = if (updateState is UpdateUiState.Available) ObsidianColors.Signal else ObsidianColors.InkMuted,
                            fontSize = 11.sp,
                        )
                    }
                    Text(
                        text = if (updateState is UpdateUiState.Available) "Update" else "Check",
                        color = ObsidianColors.Signal,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Bold,
                    )
                }
            }
        }
    }

    if (showQrSheet) {
        ModalBottomSheet(
            onDismissRequest = { showQrSheet = false },
            sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
            containerColor = ObsidianColors.Plate,
        ) {
            QrScannerSheetContent(
                onHostScanned = { host ->
                    showQrSheet = false
                    onSelectHost(host)
                },
                onDismiss = { showQrSheet = false },
            )
        }
    }
}

@Composable
private fun HostCard(
    host: HostEndpoint,
    onClick: () -> Unit,
    onForget: (() -> Unit)?,
) {
    val haptics = LocalHapticFeedback.current
    val scope = rememberCoroutineScope()
    val tilt = remember { Animatable(0f) }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .graphicsLayer { rotationZ = tilt.value }
            .clip(RoundedCornerShape(16.dp))
            .background(ObsidianColors.Plate)
            .border(
                width = 1.dp,
                color = if (host.live) ObsidianColors.Signal.copy(alpha = 0.55f) else ObsidianColors.Hairline,
                shape = RoundedCornerShape(16.dp),
            )
            .pointerInput(host.addressKey) {
                detectHorizontalDragGestures(
                    onDragEnd = {
                        scope.launch { tilt.animateTo(0f, spring(dampingRatio = 0.6f, stiffness = 420f)) }
                    },
                    onDragCancel = {
                        scope.launch { tilt.animateTo(0f, spring(dampingRatio = 0.6f, stiffness = 420f)) }
                    },
                    onHorizontalDrag = { _, dragAmount ->
                        scope.launch { tilt.snapTo((dragAmount * 0.12f).coerceIn(-3.5f, 3.5f)) }
                    },
                )
            }
            .clickable {
                haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                onClick()
            }
            .padding(16.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = Modifier
                    .size(40.dp)
                    .clip(RoundedCornerShape(10.dp))
                    .background(ObsidianColors.Well)
                    .border(
                        1.dp,
                        if (host.live) ObsidianColors.Signal else ObsidianColors.Hairline,
                        RoundedCornerShape(10.dp),
                    ),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = Icons.Rounded.Computer,
                    contentDescription = null,
                    tint = if (host.live) ObsidianColors.Signal else ObsidianColors.InkSecondary,
                    modifier = Modifier.size(20.dp),
                )
            }

            Spacer(Modifier.width(14.dp))

            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = host.hostName,
                    color = ObsidianColors.Ink,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                )
                Spacer(Modifier.height(2.dp))
                Text(
                    text = "${host.ip}:${host.port}",
                    style = TelemetryMonoStyle.copy(fontSize = 12.sp, color = ObsidianColors.InkMuted),
                )
            }

            if (host.live) {
                Box(
                    modifier = Modifier
                        .clip(CircleShape)
                        .background(ObsidianColors.Signal.copy(alpha = 0.16f))
                        .border(1.dp, ObsidianColors.Signal, CircleShape)
                        .padding(horizontal = 10.dp, vertical = 4.dp),
                ) {
                    Text(
                        text = "Live",
                        color = ObsidianColors.Signal,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Bold,
                    )
                }
            } else {
                Icon(
                    imageVector = Icons.Rounded.ChevronRight,
                    contentDescription = "Open",
                    tint = ObsidianColors.InkMuted,
                )
            }
        }

        if (onForget != null) {
            Spacer(Modifier.height(12.dp))
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.End,
            ) {
                HoldToConfirmButton(
                    label = "Hold to forget",
                    holdingLabel = "Forgetting…",
                    onConfirmed = onForget,
                )
            }
        }
    }
}
