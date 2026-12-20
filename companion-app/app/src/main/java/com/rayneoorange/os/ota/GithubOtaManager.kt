package com.rayneoorange.os.ota

import android.content.Context
import com.rayneoorange.os.ble.SafeOtaValidator
import com.rayneoorange.os.protocol.ParsedBootStatus
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest
import java.util.Locale
import java.util.zip.CRC32

data class FastPayloadArtifact(
    val fileName: String,
    val url: String,
    val size: Long,
    val crc32: Long?,
    val sha256: String?,
)

data class DualBundleArtifact(
    val fileName: String,
    val url: String,
    val size: Long,
    val md5: String,
    val otaInfoUrl: String?,
    val otaInfoJson: String?,
)

data class CompanionApkArtifact(
    val fileName: String,
    val url: String,
    val size: Long,
    val sha256: String?,
)

data class ReleaseManifest(
    val version: String,
    val tag: String,
    val publishedAt: String,
    val changelog: String,
    val minMuxVersion: Int,
    val fastPayload: FastPayloadArtifact?,
    val dualBundle: DualBundleArtifact?,
    val companionApk: CompanionApkArtifact?,
)

enum class GlassesOsKind {
    UNKNOWN,
    STOCK_STRIX,
    RAYNEO_ORANGE,
}

sealed interface OtaCheckState {
    data object Idle : OtaCheckState
    data object Checking : OtaCheckState
    data class Available(
        val manifest: ReleaseManifest,
        val localFirmwareVersion: String?,
        val firmwareUpdateAvailable: Boolean,
        val appUpdateAvailable: Boolean,
    ) : OtaCheckState

    data class Error(val message: String) : OtaCheckState
}

data class OtaDownloadState(
    val active: Boolean = false,
    val label: String = "",
    val downloadedBytes: Long = 0L,
    val totalBytes: Long = 0L,
    val statusText: String = "",
    val error: String? = null,
) {
    val fraction: Float
        get() = if (totalBytes > 0L) (downloadedBytes.toFloat() / totalBytes.toFloat()).coerceIn(0f, 1f) else 0f
}

object OtaVersionComparator {
    private val SEMVER_REGEX = Regex("""(\d+)\.(\d+)\.(\d+)""")

    fun parseSemver(raw: String?): Triple<Int, Int, Int>? {
        if (raw.isNullOrBlank()) return null
        val m = SEMVER_REGEX.find(raw) ?: return null
        val major = m.groupValues[1].toIntOrNull() ?: return null
        val minor = m.groupValues[2].toIntOrNull() ?: return null
        val patch = m.groupValues[3].toIntOrNull() ?: return null
        return Triple(major, minor, patch)
    }

    /**
     * Returns `< 0` if [localVersion] is older than [remoteVersion], `0` if equal, `> 0` if newer.
     * If [localVersion] has no parseable semver (e.g. dev build), returns `-1` so update is offered.
     */
    fun compare(localVersion: String?, remoteVersion: String): Int {
        val remote = parseSemver(remoteVersion) ?: return 0
        val local = parseSemver(localVersion) ?: return -1
        if (local.first != remote.first) return local.first.compareTo(remote.first)
        if (local.second != remote.second) return local.second.compareTo(remote.second)
        return local.third.compareTo(remote.third)
    }

    fun isNewer(localVersion: String?, remoteVersion: String): Boolean =
        compare(localVersion, remoteVersion) < 0
}

object GlassesOsDetector {
    fun classify(
        deviceName: String?,
        bootStatus: ParsedBootStatus?,
        preflightOsVersion: String?,
    ): GlassesOsKind {
        if (bootStatus != null && (bootStatus.fastOta || bootStatus.os.contains("RayNeoOrange", ignoreCase = true))) {
            return GlassesOsKind.RAYNEO_ORANGE
        }
        val name = deviceName.orEmpty()
        if (name.contains("RayNeoOrange", ignoreCase = true) || name.contains("OrangeOS", ignoreCase = true)) {
            return GlassesOsKind.RAYNEO_ORANGE
        }
        val preOs = preflightOsVersion.orEmpty()
        if (preOs.contains("RayNeoOrange", ignoreCase = true)) {
            return GlassesOsKind.RAYNEO_ORANGE
        }
        if (preOs.isNotBlank() ||
            name.contains("RayNeo", ignoreCase = true) ||
            name.contains("X3", ignoreCase = true) ||
            name.contains("Strix", ignoreCase = true)
        ) {
            return GlassesOsKind.STOCK_STRIX
        }
        return GlassesOsKind.UNKNOWN
    }
}

