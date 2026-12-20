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
import org.json.JSONArray
import org.json.JSONObject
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
        )

        private val COMPONENT_REGEX = Regex("""([a-zA-Z0-9_]+(?:\.[a-zA-Z0-9_]+)+)/([a-zA-Z0-9_.$]+)""")
        private val LEGADO_HOME_TAB_LABELS = setOf("书架", "发现", "订阅", "我的", "RSS")
        private val LEGADO_BOOL_ACTIVE_KEYS = listOf("hasActiveReadBookRoute", "isUiActive")
        private val LEGADO_REF_ACTIVE_KEYS = listOf(
            "activeReadBookRoute",
            "activeReadBookInputHandler",
            "renderCallBack",
            "callBack",
        )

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

        /**
         * Inspects an ArtSeek `query` dump of Legado's `MainActivity` or `ReadBook` singleton to
         * determine whether the reading canvas is currently active (`true`), explicitly inactive
         * (`false`), or indeterminate (`null`).
         */
        internal fun parseLegadoReadingStateFromDump(queryJson: JSONObject): Boolean? {
            if (queryJson.has("ok") && !queryJson.optBoolean("ok", false)) return null
            val objects = ArrayList<JSONObject>()
            collectJsonObjects(queryJson.opt("data"), objects)
            if (objects.isEmpty()) return null

            var sawExplicitFalse = false
            for (obj in objects) {
                val fields = obj.optJSONObject("fields") ?: obj

                for (key in LEGADO_BOOL_ACTIVE_KEYS) {
                    if (!fields.has(key) || fields.isNull(key)) continue
                    val truthy = when (val v = fields.opt(key)) {
                        is Boolean -> v
                        is Number -> v.toInt() != 0
                        is String -> v.equals("true", ignoreCase = true) || v == "1"
                        else -> false
                    }
                    if (truthy) return true
                    sawExplicitFalse = true
                }

                for (key in LEGADO_REF_ACTIVE_KEYS) {
                    if (!fields.has(key)) continue
                    val raw = fields.opt(key)
                    val nonNullRef = when (raw) {
                        null, JSONObject.NULL -> false
                        is JSONObject -> raw.length() > 0 && !raw.optBoolean("isNull", false)
                        is String -> {
                            val t = raw.trim()
                            t.isNotEmpty() && !t.equals("null", ignoreCase = true) && t != "0x0" && t != "0"
                        }
                        is Number -> raw.toLong() != 0L
                        else -> true
                    }
                    if (nonNullRef) return true
                    sawExplicitFalse = true
                }
            }
            return if (sawExplicitFalse) false else null
        }

        /**
         * Inspects an ArtSeek visible view `tree` response for Legado to detect active reading
         * surfaces (`reader_content` / `ReadView` / `PageView` / `ReaderCanvas`) while rejecting
         * Bookshelf / Discover / Mine bottom-navigation tabs.
         */
        internal fun parseLegadoReadingStateFromTree(treeJson: JSONObject): Boolean {
            if (treeJson.has("ok") && !treeJson.optBoolean("ok", false)) return false
            var foundReaderSurface = false
            val homeTabsSeen = LinkedHashSet<String>()

            fun walk(node: Any?) {
                when (node) {
                    is JSONObject -> {
                        if (!AmapNavCollector.isNodeVisible(node)) return
                        val cls = node.optString("className", "")
                        val resName = node.optString("resName", "")
                        val id = node.optString("id", "")
                        val tag = node.optString("testTag", "")
                        val desc = node.optString("desc", "")
                        val text = node.optString("text", "").trim()

                        if (text in LEGADO_HOME_TAB_LABELS) {
                            homeTabsSeen += text
                        }
                        if (desc.trim() in LEGADO_HOME_TAB_LABELS) {
                            homeTabsSeen += desc.trim()
                        }

                        if (resName.contains("reader_content", ignoreCase = true) ||
                            id.contains("reader_content", ignoreCase = true) ||
                            tag.contains("reader_content", ignoreCase = true) ||
                            desc.contains("reader_content", ignoreCase = true) ||
                            cls.contains("ReadView", ignoreCase = true) ||
                            cls.contains("PageView", ignoreCase = true) ||
                            cls.contains("ReaderCanvas", ignoreCase = true) ||
                            cls.contains("ReadBook", ignoreCase = true)
                        ) {
                            foundReaderSurface = true
                        }

                        for (childKey in listOf("data", "roots", "tree", "children")) {
                            if (node.has(childKey)) {
                                walk(node.opt(childKey))
                            }
                        }
                    }
                    is JSONArray -> {
                        for (i in 0 until node.length()) {
                            walk(node.opt(i))
                        }
                    }
                }
            }

            walk(treeJson.opt("data") ?: treeJson)
            if (homeTabsSeen.size >= 2) return false
            return foundReaderSurface
        }

        private fun collectJsonObjects(node: Any?, out: MutableList<JSONObject>) {
            when (node) {
                is JSONArray -> {
                    for (i in 0 until node.length()) {
                        collectJsonObjects(node.opt(i), out)
                    }
                }
                is JSONObject -> {
                    if (node.has("items") || node.has("results")) {
                        collectJsonObjects(node.opt("items"), out)
                        collectJsonObjects(node.opt("results"), out)
                    } else {
                        out += node
                    }
                }
            }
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
     * Verifies whether the user is genuinely on a Legado reading page (NOT Bookshelf / Discover / Mine tabs).
     * - Classic upstream Legado: checks whether `activityName` contains `ReadBook` / `ReaderActivity`.
     * - Single-activity Compose Legado-MD3 (`io.legato.kazusa`): inspects `MainActivity.activeReadBookRoute` /
     *   `hasActiveReadBookRoute`, `ReadBook.isUiActive`, and visible view tree (`reader_content`) via ArtSeek.
     */
    suspend fun isLegadoReadingPage(fg: ForegroundAppInfo?): Boolean = withContext(Dispatchers.IO) {
        if (fg == null || fg.packageName !in LEGADO_PACKAGES) return@withContext false

        // 1. Dedicated reader activity (classic Legado)
        if (isLegadoReaderActivityName(fg.activityName)) {
            return@withContext true
        }

        // 2. Single-activity Compose Legado-MD3: verify active reading route via ArtSeek
        val art = artSeekClient
        if (art != null && art.status.value is ArtSeekStatus.Ready) {
            // 2a. MainActivity instance holds `activeReadBookRoute` & `activeReadBookInputHandler`
            val mainSpec = ArtSeekWire.buildScanDumpQuerySpec(
                typePattern = "*ui.main.MainActivity",
                limit = 4,
                dumpDepth = 1,
                collection = true,
            )
            val mainDump = art.query(fg.packageName, mainSpec).getOrNull()
            val mainVerdict = mainDump?.let { parseLegadoReadingStateFromDump(it) }
            if (mainVerdict != null) {
                return@withContext mainVerdict
            }

            // 2b. ReadBook singleton (`isUiActive` / `renderCallBack` / `callBack`)
            val readBookSpec = ArtSeekWire.buildScanDumpQuerySpec(
                typePattern = "*model.ReadBook",
                limit = 4,
                dumpDepth = 1,
                collection = true,
            )
            val rbDump = art.query(fg.packageName, readBookSpec).getOrNull()
            val rbVerdict = rbDump?.let { parseLegadoReadingStateFromDump(it) }
            if (rbVerdict != null) {
                return@withContext rbVerdict
            }

            // 2c. Visible view tree (`reader_content` / `ReadView` vs bookshelf tabs)
            val treeJson = art.tree(fg.packageName, maxDepth = 14).getOrNull()
            if (treeJson != null) {
                return@withContext parseLegadoReadingStateFromTree(treeJson)
            }
        }

        false
    }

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
