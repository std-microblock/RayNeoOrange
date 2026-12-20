package com.rayneoorange.os.root

import android.util.Log
import com.rayneoorange.os.handoff.HandoffLifecycleController
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.util.concurrent.TimeUnit

data class ForegroundAppInfo(
    val packageName: String,
    val activityName: String,
)

/**
 * Root-powered system power & foreground activity controller.
 * - [sleepScreen]: turns off phone display instantly (`input keyevent 223`) upon Ear-Touch Handoff.
 * - [queryForegroundApp]: discovers the top resumed package/activity to choose Handoff target
 *   (Amap -> StartNav, QQ Music / Music -> StartMusic, Companion Reader -> StartReader, else -> WakeHome)
 *   and detects activity exit to stop active projection cleanly.
 */
class RootPowerController(
    private val artSeekClient: ArtSeekClient? = null,
    private val onLog: (String) -> Unit = {},
) {
    companion object {
        private const val TAG = "RayNeoOrangeOS"
        const val PKG_AMAP = "com.autonavi.minimap"
        const val PKG_QQ_MUSIC = "com.tencent.qqmusic"
        const val PKG_NETEASE_MUSIC = "com.netease.cloudmusic"
        const val PKG_SPOTIFY = "com.spotify.music"
        const val PKG_APPLE_MUSIC = "com.apple.android.music"
        const val PKG_ORANGE_OS = "com.rayneoorange.os"

        val MUSIC_PACKAGES = setOf(
            PKG_QQ_MUSIC,
            PKG_NETEASE_MUSIC,
            PKG_SPOTIFY,
            PKG_APPLE_MUSIC,
            "com.kugou.android",
            "cn.kuwo.player",
            "com.miui.player",
            "com.luna.music",
        )

        val LEGADO_PACKAGES = setOf(
            "io.legato.kazusa",
            "io.legato.kazusa.debug",
            "io.legado.app.release",
            "io.legado.app.debug",
            "io.legado.app",
            "io.legado.app.beta",
            "com.gedoor.monkeybook",
        )

        fun isLegadoPackage(packageName: String?): Boolean {
            val pkg = packageName?.trim().orEmpty()
            return pkg.isNotEmpty() && pkg in LEGADO_PACKAGES
        }

        private val COMPONENT_REGEX = Regex("""([a-zA-Z0-9_]+(?:\.[a-zA-Z0-9_]+)+)/([a-zA-Z0-9_.$]+)""")

        fun isLegadoReaderActivityName(activityName: String): Boolean {
            if (activityName.isBlank()) return false
            return activityName.contains("ReadBook", ignoreCase = true) ||
                activityName.contains("ReaderActivity", ignoreCase = true) ||
                activityName.contains("BookRead", ignoreCase = true)
        }

        /**
         * Pure parser extracting the true top foreground `(packageName, activityName)` from
         * `dumpsys activity activities`, `dumpsys window`, or `dumpsys activity top` across
         * HyperOS / MIUI / AOSP Android 13–15.
         */
        fun parseForegroundFromDumpsys(dumpText: String): ForegroundAppInfo? {
            if (dumpText.isBlank()) return null
            val lines = dumpText.lineSequence().map { it.trim() }.filter { it.isNotEmpty() }.toList()
            if (lines.isEmpty()) return null

            fun extractFromLine(line: String, skipSystemUi: Boolean = true): ForegroundAppInfo? {
                if (line.contains("=null") || line.endsWith(" null")) return null
                if (skipSystemUi && (
                        line.contains("StatusBar") ||
                            line.contains("NotificationShade") ||
                            line.contains("NavigationBar")
                        )
                ) {
                    return null
                }
                val match = COMPONENT_REGEX.find(line) ?: return null
                val pkg = match.groupValues[1]
                if (skipSystemUi && pkg == "com.android.systemui") return null
                val rawAct = match.groupValues[2]
                val fullAct = if (rawAct.startsWith(".")) "$pkg$rawAct" else rawAct
                return ForegroundAppInfo(pkg, fullAct)
            }

            // Priority 1: topResumedActivity (authoritative top-most resumed Activity on Android 10-15 / HyperOS)
            lines.firstOrNull { it.contains("topResumedActivity") }
                ?.let { extractFromLine(it, skipSystemUi = true) }
                ?.let { return it }

            // Priority 2: mFocusedApp (WindowManager focused ActivityRecord, immune to StatusBar overlays)
            lines.firstOrNull { it.contains("mFocusedApp") }
                ?.let { extractFromLine(it, skipSystemUi = true) }
                ?.let { return it }

            // Priority 3: mResumedActivity / ResumedActivity (prefer non-systemui, non-launcher if multiple)
            val resumedCandidates = lines
                .filter { it.contains("mResumedActivity") || it.contains("ResumedActivity") }
                .mapNotNull { extractFromLine(it, skipSystemUi = true) }
            if (resumedCandidates.isNotEmpty()) {
                return resumedCandidates.first()
            }

            // Priority 4: mCurrentFocus (excluding SystemUI overlays)
            lines.firstOrNull { it.contains("mCurrentFocus") }
                ?.let { extractFromLine(it, skipSystemUi = true) }
                ?.let { return it }

            // Priority 5: `dumpsys activity top` `ACTIVITY pkg/act` header
            lines.firstOrNull { it.startsWith("ACTIVITY ") }
                ?.let { extractFromLine(it, skipSystemUi = true) }
                ?.let { return it }

            // Final fallback: any component line
            for (line in lines) {
                extractFromLine(line, skipSystemUi = false)?.let { return it }
            }
            return null
        }
    }

    private var watchJob: Job? = null
    @Volatile
    private var cachedRootAvailable: Boolean? = null
    @Volatile
    private var lastRootProbeMs: Long = 0L

    suspend fun hasRoot(): Boolean = withContext(Dispatchers.IO) {
        val out = execSu("id", timeoutSec = 2)
        val ok = out?.contains("uid=0") == true
        cachedRootAvailable = ok
        lastRootProbeMs = System.currentTimeMillis()
        ok
    }

    /**
     * Checks whether Root (`su`) or a live [ArtSeekClient] daemon is available.
     * Caches negative `su` checks for 30s so unrooted devices never spawn repeated `su` processes.
     */
    suspend fun isRootOrArtSeekAvailable(): Boolean {
        if (artSeekClient?.status?.value is ArtSeekStatus.Ready) {
            cachedRootAvailable = true
            return true
        }
        val cached = cachedRootAvailable
        val now = System.currentTimeMillis()
        if (cached != null && (cached || now - lastRootProbeMs < 30_000L)) {
            return cached
        }
        return hasRoot()
    }

    /** Immediately locks/sleeps the phone screen via `su -c input keyevent 223`. */
    suspend fun sleepScreen(): Boolean = withContext(Dispatchers.IO) {
        val ok = execSuExitCode("input keyevent 223", timeoutSec = 3) == 0
        if (ok) {
            Log.i(TAG, "Screen put to sleep via root keyevent 223")
            onLog("[Power] 已通过 Root 息屏 (KEYCODE_SLEEP)")
        } else {
            Log.w(TAG, "Root sleepScreen failed (no root or su rejected)")
            onLog("[Power] Root 息屏失败（请确认已授予 su 权限）")
        }
        ok
    }

    /**
     * Queries the current top resumed package & exact activity across HyperOS / MIUI / Android 13–15.
     * Uses prioritized parsing of `dumpsys activity activities` -> `dumpsys window` -> `dumpsys activity top`.
     */
    suspend fun queryForegroundApp(): ForegroundAppInfo? = withContext(Dispatchers.IO) {
        val dump = execSu(
            "dumpsys activity activities | grep -E 'topResumedActivity|mResumedActivity|ResumedActivity' | head -n 20",
            timeoutSec = 3,
        )
        if (!dump.isNullOrBlank()) {
            parseForegroundFromDumpsys(dump)?.let { return@withContext it }
        }

        // Secondary fallback via dumpsys window (mFocusedApp / mCurrentFocus)
        val win = execSu(
            "dumpsys window | grep -E 'mFocusedApp|mCurrentFocus' | head -n 12",
            timeoutSec = 3,
        )
        if (!win.isNullOrBlank()) {
            parseForegroundFromDumpsys(win)?.let { return@withContext it }
        }

        // Tertiary fallback via dumpsys activity top
        val top = execSu(
            "dumpsys activity top | grep -E '^[[:space:]]*ACTIVITY ' | head -n 6",
            timeoutSec = 3,
        )
        if (!top.isNullOrBlank()) {
            parseForegroundFromDumpsys(top)?.let { return@withContext it }
        }

        null
    }

    /**
     * Checks whether the foreground app is one of the known Legado packages.
     */
    fun isLegadoReadingPage(fg: ForegroundAppInfo?): Boolean =
        fg != null && isLegadoPackage(fg.packageName)

    /**
     * Checks whether [expectedPackage] still has an active window/activity in ArtSeek
     * when `dumpsys` foreground probing is unavailable. Returns `true` if running or uncertain.
     */
    private suspend fun isArtSeekTargetStillRunning(expectedPackage: String): Boolean {
        val art = artSeekClient ?: return true
        if (art.status.value !is ArtSeekStatus.Ready) return true
        val result = art.roots(expectedPackage)
        val err = result.exceptionOrNull()
        if (err is ArtSeekProtocolException && err.code.equals("TARGET_NOT_FOUND", ignoreCase = true)) {
            return false
        }
        val json = result.getOrNull() ?: return true
        val data = json.optJSONObject("data") ?: return true
        val actCount = data.optJSONArray("activities")?.length() ?: 0
        val rootCount = data.optJSONArray("viewRoots")?.length() ?: 0
        return actCount > 0 || rootCount > 0
    }

    /**
     * Watches for the user exiting [expectedPackage] every 2.5s ONLY while phone screen is ON
     * and Root/ArtSeek is available. Delegates consecutive-miss evaluation to [onCheckTick];
     * stops watching when [onCheckTick] returns `true`.
     */
    fun watchActivityExit(
        scope: CoroutineScope,
        expectedPackage: String,
        isPhoneScreenOn: () -> Boolean,
        pollIntervalMs: Long = HandoffLifecycleController.TARGET_APP_POLL_INTERVAL_MS,
        onCheckTick: suspend (
            screenOn: Boolean,
            rootOrArtSeekAvailable: Boolean,
            foregroundPackage: String?,
            targetActivityStillRunning: Boolean,
        ) -> Boolean,
    ) {
        stopActivityWatch()
        watchJob = scope.launch(Dispatchers.IO) {
            while (isActive) {
                delay(pollIntervalMs)
                val screenOn = isPhoneScreenOn()
                if (!screenOn) {
                    if (onCheckTick(false, false, null, true)) break
                    continue
                }
                val available = isRootOrArtSeekAvailable()
                if (!available) {
                    // Gracefully no-op when Root & ArtSeek are unavailable
                    if (onCheckTick(true, false, null, true)) break
                    continue
                }
                val fg = queryForegroundApp()
                val targetStillRunning = if (fg == null) {
                    isArtSeekTargetStillRunning(expectedPackage)
                } else {
                    true
                }
                if (onCheckTick(true, true, fg?.packageName, targetStillRunning)) {
                    break
                }
            }
        }
    }

    fun stopActivityWatch() {
        watchJob?.cancel()
        watchJob = null
    }

    private fun execSu(command: String, timeoutSec: Long): String? = runCatching {
        val proc = ProcessBuilder("su", "-c", command)
            .redirectErrorStream(true)
            .start()
        if (!proc.waitFor(timeoutSec, TimeUnit.SECONDS)) {
            proc.destroyForcibly()
            return null
        }
        proc.inputStream.bufferedReader().use { it.readText().trim() }
    }.getOrNull()

    private fun execSuExitCode(command: String, timeoutSec: Long): Int = runCatching {
        val proc = ProcessBuilder("su", "-c", command)
            .redirectErrorStream(true)
            .start()
        if (!proc.waitFor(timeoutSec, TimeUnit.SECONDS)) {
            proc.destroyForcibly()
            return -1
        }
        proc.exitValue()
    }.getOrDefault(-1)
}
