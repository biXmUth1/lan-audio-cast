package com.lanaudiocast.ui.components

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandHorizontally
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.waitForUpOrCancellation
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowForward
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material.icons.rounded.Radar
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.lanaudiocast.model.PlaybackPhase
import com.lanaudiocast.ui.theme.ObsidianColors
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.roundToInt
import kotlin.math.sin

/**
 * 1. TOGGLE SQUASH — Tactile hardware switch whose thumb squashes horizontally
 * under finger pressure and springs across with haptic feedback on release.
 */
@Composable
fun SquashToggle(
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
) {
    val haptics = LocalHapticFeedback.current
    val interaction = remember { MutableInteractionSource() }
    val pressed by interaction.collectIsPressedAsState()

    val trackColor by animateColorAsState(
        targetValue = if (checked) ObsidianColors.Signal else ObsidianColors.Well,
        animationSpec = tween(220),
        label = "toggleTrack",
    )
    val thumbOffset by animateDpAsState(
        targetValue = if (checked) 22.dp else 0.dp,
        animationSpec = spring(dampingRatio = 0.62f, stiffness = 480f),
        label = "thumbOffset",
    )
    val scaleX by animateFloatAsState(
        targetValue = if (pressed) 1.26f else 1.0f,
        animationSpec = spring(dampingRatio = 0.52f, stiffness = 520f),
        label = "squashX",
    )
    val scaleY by animateFloatAsState(
        targetValue = if (pressed) 0.84f else 1.0f,
        animationSpec = spring(dampingRatio = 0.52f, stiffness = 520f),
        label = "squashY",
    )

    Box(
        modifier = modifier
            .width(50.dp)
            .height(28.dp)
            .clip(CircleShape)
            .background(trackColor)
            .border(1.dp, if (checked) ObsidianColors.Signal else ObsidianColors.HairlineStrong, CircleShape)
            .clickable(interactionSource = interaction, indication = null) {
                haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                onCheckedChange(!checked)
            }
            .padding(3.dp),
        contentAlignment = Alignment.CenterStart,
    ) {
        Box(
            modifier = Modifier
                .offset { IntOffset(thumbOffset.roundToPx(), 0) }
                .size(22.dp)
                .graphicsLayer {
                    this.scaleX = scaleX
                    this.scaleY = scaleY
                }
                .clip(CircleShape)
                .background(if (checked) ObsidianColors.Chassis else ObsidianColors.Ink),
        )
    }
}

/**
 * 2. TAP PILL GLIDE — Segmented hardware control with a single physical sliding pill
 * gliding smoothly behind the active tab via spring physics.
 */
