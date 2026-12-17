package com.lanaudiocast.ui.theme

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp

/**
 * Tactile Obsidian Hardware design tokens — shared across Desktop WebView2,
 * Web Listener fallback, Android Compose, and iOS SwiftUI.
 */
object ObsidianColors {
    val Chassis = Color(0xFF08090B)
    val Plate = Color(0xFF111317)
    val PlateElevated = Color(0xFF171A20)
    val Well = Color(0xFF050608)
    val Control = Color(0xFF1B1E25)
    val Hairline = Color(0x18FFFFFF)
    val HairlineStrong = Color(0x38FFFFFF)
    val SpecularTop = Color(0x14FFFFFF)

    val Ink = Color(0xFFF3F1EC)
    val InkSecondary = Color(0xFFB4B8C2)
    val InkMuted = Color(0xFF7D8390)

    val Signal = Color(0xFFF56322)      // International Braun / Nagra broadcast orange
    val SignalGlow = Color(0x3DF56322)
    val Tungsten = Color(0xFFE8A631)    // Transitional syncing / gliding amber
    val LockGreen = Color(0xFF34D399)   // Subtle confirmation tick only
}

private val ObsidianColorScheme = darkColorScheme(
    primary = ObsidianColors.Signal,
    onPrimary = Color(0xFF08090B),
    secondary = ObsidianColors.Ink,
    onSecondary = ObsidianColors.Chassis,
    background = ObsidianColors.Chassis,
    onBackground = ObsidianColors.Ink,
    surface = ObsidianColors.Plate,
    onSurface = ObsidianColors.Ink,
    surfaceVariant = ObsidianColors.Well,
    onSurfaceVariant = ObsidianColors.InkMuted,
    outline = ObsidianColors.HairlineStrong,
)

val ObsidianTypography = Typography(
    headlineMedium = TextStyle(
        fontFamily = FontFamily.SansSerif,
        fontWeight = FontWeight.SemiBold,
        fontSize = 24.sp,
        letterSpacing = (-0.4).sp,
        color = ObsidianColors.Ink,
    ),
    titleMedium = TextStyle(
        fontFamily = FontFamily.SansSerif,
        fontWeight = FontWeight.SemiBold,
        fontSize = 16.sp,
        letterSpacing = (-0.15).sp,
        color = ObsidianColors.Ink,
    ),
    bodyMedium = TextStyle(
        fontFamily = FontFamily.SansSerif,
        fontWeight = FontWeight.Normal,
        fontSize = 14.sp,
        lineHeight = 20.sp,
        color = ObsidianColors.Ink,
    ),
    labelMedium = TextStyle(
        fontFamily = FontFamily.SansSerif,
        fontWeight = FontWeight.Medium,
        fontSize = 12.sp,
        color = ObsidianColors.InkMuted,
    ),
)

val TelemetryMonoStyle = TextStyle(
    fontFamily = FontFamily.Monospace,
    fontWeight = FontWeight.SemiBold,
    fontSize = 13.sp,
    fontFeatureSettings = "tnum",
    color = ObsidianColors.Ink,
)

@Composable
fun ObsidianTheme(content: @Composable () -> Unit) {
    MaterialTheme(
        colorScheme = ObsidianColorScheme,
        typography = ObsidianTypography,
        content = content,
    )
}
