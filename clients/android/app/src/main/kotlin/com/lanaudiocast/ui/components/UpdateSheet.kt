package com.lanaudiocast.ui.components

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.lanaudiocast.ui.theme.ObsidianColors
import com.lanaudiocast.ui.theme.TelemetryMonoStyle
import com.lanaudiocast.update.AppReleaseInfo
import com.lanaudiocast.update.UpdateUiState
import java.util.Locale

@Composable
fun AppUpdateSheetContent(
    currentVersion: String,
    updateState: UpdateUiState,
    onCheckNow: () -> Unit,
    onDownloadAndInstall: (AppReleaseInfo) -> Unit,
    onRequestInstallPermission: () -> Unit,
    onOpenApkInstaller: (java.io.File) -> Unit,
    onSkipRelease: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 20.dp, vertical = 10.dp)
            .navigationBarsPadding(),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Column {
                Text(
                    text = "App updates",
                    color = ObsidianColors.Ink,
                    fontSize = 18.sp,
                    fontWeight = FontWeight.SemiBold,
                )
                Text(
                    text = "Installed version v$currentVersion · GitHub Releases",
                    style = TelemetryMonoStyle.copy(fontSize = 11.sp, color = ObsidianColors.InkMuted),
                )
            }

            if (updateState is UpdateUiState.Available) {
                Box(
                    modifier = Modifier
                        .clip(CircleShape)
                        .background(ObsidianColors.SignalGlow)
                        .border(1.dp, ObsidianColors.Signal, CircleShape)
                        .padding(horizontal = 10.dp, vertical = 4.dp),
                ) {
                    Text(
                        text = updateState.release.tagName,
                        style = TelemetryMonoStyle.copy(
                            fontSize = 11.sp,
                            fontWeight = FontWeight.Bold,
                            color = ObsidianColors.Signal,
                        ),
                    )
                }
            }
        }

        Spacer(Modifier.height(14.dp))

        when (updateState) {
            is UpdateUiState.Idle, is UpdateUiState.Checking -> {
                StatusPlate(
                    title = if (updateState is UpdateUiState.Checking) "Checking GitHub Releases…" else "Ready to check for updates",
                    body = "Queries biXmUth1/lan-audio-cast releases over HTTPS and installs cleanly in-app.",
                )
                Spacer(Modifier.height(14.dp))
                ActionPillButton(
                    label = if (updateState is UpdateUiState.Checking) "Checking…" else "Check now",
                    enabled = updateState !is UpdateUiState.Checking,
                    accent = true,
                    onClick = onCheckNow,
                )
            }

            is UpdateUiState.UpToDate -> {
                StatusPlate(
                    title = "You are on the latest version",
                    body = "LAN Audio Cast v$currentVersion is up to date.",
                )
                Spacer(Modifier.height(14.dp))
                ActionPillButton(
                    label = "Check again",
                    enabled = true,
                    accent = false,
                    onClick = onCheckNow,
                )
            }

            is UpdateUiState.Available -> {
                val rel = updateState.release
                val sizeMb = rel.apkSizeBytes / (1024f * 1024f)
                StatusPlate(
                    title = "LAN Audio Cast ${rel.tagName} available (${"%.1f".format(Locale.US, sizeMb)} MB)",
                    body = rel.releaseNotes,
                    scrollable = true,
                )
                Spacer(Modifier.height(14.dp))
                ActionPillButton(
                    label = "Download & install ${rel.tagName}",
                    enabled = true,
                    accent = true,
                    onClick = { onDownloadAndInstall(rel) },
                )
                Spacer(Modifier.height(8.dp))
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.Center,
                ) {
                    Text(
                        text = "Skip ${rel.tagName}",
                        color = ObsidianColors.InkMuted,
                        fontSize = 12.sp,
                        modifier = Modifier
                            .clip(RoundedCornerShape(8.dp))
                            .clickable {
                                onSkipRelease(rel.tagName)
                                onDismiss()
                            }
                            .padding(horizontal = 12.dp, vertical = 6.dp),
                    )
                }
            }

            is UpdateUiState.Downloading -> {
                StatusPlate(
                    title = "Downloading ${updateState.release.tagName}…",
                    body = "${"%.1f".format(Locale.US, updateState.downloadedMb)} / ${"%.1f".format(Locale.US, updateState.totalMb)} MB",
                )
                Spacer(Modifier.height(12.dp))
                // Button-to-Progress bar
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(46.dp)
                        .clip(RoundedCornerShape(12.dp))
                        .background(ObsidianColors.Well)
                        .border(1.dp, ObsidianColors.Signal, RoundedCornerShape(12.dp)),
                    contentAlignment = Alignment.CenterStart,
                ) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth(updateState.progress.coerceIn(0.03f, 1f))
                            .fillMaxHeight()
                            .background(ObsidianColors.Signal.copy(alpha = 0.34f)),
                    )
                    Text(
                        text = "Downloading ${(updateState.progress * 100).toInt()}%",
                        style = TelemetryMonoStyle.copy(fontSize = 13.sp, color = ObsidianColors.Ink),
                        modifier = Modifier.align(Alignment.Center),
                    )
                }
            }

            is UpdateUiState.NeedsInstallPermission -> {
                StatusPlate(
                    title = "Allow APK installs from LAN Audio Cast",
                    body = "Android requires one-time permission to install downloaded updates. Return here right after toggling it on.",
                )
                Spacer(Modifier.height(14.dp))
                ActionPillButton(
                    label = "Grant install permission",
                    enabled = true,
                    accent = true,
                    onClick = onRequestInstallPermission,
                )
            }

            is UpdateUiState.ReadyToInstall -> {
                StatusPlate(
                    title = "Update ${updateState.release.tagName} ready",
                    body = "Tap below if Android's installer sheet did not open automatically.",
                )
                Spacer(Modifier.height(14.dp))
                ActionPillButton(
                    label = "Install ${updateState.release.tagName}",
                    enabled = true,
                    accent = true,
                    onClick = { onOpenApkInstaller(updateState.apkFile) },
                )
            }

            is UpdateUiState.Error -> {
                StatusPlate(
                    title = "Update check failed",
                    body = updateState.message,
                )
                Spacer(Modifier.height(14.dp))
                ActionPillButton(
                    label = if (updateState.release != null) "Retry download" else "Retry check",
                    enabled = true,
                    accent = true,
                    onClick = {
                        val rel = updateState.release
                        if (rel != null) onDownloadAndInstall(rel) else onCheckNow()
                    },
                )
            }
        }

        Spacer(Modifier.height(16.dp))
    }
}

