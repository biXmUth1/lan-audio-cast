package com.lanaudiocast.audio

import android.content.Context
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import com.lanaudiocast.model.AudioRouteInfo
import com.lanaudiocast.model.OutputRouteType
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * Monitors active physical audio output routing (Bluetooth A2DP/LE, USB DAC, Wired, Speaker)
 * via Android's AudioDeviceCallback so clock anchoring and per-device calibration update instantly.
 */
class HardwareRouteMonitor(
    context: Context,
    private val onRouteChanged: (AudioRouteInfo) -> Unit,
) {
    private val audioManager = context.getSystemService(Context.AUDIO_SERVICE) as AudioManager
    private val _route = MutableStateFlow(resolveCurrentRoute())
    val route: StateFlow<AudioRouteInfo> = _route.asStateFlow()

    private val callback = object : AudioDeviceCallback() {
        override fun onAudioDevicesAdded(addedDevices: Array<out AudioDeviceInfo>?) {
            refresh()
        }

        override fun onAudioDevicesRemoved(removedDevices: Array<out AudioDeviceInfo>?) {
            refresh()
        }
    }

    private var registered = false

    fun start() {
        if (registered) return
        registered = true
        audioManager.registerAudioDeviceCallback(callback, Handler(Looper.getMainLooper()))
        refresh()
    }

    fun stop() {
        if (!registered) return
        registered = false
        audioManager.unregisterAudioDeviceCallback(callback)
    }

    fun refresh() {
        val resolved = resolveCurrentRoute()
        if (resolved != _route.value) {
            _route.value = resolved
            onRouteChanged(resolved)
        }
    }

    private fun resolveCurrentRoute(): AudioRouteInfo {
        val outputs = audioManager.getDevices(AudioManager.GET_DEVICES_OUTPUTS)
        // Prefer external active sinks in Android's routing priority order
        val btDevice = outputs.firstOrNull { d ->
            d.type == AudioDeviceInfo.TYPE_BLUETOOTH_A2DP ||
                (Build.VERSION.SDK_INT >= 31 && d.type == AudioDeviceInfo.TYPE_BLE_HEADSET) ||
                (Build.VERSION.SDK_INT >= 31 && d.type == AudioDeviceInfo.TYPE_BLE_SPEAKER)
        }
        if (btDevice != null) {
            val label = btDevice.productName?.toString()?.trim().takeUnless { it.isNullOrEmpty() }
                ?: "Bluetooth audio"
            return AudioRouteInfo(
                type = OutputRouteType.BLUETOOTH,
                name = label,
                deviceKey = "bt:${label.lowercase()}",
            )
        }

        val usbDevice = outputs.firstOrNull { d ->
            d.type == AudioDeviceInfo.TYPE_USB_HEADSET || d.type == AudioDeviceInfo.TYPE_USB_DEVICE
        }
        if (usbDevice != null) {
            val label = usbDevice.productName?.toString()?.trim().takeUnless { it.isNullOrEmpty() }
                ?: "USB audio DAC"
            return AudioRouteInfo(
                type = OutputRouteType.USB,
                name = label,
                deviceKey = "usb:${label.lowercase()}",
            )
        }

        val wiredDevice = outputs.firstOrNull { d ->
            d.type == AudioDeviceInfo.TYPE_WIRED_HEADSET || d.type == AudioDeviceInfo.TYPE_WIRED_HEADPHONES
        }
        if (wiredDevice != null) {
            return AudioRouteInfo(
                type = OutputRouteType.WIRED,
                name = "Wired headphones",
                deviceKey = "wired:jack",
            )
        }

        return AudioRouteInfo(
            type = OutputRouteType.SPEAKER,
            name = "Phone speaker",
            deviceKey = "speaker:builtin",
        )
    }
}
