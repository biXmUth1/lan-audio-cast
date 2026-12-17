package com.lanaudiocast.data

import android.content.Context
import androidx.datastore.preferences.core.booleanPreferencesKey
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.stringPreferencesKey
import androidx.datastore.preferences.preferencesDataStore
import com.lanaudiocast.model.HostEndpoint
import com.lanaudiocast.model.StreamMode
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json

private val Context.dataStore by preferencesDataStore(name = "lan_audio_cast_prefs")

class HostRepository(private val context: Context) {
    private val json = Json { ignoreUnknownKeys = true }

    companion object {
        private val KEY_RECENT_HOSTS = stringPreferencesKey("recent_hosts_v1")
        private val KEY_DEVICE_OFFSETS = stringPreferencesKey("device_offsets_v1")
        private val KEY_AUTO_RECONNECT = booleanPreferencesKey("auto_reconnect_v1")
        private val KEY_AUTO_HW_COMP = booleanPreferencesKey("auto_hw_comp_v1")
        private val KEY_STREAM_MODE = stringPreferencesKey("stream_mode_v1")
        private val KEY_SKIPPED_UPDATE_TAG = stringPreferencesKey("skipped_update_tag_v1")
    }

    val recentHosts: Flow<List<HostEndpoint>> = context.dataStore.data.map { prefs ->
        val raw = prefs[KEY_RECENT_HOSTS] ?: return@map emptyList()
        runCatching { json.decodeFromString<List<HostEndpoint>>(raw) }
            .getOrDefault(emptyList())
            .map { it.copy(live = false, isRecentOnly = true) }
    }

    val autoReconnect: Flow<Boolean> = context.dataStore.data.map { it[KEY_AUTO_RECONNECT] ?: true }

    val autoHwComp: Flow<Boolean> = context.dataStore.data.map { it[KEY_AUTO_HW_COMP] ?: true }

    val streamMode: Flow<StreamMode> = context.dataStore.data.map { prefs ->
        when (prefs[KEY_STREAM_MODE]) {
            StreamMode.MP3_FALLBACK.name -> StreamMode.MP3_FALLBACK
            else -> StreamMode.SYNCED_NATIVE
        }
    }

    val skippedUpdateTag: Flow<String?> = context.dataStore.data.map { it[KEY_SKIPPED_UPDATE_TAG] }

    val deviceOffsets: Flow<Map<String, Int>> = context.dataStore.data.map { prefs ->
        val raw = prefs[KEY_DEVICE_OFFSETS] ?: return@map emptyMap()
        runCatching { json.decodeFromString<Map<String, Int>>(raw) }.getOrDefault(emptyMap())
    }

    suspend fun rememberHost(host: HostEndpoint) {
        context.dataStore.edit { prefs ->
            val existing = prefs[KEY_RECENT_HOSTS]
                ?.let { runCatching { json.decodeFromString<List<HostEndpoint>>(it) }.getOrNull() }
                .orEmpty()
                .filterNot { it.addressKey == host.addressKey }

            val updated = (listOf(host.copy(isRecentOnly = true, live = false)) + existing).take(8)
            prefs[KEY_RECENT_HOSTS] = json.encodeToString(updated)
        }
    }

    suspend fun forgetHost(addressKey: String) {
        context.dataStore.edit { prefs ->
            val existing = prefs[KEY_RECENT_HOSTS]
                ?.let { runCatching { json.decodeFromString<List<HostEndpoint>>(it) }.getOrNull() }
                .orEmpty()
                .filterNot { it.addressKey == addressKey }
            prefs[KEY_RECENT_HOSTS] = json.encodeToString(existing)
        }
    }

    suspend fun getOffsetForDevice(deviceKey: String): Int {
        return deviceOffsets.first()[deviceKey] ?: 0
    }

    suspend fun saveOffsetForDevice(deviceKey: String, offsetMs: Int) {
        context.dataStore.edit { prefs ->
            val existing = prefs[KEY_DEVICE_OFFSETS]
                ?.let { runCatching { json.decodeFromString<Map<String, Int>>(it) }.getOrNull() }
                .orEmpty()
                .toMutableMap()
            existing[deviceKey] = offsetMs.coerceIn(-250, 250)
            prefs[KEY_DEVICE_OFFSETS] = json.encodeToString(existing)
        }
    }

    suspend fun clearAllOffsets() {
        context.dataStore.edit { prefs ->
            prefs.remove(KEY_DEVICE_OFFSETS)
        }
    }

    suspend fun setAutoReconnect(enabled: Boolean) {
        context.dataStore.edit { it[KEY_AUTO_RECONNECT] = enabled }
    }

    suspend fun setAutoHwComp(enabled: Boolean) {
        context.dataStore.edit { it[KEY_AUTO_HW_COMP] = enabled }
    }

    suspend fun setStreamMode(mode: StreamMode) {
        context.dataStore.edit { it[KEY_STREAM_MODE] = mode.name }
    }

    suspend fun setSkippedUpdateTag(tag: String?) {
        context.dataStore.edit { prefs ->
            if (tag.isNullOrBlank()) prefs.remove(KEY_SKIPPED_UPDATE_TAG)
            else prefs[KEY_SKIPPED_UPDATE_TAG] = tag
        }
    }
}