object ReleaseManifestParser {
    const val DEFAULT_MANIFEST_URL: String =
        "https://github.com/std-microblock/RayNeoOrange/releases/latest/download/manifest.json"

    fun applyMirror(url: String, mirrorPrefix: String): String {
        val trimmed = mirrorPrefix.trim()
        if (trimmed.isEmpty()) return url
        if (!url.startsWith("https://github.com/")) return url
        val normalizedPrefix = if (trimmed.endsWith("/")) trimmed else "$trimmed/"
        return normalizedPrefix + url
    }

    fun parse(jsonText: String): ReleaseManifest {
        val obj = JSONObject(jsonText.trim())
        val version = obj.optString("version", "").trim()
        require(version.isNotEmpty()) { "manifest.json missing 'version'" }

        val tag = obj.optString("tag", "v$version").trim().ifEmpty { "v$version" }
        val publishedAt = obj.optString("publishedAt", "").trim()
        val changelog = obj.optString("changelog", "").trim()
        val minMuxVersion = obj.optInt("minMuxVersion", 1)

        val fastPayload = obj.optJSONObject("fastPayload")?.let { fp ->
            val url = fp.optString("url", "").trim()
            if (url.isEmpty()) {
                null
            } else {
                FastPayloadArtifact(
                    fileName = fp.optString("fileName", SafeOtaValidator.FAST_PAYLOAD_FILENAME)
                        .ifBlank { SafeOtaValidator.FAST_PAYLOAD_FILENAME },
                    url = url,
                    size = fp.optLong("size", 0L),
                    crc32 = parseHexOrLong(fp.opt("crc32")),
                    sha256 = fp.optString("sha256", "").trim().takeIf { it.isNotEmpty() },
                )
            }
        }

        val dualBundle = obj.optJSONObject("dualBundle")?.let { db ->
            val url = db.optString("url", "").trim()
            if (url.isEmpty()) {
                null
            } else {
                val embeddedOtaInfo = db.optJSONArray("otaInfo")?.toString()
                DualBundleArtifact(
                    fileName = db.optString("fileName", SafeOtaValidator.ALLOWED_AP_FILENAME)
                        .ifBlank { SafeOtaValidator.ALLOWED_AP_FILENAME },
                    url = url,
                    size = db.optLong("size", 0L),
                    md5 = db.optString("md5", "").trim(),
                    otaInfoUrl = db.optString("otaInfoUrl", "").trim().takeIf { it.isNotEmpty() },
                    otaInfoJson = embeddedOtaInfo,
                )
            }
        }

        val companionApk = obj.optJSONObject("companionApk")?.let { apk ->
            val url = apk.optString("url", "").trim()
            if (url.isEmpty()) {
                null
            } else {
                CompanionApkArtifact(
                    fileName = apk.optString("fileName", "RayNeoOrange-companion.apk")
                        .ifBlank { "RayNeoOrange-companion.apk" },
                    url = url,
                    size = apk.optLong("size", 0L),
                    sha256 = apk.optString("sha256", "").trim().takeIf { it.isNotEmpty() },
                )
            }
        }

        return ReleaseManifest(
            version = version,
            tag = tag,
            publishedAt = publishedAt,
            changelog = changelog,
            minMuxVersion = minMuxVersion,
            fastPayload = fastPayload,
            dualBundle = dualBundle,
            companionApk = companionApk,
        )
    }

    private fun parseHexOrLong(value: Any?): Long? = when (value) {
        is Number -> value.toLong()
        is String -> {
            val s = value.trim()
            when {
                s.isEmpty() -> null
                s.startsWith("0x", ignoreCase = true) -> s.substring(2).toLongOrNull(16)
                else -> s.toLongOrNull() ?: s.toLongOrNull(16)
            }
        }
        else -> null
    }
}