@Composable
fun GlidingPillSegmentedControl(
    options: List<Pair<String, String>>, // Pair(title, subtitle)
    selectedIndex: Int,
    onSelect: (Int) -> Unit,
    modifier: Modifier = Modifier,
    disabledIndices: Set<Int> = emptySet(),
) {
    val haptics = LocalHapticFeedback.current
    BoxWithConstraints(
        modifier = modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .background(ObsidianColors.Well)
            .border(1.dp, ObsidianColors.Hairline, RoundedCornerShape(14.dp))
            .padding(4.dp),
    ) {
        val count = options.size.coerceAtLeast(1)
        val segmentWidth = maxWidth / count
        val pillOffset by animateDpAsState(
            targetValue = segmentWidth * selectedIndex,
            animationSpec = spring(dampingRatio = 0.72f, stiffness = 460f),
            label = "pillGlide",
        )

        // Sliding pill indicator
        Box(
            modifier = Modifier
                .offset { IntOffset(pillOffset.roundToPx(), 0) }
                .width(segmentWidth)
                .height(48.dp)
                .clip(RoundedCornerShape(10.dp))
                .background(ObsidianColors.Ink),
        )

        Row(modifier = Modifier.fillMaxWidth()) {
            options.forEachIndexed { idx, (title, subtitle) ->
                val isSelected = idx == selectedIndex
                val isDisabled = idx in disabledIndices
                val textColor by animateColorAsState(
                    targetValue = when {
                        isDisabled -> ObsidianColors.InkMuted.copy(alpha = 0.4f)
                        isSelected -> ObsidianColors.Chassis
                        else -> ObsidianColors.Ink
                    },
                    animationSpec = tween(180),
                    label = "pillText$idx",
                )
                Column(
                    modifier = Modifier
                        .weight(1f)
                        .height(48.dp)
                        .clip(RoundedCornerShape(10.dp))
                        .clickable(enabled = !isDisabled) {
                            if (!isSelected) {
                                haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                onSelect(idx)
                            }
                        },
                    verticalArrangement = Arrangement.Center,
                    horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    Text(
                        text = title,
                        color = textColor,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Text(
                        text = subtitle,
                        color = textColor.copy(alpha = if (isSelected) 0.72f else 0.65f),
                        fontSize = 10.sp,
                        fontWeight = FontWeight.Medium,
                    )
                }
            }
        }
    }
}

/**
 * 3. LIQUID SYNC LOCK ORB + BUTTON-TO-PROGRESS HERO ACTUATOR
 * Morphs between tactile Listen pill, locking progress ring (1/8..8/8 NTP lock),
 * and an organic audio-reactive Liquid Sync Orb that snaps crisp orange when locked < 3ms.
 */
@Composable
fun LiquidSyncHeroControl(
    phase: PlaybackPhase,
    lockSamples: Int,
    audioRms: Float,
    syncErrorMs: Float?,
    onToggle: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val haptics = LocalHapticFeedback.current
    val infinite = rememberInfiniteTransition(label = "liquidPhase")
    val wavePhase by infinite.animateFloat(
        initialValue = 0f,
        targetValue = (2.0 * PI).toFloat(),
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 3600, easing = LinearEasing),
            repeatMode = RepeatMode.Restart,
        ),
        label = "waveAngle",
    )
    val smoothRms by animateFloatAsState(
        targetValue = if (phase == PlaybackPhase.LIVE) audioRms.coerceIn(0f, 1f) else 0f,
        animationSpec = spring(dampingRatio = 0.7f, stiffness = 220f),
        label = "smoothRms",
    )
    val lockProgress by animateFloatAsState(
        targetValue = when (phase) {
            PlaybackPhase.LIVE -> 1f
            PlaybackPhase.BUFFERING -> 0.88f
            PlaybackPhase.LOCKING_CLOCK -> (lockSamples.coerceIn(1, 12) / 12f) * 0.82f
            PlaybackPhase.CONNECTING, PlaybackPhase.RECONNECTING -> 0.25f
            else -> 0f
        },
        animationSpec = spring(dampingRatio = 0.78f, stiffness = 300f),
        label = "lockProgress",
    )

    val isActive = phase != PlaybackPhase.IDLE && phase != PlaybackPhase.ERROR
    val isTightLock = phase == PlaybackPhase.LIVE && (syncErrorMs == null || kotlin.math.abs(syncErrorMs) <= 4f)
    val accentColor by animateColorAsState(
        targetValue = when {
            phase == PlaybackPhase.LIVE -> ObsidianColors.Signal
            phase == PlaybackPhase.CONNECTING || phase == PlaybackPhase.LOCKING_CLOCK ||
                phase == PlaybackPhase.BUFFERING || phase == PlaybackPhase.RECONNECTING -> ObsidianColors.Tungsten
            else -> ObsidianColors.Ink
        },
        animationSpec = tween(260),
        label = "orbAccent",
    )

    val buttonWidth by animateDpAsState(
        targetValue = when (phase) {
            PlaybackPhase.CONNECTING, PlaybackPhase.LOCKING_CLOCK, PlaybackPhase.BUFFERING,
            PlaybackPhase.RECONNECTING -> 148.dp
            PlaybackPhase.LIVE -> 136.dp
            else -> 164.dp
        },
        animationSpec = spring(dampingRatio = 0.68f, stiffness = 360f),
        label = "morphWidth",
    )

    val pressInteraction = remember { MutableInteractionSource() }
    val pressed by pressInteraction.collectIsPressedAsState()
    val pressScale by animateFloatAsState(
        targetValue = if (pressed) 0.94f else 1.0f,
        animationSpec = spring(dampingRatio = 0.58f, stiffness = 500f),
        label = "btnScale",
    )

    Box(
        modifier = modifier.size(246.dp),
        contentAlignment = Alignment.Center,
    ) {
        // Organic Liquid Sync Canvas Ring
        Canvas(modifier = Modifier.fillMaxSize()) {
            val cx = size.width / 2f
            val cy = size.height / 2f
            val baseRadius = size.minDimension * 0.37f

            // Recessed subtle studio reticle
            drawCircle(
                color = ObsidianColors.Hairline,
                radius = baseRadius + 24f,
                center = Offset(cx, cy),
                style = Stroke(width = 1.5f),
            )

            // Liquid harmonic halo reacting to audio RMS & clock lock state
            val ringCount = if (isActive) 2 else 1
            for (layer in 0 until ringCount) {
                val amp = when {
                    phase == PlaybackPhase.LIVE -> (3f + smoothRms * 22f) * (if (layer == 0) 1f else 0.65f)
                    isActive -> 7f
                    else -> 2.5f
                }
                val rBase = baseRadius + (if (layer == 0) 8f else 18f) + smoothRms * 10f
                val alpha = if (layer == 0) (if (isActive) 0.55f else 0.14f) else 0.24f
                val path = androidx.compose.ui.graphics.Path()
                val steps = 72
                for (i in 0..steps) {
                    val theta = (i.toFloat() / steps) * (2.0 * PI).toFloat()
                    val freq = if (isTightLock) 3f else 4f
                    val wobble = sin(theta * freq + wavePhase * (if (layer == 0) 1f else -1.3f)) * amp +
                        cos(theta * 2f - wavePhase) * (amp * 0.35f)
                    val r = rBase + wobble
                    val x = cx + cos(theta) * r
                    val y = cy + sin(theta) * r
                    if (i == 0) path.moveTo(x, y) else path.lineTo(x, y)
                }
                path.close()
                drawPath(
                    path = path,
                    color = accentColor.copy(alpha = alpha),
                    style = Stroke(width = if (layer == 0) 3.5f else 2f),
                )
            }

            // Progress arc during Connecting / Locking / Live
            if (lockProgress > 0.01f) {
                val arcRadius = baseRadius + 24f
                drawArc(
                    color = accentColor,
                    startAngle = -90f,
                    sweepAngle = 360f * lockProgress,
                    useCenter = false,
                    topLeft = Offset(cx - arcRadius, cy - arcRadius),
                    size = Size(arcRadius * 2f, arcRadius * 2f),
                    style = Stroke(width = 4.5f, cap = StrokeCap.Round),
                )
            }
        }

        // Morphing Button-to-Progress Core Actuator
        Surface(
            modifier = Modifier
                .width(buttonWidth)
                .height(64.dp)
                .graphicsLayer {
                    scaleX = pressScale
                    scaleY = pressScale
                }
                .clip(CircleShape)
                .clickable(interactionSource = pressInteraction, indication = null) {
                    haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                    onToggle()
                },
            shape = CircleShape,
            color = if (isActive) ObsidianColors.PlateElevated else ObsidianColors.Ink,
            border = BorderStroke(
                width = 1.5.dp,
                color = if (isActive) accentColor else ObsidianColors.Ink,
            ),
        ) {
            AnimatedContent(
                targetState = phase,
                transitionSpec = { fadeIn(tween(180)) togetherWith fadeOut(tween(140)) },
                label = "heroButtonMorph",
                contentAlignment = Alignment.Center,
            ) { currentPhase ->
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.Center,
                    modifier = Modifier.padding(horizontal = 16.dp),
                ) {
                    when (currentPhase) {
                        PlaybackPhase.IDLE, PlaybackPhase.ERROR -> {
                            Icon(
                                imageVector = Icons.Rounded.PlayArrow,
                                contentDescription = "Listen",
                                tint = ObsidianColors.Chassis,
                                modifier = Modifier.size(22.dp),
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                text = "Listen",
                                color = ObsidianColors.Chassis,
                                fontSize = 16.sp,
                                fontWeight = FontWeight.Bold,
                            )
                        }
                        PlaybackPhase.LIVE -> {
                            Icon(
                                imageVector = Icons.Rounded.Stop,
                                contentDescription = "Stop",
                                tint = ObsidianColors.Signal,
                                modifier = Modifier.size(20.dp),
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                text = "Stop",
                                color = ObsidianColors.Ink,
                                fontSize = 15.sp,
                                fontWeight = FontWeight.Bold,
                            )
                        }
                        else -> {
                            val label = when (currentPhase) {
                                PlaybackPhase.LOCKING_CLOCK -> "Lock ${lockSamples.coerceAtMost(12)}/12"
                                PlaybackPhase.BUFFERING -> "Buffering"
                                PlaybackPhase.RECONNECTING -> "Retrying"
                                else -> "Linking"
                            }
                            Text(
                                text = label,
                                color = ObsidianColors.Tungsten,
                                fontSize = 14.sp,
                                fontWeight = FontWeight.SemiBold,
                            )
                        }
                    }
                }
            }
        }
    }
}

