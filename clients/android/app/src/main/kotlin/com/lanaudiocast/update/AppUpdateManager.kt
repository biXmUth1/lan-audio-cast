package com.lanaudiocast.update

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.provider.Settings
import androidx.core.content.FileProvider
import androidx.core.net.toUri
import com.lanaudiocast.BuildConfig
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import okhttp3.OkHttpClient
import okhttp3.Request
import java.io.File
import java.util.concurrent.TimeUnit

@Serializable
data class GitHubAssetDto(
    val name: String = "",
    val size: Long = 0L,
    val browser_download_url: String = "",
)

@Serializable
data class GitHubReleaseDto(
    val tag_name: String = "",
    val name: String = "",
    val body: String = "",
    val html_url: String = "",
    val draft: Boolean = false,
    val prerelease: Boolean = false,
    val assets: List<GitHubAssetDto> = emptyList(),
)

data class AppReleaseInfo(
    val version: String,
    val tagName: String,
    val releaseNotes: String,
    val htmlUrl: String,
    val apkDownloadUrl: String,
    val apkFileName: String,
    val apkSizeBytes: Long,
)

sealed interface UpdateUiState {
    data object Idle : UpdateUiState
    data object Checking : UpdateUiState
    data object UpToDate : UpdateUiState
    data class Available(val release: AppReleaseInfo) : UpdateUiState
    data class Downloading(
        val release: AppReleaseInfo,
        val progress: Float,
        val downloadedMb: Float,
        val totalMb: Float,
    ) : UpdateUiState
    data class ReadyToInstall(val release: AppReleaseInfo, val apkFile: File) : UpdateUiState
    data class NeedsInstallPermission(val release: AppReleaseInfo, val apkFile: File) : UpdateUiState
    data class Error(val message: String, val release: AppReleaseInfo? = null) : UpdateUiState
}

object SemVer {
    data class Parsed(val major: Int, val minor: Int, val patch: Int) : Comparable<Parsed> {
        override fun compareTo(other: Parsed): Int {
            if (major != other.major) return major.compareTo(other.major)
            if (minor != other.minor) return minor.compareTo(other.minor)
            return patch.compareTo(other.patch)
        }
    }

    fun parse(raw: String): Parsed? {
        val cleaned = raw.trim().removePrefix("v").removePrefix("V")
            .substringBefore("-")
            .substringBefore("+")
        val parts = cleaned.split(".")
        if (parts.isEmpty()) return null
        val major = parts.getOrNull(0)?.toIntOrNull() ?: return null
        val minor = parts.getOrNull(1)?.toIntOrNull() ?: 0
        val patch = parts.getOrNull(2)?.toIntOrNull() ?: 0
        return Parsed(major, minor, patch)
    }

    fun isNewer(currentVersion: String, candidateTag: String): Boolean {
        val cur = parse(currentVersion) ?: return false
        val cand = parse(candidateTag) ?: return false
        return cand > cur
    }
}

object GitHubReleaseParser {
    private val json = Json { ignoreUnknownKeys = true }

    fun parseLatestApkRelease(bodyJson: String, currentVersion: String): AppReleaseInfo? {
        val dto = runCatching { json.decodeFromString<GitHubReleaseDto>(bodyJson) }.getOrNull()
            ?: return null
        if (dto.draft || dto.prerelease) return null
        if (!SemVer.isNewer(currentVersion, dto.tag_name)) return null

        val apkAsset = dto.assets.firstOrNull {
            val url = it.browser_download_url.trim()
            it.name.endsWith(".apk", ignoreCase = true) &&
                url.startsWith("https://", ignoreCase = true)
        } ?: return null

        val safeFileName = File(apkAsset.name).name
            .replace(Regex("[^A-Za-z0-9._-]"), "_")
            .ifBlank { "lan-audio-cast-update.apk" }
        val safeHtmlUrl = dto.html_url.trim().takeIf {
            it.startsWith("https://", ignoreCase = true)
        }.orEmpty()

        return AppReleaseInfo(
            version = dto.tag_name.trim().removePrefix("v").removePrefix("V"),
            tagName = dto.tag_name,
            releaseNotes = dto.body.trim().ifEmpty { "Performance, stability, and sync improvements." },
            htmlUrl = safeHtmlUrl,
            apkDownloadUrl = apkAsset.browser_download_url.trim(),
            apkFileName = safeFileName,
            apkSizeBytes = apkAsset.size,
        )
    }
}

