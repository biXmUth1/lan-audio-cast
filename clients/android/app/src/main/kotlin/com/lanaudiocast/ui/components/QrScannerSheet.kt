package com.lanaudiocast.ui.components

import android.Manifest
import android.content.pm.PackageManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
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
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.MultiFormatReader
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.common.HybridBinarizer
import com.lanaudiocast.model.HostEndpoint
import com.lanaudiocast.model.HostUrlParser
import com.lanaudiocast.ui.theme.ObsidianColors
import java.nio.ByteBuffer
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

object YuvLuminanceExtractor {
    fun extractCompactLuminance(
        planeBuffer: ByteBuffer,
        width: Int,
        height: Int,
        rowStride: Int,
        pixelStride: Int,
        reusableOut: ByteArray? = null,
    ): ByteArray {
        val needed = width * height
        val out = if (reusableOut != null && reusableOut.size == needed) reusableOut else ByteArray(needed)
        val dup = planeBuffer.duplicate().apply { rewind() }
        if (rowStride == width && pixelStride == 1 && dup.remaining() >= needed) {
            dup.get(out, 0, needed)
            return out
        }
        val rowBuf = ByteArray(rowStride)
        var dstIdx = 0
        for (y in 0 until height) {
            val toRead = minOf(rowStride, dup.remaining())
            if (toRead <= 0) break
            dup.get(rowBuf, 0, toRead)
            if (pixelStride == 1) {
                val copyLen = minOf(width, toRead)
                System.arraycopy(rowBuf, 0, out, dstIdx, copyLen)
                dstIdx += width
            } else {
                for (x in 0 until width) {
                    val srcIdx = x * pixelStride
                    out[dstIdx++] = if (srcIdx < toRead) rowBuf[srcIdx] else 0
                }
            }
        }
        return out
    }
}

@Composable
fun QrScannerSheetContent(
    onHostScanned: (HostEndpoint) -> Unit,
    onDismiss: () -> Unit,
) {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    var hasCameraPerm by remember {
        mutableStateOf(
            ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) ==
                PackageManager.PERMISSION_GRANTED
        )
    }
    var scanHint by remember { mutableStateOf("Point at the QR code inside the desktop app") }

    val launcher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission(),
    ) { granted ->
        hasCameraPerm = granted
    }

    LaunchedEffect(Unit) {
        if (!hasCameraPerm) {
            launcher.launch(Manifest.permission.CAMERA)
        }
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(ObsidianColors.Plate)
            .padding(horizontal = 20.dp, vertical = 16.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                text = "Pair via QR code",
                color = ObsidianColors.Ink,
                fontSize = 18.sp,
                fontWeight = FontWeight.SemiBold,
            )
            IconButton(onClick = onDismiss) {
                Icon(
                    imageVector = Icons.Rounded.Close,
                    contentDescription = "Close scanner",
                    tint = ObsidianColors.InkMuted,
                )
            }
        }

        Spacer(Modifier.height(10.dp))

        if (!hasCameraPerm) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(14.dp))
                    .background(ObsidianColors.Well)
                    .border(1.dp, ObsidianColors.Hairline, RoundedCornerShape(14.dp))
                    .padding(24.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Text(
                    text = "Camera permission lets you scan the host QR code instantly.",
                    color = ObsidianColors.InkSecondary,
                    fontSize = 13.sp,
                )
                Spacer(Modifier.height(14.dp))
                Button(
                    onClick = { launcher.launch(Manifest.permission.CAMERA) },
                    colors = ButtonDefaults.buttonColors(
                        containerColor = ObsidianColors.Signal,
                        contentColor = ObsidianColors.Chassis,
                    ),
                ) {
                    Text("Allow camera", fontWeight = FontWeight.SemiBold)
                }
            }
        } else {
            val handled = remember { AtomicBoolean(false) }
            val executor = remember { Executors.newSingleThreadExecutor() }
            val reader = remember {
                MultiFormatReader().apply {
                    setHints(mapOf(DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE)))
                }
            }

            DisposableEffect(Unit) {
                onDispose { executor.shutdown() }
            }

            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(290.dp)
                    .clip(RoundedCornerShape(14.dp))
                    .background(ObsidianColors.Well)
                    .border(1.dp, ObsidianColors.HairlineStrong, RoundedCornerShape(14.dp)),
                contentAlignment = Alignment.Center,
            ) {
                AndroidView(
                    modifier = Modifier.fillMaxSize(),
                    factory = { ctx ->
                        val previewView = PreviewView(ctx)
                        val providerFuture = ProcessCameraProvider.getInstance(ctx)
                        providerFuture.addListener(
                            {
                                val provider = providerFuture.get()
                                val preview = Preview.Builder().build().also {
                                    it.surfaceProvider = previewView.surfaceProvider
                                }
                                val analysis = ImageAnalysis.Builder()
                                    .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                                    .build()
                                analysis.setAnalyzer(executor) { imageProxy ->
                                    try {
                                        if (!handled.get()) {
                                            val plane = imageProxy.planes[0]
                                            val bytes = YuvLuminanceExtractor.extractCompactLuminance(
                                                planeBuffer = plane.buffer,
                                                width = imageProxy.width,
                                                height = imageProxy.height,
                                                rowStride = plane.rowStride,
                                                pixelStride = plane.pixelStride,
                                            )
                                            val src = PlanarYUVLuminanceSource(
                                                bytes,
                                                imageProxy.width,
                                                imageProxy.height,
                                                0,
                                                0,
                                                imageProxy.width,
                                                imageProxy.height,
                                                false,
                                            )
                                            val bitmap = BinaryBitmap(HybridBinarizer(src))
                                            val decoded = runCatching { reader.decodeWithState(bitmap) }.getOrNull()
                                            if (decoded != null) {
                                                val parsed = HostUrlParser.parse(decoded.text)
                                                if (parsed != null && handled.compareAndSet(false, true)) {
                                                    previewView.post { onHostScanned(parsed) }
                                                } else {
                                                    previewView.post {
                                                        scanHint = "QR code is not a LAN Audio Cast address"
                                                    }
                                                }
                                            }
                                        }
                                    } finally {
                                        reader.reset()
                                        imageProxy.close()
                                    }
                                }
                                runCatching {
                                    provider.unbindAll()
                                    provider.bindToLifecycle(
                                        lifecycleOwner,
                                        CameraSelector.DEFAULT_BACK_CAMERA,
                                        preview,
                                        analysis,
                                    )
                                }
                            },
                            ContextCompat.getMainExecutor(ctx),
                        )
                        previewView
                    },
                )

                // Crisp hardware viewfinder reticle
                Box(
                    modifier = Modifier
                        .size(186.dp)
                        .border(2.dp, ObsidianColors.Signal, RoundedCornerShape(16.dp)),
                )
            }

            Spacer(Modifier.height(12.dp))
            Text(
                text = scanHint,
                color = ObsidianColors.InkMuted,
                fontSize = 12.sp,
            )
        }

        Spacer(Modifier.height(16.dp))
    }
}