@Composable
private fun StatusPlate(
    title: String,
    body: String,
    scrollable: Boolean = false,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .background(ObsidianColors.Well)
            .border(1.dp, ObsidianColors.Hairline, RoundedCornerShape(14.dp))
            .padding(14.dp),
    ) {
        Text(
            text = title,
            color = ObsidianColors.Ink,
            fontSize = 14.sp,
            fontWeight = FontWeight.SemiBold,
        )
        Spacer(Modifier.height(6.dp))
        val textMod = if (scrollable) {
            Modifier.height(110.dp).verticalScroll(rememberScrollState())
        } else {
            Modifier
        }
        Box(modifier = textMod) {
            Text(
                text = body,
                color = ObsidianColors.InkSecondary,
                fontSize = 12.sp,
                lineHeight = 18.sp,
            )
        }
    }
}

@Composable
private fun ActionPillButton(
    label: String,
    enabled: Boolean,
    accent: Boolean,
    onClick: () -> Unit,
) {
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .height(46.dp)
            .clip(RoundedCornerShape(12.dp))
            .background(if (accent) ObsidianColors.Signal else ObsidianColors.Control)
            .border(
                1.dp,
                if (accent) ObsidianColors.Signal else ObsidianColors.HairlineStrong,
                RoundedCornerShape(12.dp),
            )
            .clickable(enabled = enabled, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = label,
            color = if (accent) ObsidianColors.Chassis else ObsidianColors.Ink,
            fontSize = 13.sp,
            fontWeight = FontWeight.Bold,
        )
    }
}