class AppUpdateManager(private val context: Context) {
    companion object {
        private const val LATEST_RELEASE_URL =
            "https://api.github.com/repos/biXmUth1/lan-audio-cast/releases/latest"
        private const val CHECK_COOLDOWN_MS = 3 * 60 * 60 * 1000L
    }

    private val client = OkHttpClient.Builder()
        .connectTimeout(6, TimeUnit.SECONDS)
        .readTimeout(20, TimeUnit.SECONDS)
        .build()

    private val _state = MutableStateFlow<UpdateUiState>(UpdateUiState.Idle)
    val state: StateFlow<UpdateUiState> = _state.asStateFlow()

    private val opMutex = Mutex()
    @Volatile
    private var lastCheckedAtMs = 0L
    @Volatile
    private var forceSurfaceResult = false

    fun currentVersionName(): String = BuildConfig.VERSION_NAME

    suspend fun checkForUpdates(force: Boolean = false) {
        if (force) {
            forceSurfaceResult = true
        }
        val now = System.currentTimeMillis()
        if (!force && now - lastCheckedAtMs < CHECK_COOLDOWN_MS && _state.value !is UpdateUiState.Error) {
            return
        }
        if (_state.value is UpdateUiState.Downloading) return
        if (!opMutex.tryLock()) return
        try {
            _state.value = UpdateUiState.Checking
            val result = withContext(Dispatchers.IO) {
                runCatching {
                    val req = Request.Builder()
                        .url(LATEST_RELEASE_URL)
                        .header("Accept", "application/vnd.github+json")
                        .header("User-Agent", "LanAudioCast-Android/${BuildConfig.VERSION_NAME}")
                        .build()
                    client.newCall(req).execute().use { resp ->
                        check(resp.request.url.isHttps) { "Refusing non-HTTPS update metadata response" }
                        if (!resp.isSuccessful) {
                            if (resp.code == 404) return@runCatching null // No releases published yet
                            throw IllegalStateException("GitHub API HTTP ${resp.code}")
                        }
                        val body = resp.body?.string() ?: throw IllegalStateException("Empty release body")
                        GitHubReleaseParser.parseLatestApkRelease(body, BuildConfig.VERSION_NAME)
                    }
                }
            }
            lastCheckedAtMs = System.currentTimeMillis()
            val surfaceError = force || forceSurfaceResult
            forceSurfaceResult = false
            result.fold(
                onSuccess = { release ->
                    _state.value = if (release != null) {
                        UpdateUiState.Available(release)
                    } else {
                        UpdateUiState.UpToDate
                    }
                },
                onFailure = { err ->
                    _state.value = if (surfaceError) {
                        UpdateUiState.Error(err.message ?: "Could not check GitHub Releases")
                    } else {
                        UpdateUiState.Idle
                    }
                },
            )
        } finally {
            forceSurfaceResult = false
            opMutex.unlock()
        }
    }