/**
 * 4. HOLD TO CONFIRM — Prevents accidental destructive actions (Forget Host / Reset Offsets)
 * by requiring a 600ms press with a crisp physical progress fill and haptic completion pulse.
 */
@Composable
fun HoldToConfirmButton(
    label: String,
    onConfirmed: () -> Unit,
    modifier: Modifier = Modifier,
    holdingLabel: String = "Hold…",
    holdDurationMs: Int = 600,
) {
    val haptics = LocalHapticFeedback.current
    val progress = remember { Animatable(0f) }
    var isHolding by remember { mutableStateOf(false) }

    Box(
        modifier = modifier
            .height(38.dp)
            .clip(RoundedCornerShape(10.dp))
            .background(ObsidianColors.Control)
            .border(
                width = 1.dp,
                color = if (isHolding) ObsidianColors.Signal else ObsidianColors.HairlineStrong,
                shape = RoundedCornerShape(10.dp),
            )
            .pointerInput(onConfirmed) {
                coroutineScope {
                    awaitEachGesture {
                        awaitFirstDown(requireUnconsumed = false)
                        isHolding = true
                        haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                        val animJob = launch {
                            progress.animateTo(
                                targetValue = 1f,
                                animationSpec = tween(durationMillis = holdDurationMs, easing = LinearEasing),
                            )
                            if (progress.value >= 0.99f) {
                                haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                                onConfirmed()
                                delay(120)
                                progress.snapTo(0f)
                                isHolding = false
                            }
                        }
                        waitForUpOrCancellation()
                        animJob.cancel()
                        isHolding = false
                        launch {
                            progress.animateTo(
                                targetValue = 0f,
                                animationSpec = spring(dampingRatio = 0.75f, stiffness = 500f),
                            )
                        }
                    }
                }
            },
        contentAlignment = Alignment.Center,
    ) {
        // Fill bar progressing left -> right while held
        Box(
            modifier = Modifier
                .fillMaxHeight()
                .fillMaxWidth(progress.value)
                .align(Alignment.CenterStart)
                .background(ObsidianColors.Signal.copy(alpha = 0.35f)),
        )
        Text(
            text = if (isHolding) holdingLabel else label,
            color = if (isHolding) ObsidianColors.Ink else ObsidianColors.InkSecondary,
            fontSize = 12.sp,
            fontWeight = FontWeight.SemiBold,
            modifier = Modifier.padding(horizontal = 12.dp),
        )
    }
}