class GithubOtaManager(
    private val context: Context,
    private val currentAppVersion: String,
    private val onLog: (String) -> Unit,
) {
    private val _checkState = MutableStateFlow<OtaCheckState>(OtaCheckState.Idle)
    val checkState: StateFlow<OtaCheckState> = _checkState.asStateFlow()

    private val _downloadState = MutableStateFlow(OtaDownloadState())
    val downloadState: StateFlow<OtaDownloadState> = _downloadState.asStateFlow()

    private val _latestManifest = MutableStateFlow<ReleaseManifest?>(null)
    val latestManifest: StateFlow<ReleaseManifest?> = _latestManifest.asStateFlow()

    fun otaDirectory(): File =
        File(context.getExternalFilesDir(null), "ota").apply { mkdirs() }

    suspend fun checkForUpdates(
        localFirmwareVersion: String?,
        mirrorPrefix: String = "",
        manifestUrl: String = ReleaseManifestParser.DEFAULT_MANIFEST_URL,
    ): Result<ReleaseManifest> = withContext(Dispatchers.IO) {
        _checkState.value = OtaCheckState.Checking
        val resolvedUrl = ReleaseManifestParser.applyMirror(manifestUrl, mirrorPrefix)
        onLog("OTA: Checking manifest from $resolvedUrl")
        runCatching {
            val json = fetchTextFollowingRedirects(resolvedUrl)
            val manifest = ReleaseManifestParser.parse(json)
            val fwUpdate = OtaVersionComparator.isNewer(localFirmwareVersion, manifest.version)
            val appUpdate = OtaVersionComparator.isNewer(currentAppVersion, manifest.version)
            _latestManifest.value = manifest
            _checkState.value = OtaCheckState.Available(
                manifest = manifest,
                localFirmwareVersion = localFirmwareVersion,
                firmwareUpdateAvailable = fwUpdate,
                appUpdateAvailable = appUpdate,
            )
            onLog(
                "OTA: Remote ${manifest.tag} (fwLocal=${localFirmwareVersion ?: "unknown"}, " +
                    "fwUpdate=$fwUpdate, appUpdate=$appUpdate)",
            )
            manifest
        }.onFailure { err ->
            val msg = err.message ?: err.javaClass.simpleName
            _checkState.value = OtaCheckState.Error(msg)
            onLog("[ERR] OTA manifest check failed: $msg")
        }
    }

    suspend fun downloadFastPayload(
        manifest: ReleaseManifest,
        mirrorPrefix: String = "",
    ): Result<SafeOtaValidator.ValidatedFastPayload> = withContext(Dispatchers.IO) {
        val artifact = manifest.fastPayload
            ?: return@withContext Result.failure(IllegalStateException("Release ${manifest.tag} 不包含 fastPayload"))
        val dir = otaDirectory()
        val targetFile = File(dir, SafeOtaValidator.FAST_PAYLOAD_FILENAME)
        val tmpFile = File(dir, "${SafeOtaValidator.FAST_PAYLOAD_FILENAME}.part")
        val resolvedUrl = ReleaseManifestParser.applyMirror(artifact.url, mirrorPrefix)

        runCatching {
            _downloadState.value = OtaDownloadState(
                active = true,
                label = "Fast OTA ${manifest.tag}",
                totalBytes = artifact.size,
                statusText = "正在下载 ${artifact.fileName}...",
            )
            downloadToFile(resolvedUrl, tmpFile, artifact.size, "Fast OTA ${manifest.tag}")

            _downloadState.value = _downloadState.value.copy(statusText = "正在校验固件完整性...")
            val bytes = tmpFile.readBytes()
            if (artifact.size > 0L && bytes.size.toLong() != artifact.size) {
                throw IOException("文件大小不匹配: 实际 ${bytes.size} B, 期望 ${artifact.size} B")
            }
            artifact.sha256?.let { expectedSha ->
                val actualSha = sha256Hex(bytes)
                if (!actualSha.equals(expectedSha, ignoreCase = true)) {
                    throw IOException("SHA-256 校验失败: $actualSha != $expectedSha")
                }
            }

            if (targetFile.exists()) targetFile.delete()
            if (!tmpFile.renameTo(targetFile)) {
                tmpFile.copyTo(targetFile, overwrite = true)
                tmpFile.delete()
            }

            val validated = SafeOtaValidator.validateFastRustPayload(targetFile)
            artifact.crc32?.let { expectedCrc ->
                if (validated.crc32 != expectedCrc) {
                    throw IOException(
                        "CRC32 校验失败: 0x${validated.crc32.toString(16)} != 0x${expectedCrc.toString(16)}",
                    )
                }
            }
            onLog("OTA: Fast payload downloaded & verified (${validated.bytes.size} B, sha256=${validated.sha256Hex.take(12)})")
            _downloadState.value = OtaDownloadState(
                active = false,
                label = "Fast OTA ${manifest.tag}",
                downloadedBytes = validated.bytes.size.toLong(),
                totalBytes = validated.bytes.size.toLong(),
                statusText = "校验通过，准备刷写",
            )
            validated
        }.onFailure { err ->
            tmpFile.delete()
            val msg = err.message ?: err.javaClass.simpleName
            _downloadState.value = OtaDownloadState(active = false, error = msg, statusText = "下载失败: $msg")
            onLog("[ERR] Fast payload download failed: $msg")
        }
    }

    suspend fun downloadDualBundle(
        manifest: ReleaseManifest,
        mirrorPrefix: String = "",
    ): Result<SafeOtaValidator.ValidationReport> = withContext(Dispatchers.IO) {
        val artifact = manifest.dualBundle
            ?: return@withContext Result.failure(IllegalStateException("Release ${manifest.tag} 不包含 dualBundle"))
        val dir = otaDirectory()
        val apFile = File(dir, SafeOtaValidator.ALLOWED_AP_FILENAME)
        val apTmp = File(dir, "${SafeOtaValidator.ALLOWED_AP_FILENAME}.part")
        val infoFile = File(dir, SafeOtaValidator.MANIFEST_FILENAME)
        val resolvedApUrl = ReleaseManifestParser.applyMirror(artifact.url, mirrorPrefix)

        runCatching {
            _downloadState.value = OtaDownloadState(
                active = true,
                label = "双系统固件 ${manifest.tag}",
                totalBytes = artifact.size,
                statusText = "正在下载 ${artifact.fileName} (~10.4 MB)...",
            )
            downloadToFile(resolvedApUrl, apTmp, artifact.size, "双系统固件 ${manifest.tag}")

            _downloadState.value = _downloadState.value.copy(statusText = "正在写入 OtaFileInfo.json...")
            val otaInfoText = when {
                !artifact.otaInfoJson.isNullOrBlank() -> artifact.otaInfoJson
                !artifact.otaInfoUrl.isNullOrBlank() ->
                    fetchTextFollowingRedirects(ReleaseManifestParser.applyMirror(artifact.otaInfoUrl, mirrorPrefix))
                else -> JSONArray().put(
                    JSONObject()
                        .put("Name", SafeOtaValidator.ALLOWED_AP_FILENAME)
                        .put("Size", apTmp.length())
                        .put("Md5", artifact.md5)
                        .put("BurnMode", SafeOtaValidator.REQUIRED_BURN_MODE)
                        .put("BurnAddr", "0"),
                ).toString(2)
            }
            infoFile.writeText(otaInfoText, Charsets.UTF_8)

            if (apFile.exists()) apFile.delete()
            if (!apTmp.renameTo(apFile)) {
                apTmp.copyTo(apFile, overwrite = true)
                apTmp.delete()
            }

            _downloadState.value = _downloadState.value.copy(statusText = "正在执行 SafeOtaValidator 安全校验...")
            val report = SafeOtaValidator.validateFolder(dir)
            if (!report.valid || report.bundle == null) {
                throw IOException("安全校验未通过: ${report.failureSummary()}")
            }
            if (!report.bundle.isDualPayloadMux10813) {
                throw IOException("非双系统 1.0.8.13 Dual-Payload 镜像，已拦截")
            }

            onLog("OTA: Dual bundle downloaded & verified (${apFile.length()} B, md5=${report.bundle.entry.md5})")
            _downloadState.value = OtaDownloadState(
                active = false,
                label = "双系统固件 ${manifest.tag}",
                downloadedBytes = apFile.length(),
                totalBytes = apFile.length(),
                statusText = "安全校验通过，可刷入双系统",
            )
            report
        }.onFailure { err ->
            apTmp.delete()
            val msg = err.message ?: err.javaClass.simpleName
            _downloadState.value = OtaDownloadState(active = false, error = msg, statusText = "下载失败: $msg")
            onLog("[ERR] Dual bundle download failed: $msg")
        }
    }

    private fun openConnectionFollowingRedirects(urlString: String): HttpURLConnection {
        var currentUrl = urlString
        var redirects = 0
        while (redirects < 6) {
            val conn = (URL(currentUrl).openConnection() as HttpURLConnection).apply {
                instanceFollowRedirects = false
                connectTimeout = 15_000
                readTimeout = 30_000
                setRequestProperty("User-Agent", "RayNeoOrange-Companion/$currentAppVersion")
                setRequestProperty("Accept", "*/*")
            }
            val code = conn.responseCode
            if (code in 301..308 && code != 304) {
                val loc = conn.getHeaderField("Location")
                    ?: throw IOException("HTTP $code redirect missing Location header")
                conn.disconnect()
                currentUrl = URL(URL(currentUrl), loc).toString()
                redirects++
            } else if (code in 200..299) {
                return conn
            } else {
                val errBody = runCatching { conn.errorStream?.bufferedReader()?.readText()?.take(200) }.getOrNull()
                conn.disconnect()
                throw IOException("HTTP $code from $currentUrl${if (!errBody.isNullOrBlank()) ": $errBody" else ""}")
            }
        }
        throw IOException("Too many HTTP redirects for $urlString")
    }

    private fun fetchTextFollowingRedirects(urlString: String): String {
        val conn = openConnectionFollowingRedirects(urlString)
        return try {
            conn.inputStream.bufferedReader(Charsets.UTF_8).use { it.readText() }
        } finally {
            conn.disconnect()
        }
    }

    private fun downloadToFile(urlString: String, dst: File, expectedSize: Long, label: String) {
        val conn = openConnectionFollowingRedirects(urlString)
        try {
            val contentLen = conn.contentLengthLong.takeIf { it > 0L } ?: expectedSize
            var downloaded = 0L
            var lastEmitMs = 0L
            conn.inputStream.use { input ->
                FileOutputStream(dst).use { output ->
                    val buf = ByteArray(16 * 1024)
                    while (true) {
                        val read = input.read(buf)
                        if (read < 0) break
                        output.write(buf, 0, read)
                        downloaded += read
                        val now = System.currentTimeMillis()
                        if (now - lastEmitMs >= 120L) {
                            lastEmitMs = now
                            val pct = if (contentLen > 0L) ((downloaded * 100L) / contentLen).toInt().coerceIn(0, 100) else 0
                            _downloadState.value = OtaDownloadState(
                                active = true,
                                label = label,
                                downloadedBytes = downloaded,
                                totalBytes = contentLen,
                                statusText = "已下载 ${formatSize(downloaded)} / ${formatSize(contentLen)} ($pct%)",
                            )
                        }
                    }
                    output.flush()
                }
            }
        } finally {
            conn.disconnect()
        }
    }

    private fun sha256Hex(bytes: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(bytes)
            .joinToString("") { "%02x".format(Locale.US, it) }

    private fun formatSize(bytes: Long): String = when {
        bytes <= 0L -> "--"
        bytes >= 1024L * 1024L -> String.format(Locale.US, "%.2f MB", bytes / (1024.0 * 1024.0))
        bytes >= 1024L -> String.format(Locale.US, "%.1f KB", bytes / 1024.0)
        else -> "$bytes B"
    }
}