    suspend fun downloadAndInstall(release: AppReleaseInfo) {
        if (!release.apkDownloadUrl.startsWith("https://", ignoreCase = true)) {
            _state.value = UpdateUiState.Error("Blocked non-HTTPS APK download URL", release)
            return
        }
        if (!opMutex.tryLock()) return
        try {
            val updatesDir = File(context.cacheDir, "updates").apply { mkdirs() }
            val safeFileName = File(release.apkFileName).name
                .replace(Regex("[^A-Za-z0-9._-]"), "_")
                .ifBlank { "lan-audio-cast-update.apk" }
            // Remove stale APK files before downloading
            updatesDir.listFiles()?.forEach { file ->
                if (file.name != safeFileName) {
                    runCatching { file.delete() }
                }
            }
            val destFile = File(updatesDir, safeFileName)
            _state.value = UpdateUiState.Downloading(
                release = release,
                progress = 0f,
                downloadedMb = 0f,
                totalMb = (release.apkSizeBytes / (1024f * 1024f)).coerceAtLeast(0f),
            )

            val dlResult = withContext(Dispatchers.IO) {
                runCatching {
                    val req = Request.Builder()
                        .url(release.apkDownloadUrl)
                        .header("User-Agent", "LanAudioCast-Android/${BuildConfig.VERSION_NAME}")
                        .build()
                    client.newCall(req).execute().use { resp ->
                        check(resp.request.url.isHttps) { "Blocked non-HTTPS redirect during APK download" }
                        if (!resp.isSuccessful) {
                            throw IllegalStateException("Download failed (HTTP ${resp.code})")
                        }
                        val body = resp.body ?: throw IllegalStateException("Empty APK stream")
                        val total = body.contentLength().takeIf { it > 0 } ?: release.apkSizeBytes.coerceAtLeast(1L)
                        val tmpFile = File(updatesDir, "$safeFileName.part")
                        body.byteStream().use { input ->
                            tmpFile.outputStream().use { output ->
                                val buf = ByteArray(16 * 1024)
                                var downloaded = 0L
                                var lastUiAt = 0L
                                while (true) {
                                    val read = input.read(buf)
                                    if (read < 0) break
                                    output.write(buf, 0, read)
                                    downloaded += read
                                    val now = System.currentTimeMillis()
                                    if (now - lastUiAt >= 80L || downloaded >= total) {
                                        lastUiAt = now
                                        _state.value = UpdateUiState.Downloading(
                                            release = release,
                                            progress = (downloaded.toFloat() / total.toFloat()).coerceIn(0f, 1f),
                                            downloadedMb = downloaded / (1024f * 1024f),
                                            totalMb = total / (1024f * 1024f),
                                        )
                                    }
                                }
                            }
                        }
                        if (!tmpFile.renameTo(destFile)) {
                            tmpFile.copyTo(destFile, overwrite = true)
                            tmpFile.delete()
                        }
                        verifyApkArchive(destFile)
                    }
                }
            }

            dlResult.fold(
                onSuccess = {
                    if (canInstallPackages()) {
                        _state.value = UpdateUiState.ReadyToInstall(release, destFile)
                        launchInstaller(destFile)
                    } else {
                        _state.value = UpdateUiState.NeedsInstallPermission(release, destFile)
                    }
                },
                onFailure = { err ->
                    runCatching { destFile.delete() }
                    _state.value = UpdateUiState.Error(
                        message = err.message ?: "APK download failed",
                        release = release,
                    )
                },
            )
        } finally {
            opMutex.unlock()
        }
    }

    fun canInstallPackages(): Boolean =
        context.packageManager.canRequestPackageInstalls()

    fun buildInstallPermissionIntent(): Intent =
        Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES).apply {
            data = "package:${context.packageName}".toUri()
        }

    fun resumePendingInstallIfPermitted() {
        val st = _state.value
        if (st is UpdateUiState.NeedsInstallPermission && canInstallPackages()) {
            _state.value = UpdateUiState.ReadyToInstall(st.release, st.apkFile)
            launchInstaller(st.apkFile)
        }
    }

    fun launchInstaller(apkFile: File) {
        val currentRel = when (val st = _state.value) {
            is UpdateUiState.ReadyToInstall -> st.release
            is UpdateUiState.NeedsInstallPermission -> st.release
            is UpdateUiState.Available -> st.release
            is UpdateUiState.Error -> st.release
            else -> null
        }
        if (!apkFile.exists()) {
            _state.value = UpdateUiState.Error("Downloaded APK file is no longer in cache", currentRel)
            return
        }
        runCatching {
            val uri = FileProvider.getUriForFile(
                context,
                "${context.packageName}.fileprovider",
                apkFile,
            )
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, "application/vnd.android.package-archive")
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            context.startActivity(intent)
        }.onFailure { err ->
            _state.value = UpdateUiState.Error(
                message = "Could not open Android installer: ${err.message ?: err.javaClass.simpleName}",
                release = currentRel,
            )
        }
    }

    private fun verifyApkArchive(apkFile: File) {
        val info = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            context.packageManager.getPackageArchiveInfo(
                apkFile.absolutePath,
                PackageManager.PackageInfoFlags.of(0L),
            )
        } else {
            @Suppress("DEPRECATION")
            context.packageManager.getPackageArchiveInfo(apkFile.absolutePath, 0)
        } ?: throw IllegalStateException("Downloaded file is not a valid Android APK")

        if (info.packageName != context.packageName) {
            throw IllegalStateException("Unexpected APK package: ${info.packageName}")
        }
    }
}