/**
 * 5. SEARCH EXPAND — Compact radar/IP chip that expands smoothly into a manual IP:Port
 * entry bar with integrated offline QR scanner trigger.
 */
@Composable
fun SearchExpandBar(
    expanded: Boolean,
    query: String,
    onExpandedChange: (Boolean) -> Unit,
    onQueryChange: (String) -> Unit,
    onSubmit: () -> Unit,
    onOpenQr: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val haptics = LocalHapticFeedback.current
    Row(
        modifier = modifier
            .height(44.dp)
            .clip(CircleShape)
            .background(ObsidianColors.Plate)
            .border(
                width = 1.dp,
                color = if (expanded) ObsidianColors.Signal else ObsidianColors.HairlineStrong,
                shape = CircleShape,
            )
            .padding(horizontal = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        IconButton(
            onClick = {
                haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                onExpandedChange(!expanded)
            },
            modifier = Modifier.size(32.dp),
        ) {
            Icon(
                imageVector = if (expanded) Icons.Rounded.Close else Icons.Rounded.Radar,
                contentDescription = if (expanded) "Collapse" else "Enter IP or Scan QR",
                tint = if (expanded) ObsidianColors.Signal else ObsidianColors.Ink,
                modifier = Modifier.size(18.dp),
            )
        }

        AnimatedVisibility(
            visible = !expanded,
            enter = fadeIn(tween(160)),
            exit = fadeOut(tween(120)),
        ) {
            Row(
                modifier = Modifier
                    .clickable {
                        haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                        onExpandedChange(true)
                    }
                    .padding(end = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "IP / QR",
                    color = ObsidianColors.InkSecondary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
        }

        AnimatedVisibility(
            visible = expanded,
            enter = expandHorizontally(spring(dampingRatio = 0.78f, stiffness = 420f)) + fadeIn(),
            exit = shrinkHorizontally(spring(dampingRatio = 0.82f, stiffness = 460f)) + fadeOut(),
        ) {
            val focusRequester = remember { FocusRequester() }
            LaunchedEffect(Unit) {
                delay(120)
                runCatching { focusRequester.requestFocus() }
            }
            Row(
                verticalAlignment = Alignment.CenterVertically,
                modifier = Modifier.width(210.dp),
            ) {
                Box(modifier = Modifier.weight(1f)) {
                    if (query.isEmpty()) {
                        Text(
                            text = "192.168.1.x:8080",
                            color = ObsidianColors.InkMuted,
                            fontSize = 13.sp,
                        )
                    }
                    BasicTextField(
                        value = query,
                        onValueChange = onQueryChange,
                        singleLine = true,
                        textStyle = TextStyle(
                            color = ObsidianColors.Ink,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                        ),
                        cursorBrush = SolidColor(ObsidianColors.Signal),
                        keyboardOptions = KeyboardOptions(
                            keyboardType = KeyboardType.Uri,
                            imeAction = ImeAction.Go,
                        ),
                        keyboardActions = KeyboardActions(onGo = { onSubmit() }),
                        modifier = Modifier
                            .fillMaxWidth()
                            .focusRequester(focusRequester),
                    )
                }
                if (query.isNotBlank()) {
                    IconButton(
                        onClick = {
                            haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                            onSubmit()
                        },
                        modifier = Modifier.size(32.dp),
                    ) {
                        Icon(
                            imageVector = Icons.AutoMirrored.Rounded.ArrowForward,
                            contentDescription = "Connect to IP",
                            tint = ObsidianColors.Ink,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                }
                IconButton(
                    onClick = {
                        haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                        onOpenQr()
                    },
                    modifier = Modifier.size(32.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.QrCodeScanner,
                        contentDescription = "Scan QR Code",
                        tint = ObsidianColors.Signal,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }
        }
    }
}

/**
 * 6. VELOCITY TILT FADER — Tactile hardware slider whose machined thumb tilts proportionally
 * to horizontal drag velocity (±5° clamped) with spring snap-back on release.
 */
@Composable
fun VelocityTiltFader(
    value: Float,
    valueRange: ClosedFloatingPointRange<Float>,
    onValueChange: (Float) -> Unit,
    modifier: Modifier = Modifier,
    centerZero: Boolean = false,
    accentColor: Color = ObsidianColors.Signal,
) {
    val scope = rememberCoroutineScope()
    val tiltDeg = remember { Animatable(0f) }
    val density = LocalDensity.current
    var trackWidthPx by remember { mutableFloatStateOf(1f) }
    val span = (valueRange.endInclusive - valueRange.start).coerceAtLeast(0.001f)
    val frac = ((value - valueRange.start) / span).coerceIn(0f, 1f)

    BoxWithConstraints(
        modifier = modifier
            .fillMaxWidth()
            .height(40.dp)
            .pointerInput(valueRange) {
                detectHorizontalDragGestures(
                    onDragEnd = {
                        scope.launch {
                            tiltDeg.animateTo(
                                0f,
                                spring(dampingRatio = 0.55f, stiffness = 420f),
                            )
                        }
                    },
                    onDragCancel = {
                        scope.launch {
                            tiltDeg.animateTo(0f, spring(dampingRatio = 0.6f, stiffness = 420f))
                        }
                    },
                    onHorizontalDrag = { change, dragAmount ->
                        change.consume()
                        val w = trackWidthPx.coerceAtLeast(1f)
                        val newFrac = (change.position.x / w).coerceIn(0f, 1f)
                        val newVal = valueRange.start + newFrac * span
                        onValueChange(newVal)
                        val targetTilt = (dragAmount * 0.45f).coerceIn(-6f, 6f)
                        scope.launch {
                            tiltDeg.snapTo(targetTilt)
                        }
                    },
                )
            },
        contentAlignment = Alignment.CenterStart,
    ) {
        val trackWidthDp = maxWidth
        trackWidthPx = with(density) { trackWidthDp.toPx() }
        val thumbSize = 22.dp
        val usableWidth = (trackWidthDp - thumbSize).coerceAtLeast(1.dp)
        val thumbX = usableWidth * frac

        // Recessed track well
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(8.dp)
                .clip(CircleShape)
                .background(ObsidianColors.Well)
                .border(1.dp, ObsidianColors.Hairline, CircleShape),
        ) {
            if (centerZero) {
                val zeroFrac = ((0f - valueRange.start) / span).coerceIn(0f, 1f)
                val startF = minOf(zeroFrac, frac)
                val endF = maxOf(zeroFrac, frac)
                Box(
                    modifier = Modifier
                        .fillMaxHeight()
                        .offset(x = trackWidthDp * startF)
                        .width(trackWidthDp * (endF - startF))
                        .background(accentColor),
                )
                // Center detent tick
                Box(
                    modifier = Modifier
                        .width(2.dp)
                        .fillMaxHeight()
                        .offset(x = trackWidthDp * zeroFrac)
                        .background(ObsidianColors.InkMuted),
                )
            } else {
                Box(
                    modifier = Modifier
                        .fillMaxHeight()
                        .fillMaxWidth(frac)
                        .background(accentColor),
                )
            }
        }

        // Velocity-tilted machined aluminum thumb
        Box(
            modifier = Modifier
                .offset { IntOffset(with(density) { thumbX.roundToPx() }, 0) }
                .size(width = thumbSize, height = 28.dp)
                .graphicsLayer {
                    rotationZ = tiltDeg.value
                }
                .clip(RoundedCornerShape(6.dp))
                .background(ObsidianColors.Ink)
                .border(1.dp, ObsidianColors.Chassis, RoundedCornerShape(6.dp)),
            contentAlignment = Alignment.Center,
        ) {
            Box(
                modifier = Modifier
                    .width(2.dp)
                    .height(12.dp)
                    .background(ObsidianColors.Chassis.copy(alpha = 0.7f)),
            )
        }
    }
}

/**
 * 7. SKELETON HANDOFF — Machined obsidian shimmer block that crossfades into discovered hosts.
 */
@Composable
fun MachinedSkeletonCard(modifier: Modifier = Modifier) {
    val infinite = rememberInfiniteTransition(label = "skeleton")
    val shimmer by infinite.animateFloat(
        initialValue = -0.3f,
        targetValue = 1.3f,
        animationSpec = infiniteRepeatable(
            animation = tween(1400, easing = FastOutSlowInEasing),
            repeatMode = RepeatMode.Restart,
        ),
        label = "shimmerX",
    )

    val brush = Brush.linearGradient(
        colors = listOf(
            ObsidianColors.Plate,
            ObsidianColors.PlateElevated,
            ObsidianColors.Plate,
        ),
        start = Offset(shimmer * 600f, 0f),
        end = Offset(shimmer * 600f + 260f, 120f),
    )

    Row(
        modifier = modifier
            .fillMaxWidth()
            .height(74.dp)
            .clip(RoundedCornerShape(14.dp))
            .background(brush)
            .border(1.dp, ObsidianColors.Hairline, RoundedCornerShape(14.dp))
            .padding(horizontal = 16.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(
            modifier = Modifier
                .size(36.dp)
                .clip(RoundedCornerShape(10.dp))
                .background(ObsidianColors.Control),
        )
        Spacer(Modifier.width(14.dp))
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Box(
                modifier = Modifier
                    .width(136.dp)
                    .height(12.dp)
                    .clip(CircleShape)
                    .background(ObsidianColors.Control),
            )
            Box(
                modifier = Modifier
                    .width(92.dp)
                    .height(9.dp)
                    .clip(CircleShape)
                    .background(ObsidianColors.Control.copy(alpha = 0.7f)),
            )
        }
    }
}
