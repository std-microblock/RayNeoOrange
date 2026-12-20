package com.rayneoorange.os.root

import android.content.Context
import com.rayneoorange.os.ble.GlassesBleClient
import com.rayneoorange.os.nav.AmapRootLocRouteReader
import com.rayneoorange.os.nav.AmapSdkMapEngine
import com.rayneoorange.os.nav.AmapXposedBridge
import com.rayneoorange.os.nav.GeoPoint
import com.rayneoorange.os.nav.LocationFix
import com.rayneoorange.os.nav.NavGeoMath
import com.rayneoorange.os.nav.NavTravelMode
import com.rayneoorange.os.nav.PhoneCompassProvider
import com.rayneoorange.os.nav.RouteStepHint
import com.rayneoorange.os.nav.SdkMapContext
import com.rayneoorange.os.notify.CapturedNotification
import com.rayneoorange.os.notify.NotificationBridge
import com.rayneoorange.os.protocol.OrangeProtocol
import com.rayneoorange.os.state.OrangeSettingsStore
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.roundToInt
import kotlin.math.sin

/**
 * Snapshot of the top page on Amap's internal `com.amap.pages.framework.PageStack`.
 */
data class AmapTopPageInfo(
    val pageClass: String,
    val pageUrl: String,
    val pageObjAddr: String = "",
    val pageParamsAddr: String = "",
)

/**
 * Amap (`com.autonavi.minimap`) & Baidu Map (`com.baidu.BaiduMap`) navigation data collector +
 * 4 Hz realistic 3D Demo Stream emitter.
 *
 * Acquisition priority:
 * 1. ArtSeek Root inspection of `com.autonavi.minimap` (auto-connecting via `ensureConnected()`):
 *    - Primary: `tree(maxDepth = 36)` reading visible view `"text"` + `"desc"` nodes (including
 *      Amap's deep AJX3 `Label` widgets at depth 18..30, and handling screen-off / backgrounded
 *      `DecorView` windows cleanly).
 *    - Secondary: `query` (`root.kind = "scan"`) inspecting live Amap `NaviManager` /
 *      `FootNaviManager` / `RideNaviManager` / `GuideControl` instances when the view tree is sparse.
 * 2. Graceful fallback to active Amap & Baidu Map notification parsing (`NotificationBridge`),
 *    synthesizing ego-relative road corridor, turn curvature, roadside buildings & POI markers
 *    so 2.5D waveguide guidance keeps streaming smoothly at 4 Hz even when backgrounded.
 * 3. Built-in 4 Hz realistic 3D Demo Stream (`startDemoStream()`) for instant testing anytime.
 */
class AmapNavCollector(
    private val bleClient: GlassesBleClient,
    private val artSeekClient: ArtSeekClient,
    private val settingsStore: OrangeSettingsStore,
    private val scope: CoroutineScope,
    private val context: Context? = null,
    private val onLog: (String) -> Unit = {},
) {
    companion object {
        const val PKG_AMAP = "com.autonavi.minimap"
        const val PKG_BAIDU_MAP = "com.baidu.BaiduMap"
        const val AMAP_MAIN_ACTIVITY = "com.autonavi.map.activity.NewMapActivity"
        const val AMAP_TREE_MAX_DEPTH = 36
        const val AMAP_PAGE_STACK_CLASS = "com.amap.pages.framework.PageStack"

        private const val NAV_END_GRACE_MS: Long = 2_000L
        private const val SUMMARY_HEARTBEAT_MS: Long = 1_000L
        private const val NON_ONGOING_STALE_MS: Long = 60_000L
        private const val ARTSEEK_ACTIVE_POLL_TICKS: Int = 2   // ~500ms while navigating
        private const val ARTSEEK_IDLE_POLL_TICKS: Int = 6     // ~1.5s while idle

        val NAV_PACKAGES = setOf(PKG_AMAP, PKG_BAIDU_MAP)

        /** Live-verified Amap navigation manager classes on device. */
        val VERIFIED_NAVI_MANAGER_CLASSES = listOf(
            "com.amap.bundle.drive.navi.naviwrapper.NaviManager",
            "com.autonavi.jni.eyrie.amap.tbt.NaviManager",
            "com.autonavi.minimap.route.foot.impl.FootNaviManager",
            "com.autonavi.minimap.route.ride.impl.RideNaviManager",
            "com.amap.bundle.drive.DriveNaviManagerImpl",
        )

        /** ArtSeek scan type patterns checked when view tree is sparse. */
        val AMAP_NAVI_QUERY_PATTERNS = listOf(
            "*NaviManager*",
            "*FootNaviManager*",
            "*RideNaviManager*",
            "*GuideControl*",
            "*NaviInfo*",
        )

        private val DIST_M_REGEX = Regex("""(\d+(?:\.\d+)?)\s*(米|m|M)(?![A-Za-z])""")
        private val DIST_KM_REGEX = Regex("""(\d+(?:\.\d+)?)\s*(公里|千米|km|KM)""")
        private val REMAIN_DIST_REGEX = Regex(
            """(?:剩余|全程|距目的地|距终点|距离目的地|距离终点)\s*(\d+(?:\.\d+)?)\s*(公里|千米|km|KM|米|m|M)""",
        )
        private val HOUR_MIN_REGEX = Regex("""(\d+)\s*(?:小时|时|h|H)(?!营业)\s*(?:(\d+)\s*(?:分钟|分|min))?""")
        private val MIN_REGEX = Regex("""(\d+)\s*(分钟|分|min)""")
        private val ROAD_REGEX = Regex("""(?:进入|沿|前往|驶入)\s*([\u4e00-\u9fa5A-Za-z0-9]{2,18})""")
        private val ETA_ARRIVE_REGEX = Regex(
            """(?:预计|约)\s*\d+(?:\s*(?:小时|时)\s*\d*)?\s*(?:小时|分钟|分|min).*?到达|\d{1,2}:\d{2}\s*到达""",
        )
        private val REMAIN_DURATION_REGEX = Regex(
            """剩余\s*(?:\d+(?:\.\d+)?\s*(?:公里|千米|km|KM|米|m|M)\s*)?(?:\d+\s*(?:小时|时|h|H)\s*)?\d+\s*(?:分钟|分|min)""",
        )
        private val ENTER_ROAD_REGEX = Regex(
            """(?:进入|驶入)\s*[\u4e00-\u9fa5A-Za-z0-9]{0,16}(?:大道|街道|国道|省道|快速道|辅路|主路|高架|隧道|高速|环岛|路口|匝道|路|街|桥|巷)""",
        )
        private val ALONG_ROAD_REGEX = Regex(
            """沿\s*[\u4e00-\u9fa5A-Za-z0-9]{0,16}(?:大道|街道|国道|省道|快速道|辅路|主路|高架|隧道|高速|当前道路|此路|路|街|桥|巷)""",
        )

        private val GENERIC_NAV_TITLES = setOf(
            "高德地图", "高德导航", "百度地图", "百度导航", "百度地图导航中",
            "高德地图导航中", "正在导航", "导航中", "步行导航", "驾车导航", "骑行导航",
        )

        private val ROUTE_PREVIEW_CUES = listOf(
            "开始导航", "开始驾车导航", "开始步行导航", "开始骑行导航", "模拟导航", "路线规划",
        )

        private val POI_CARD_MARKERS = listOf(
            "营业", "小时", "评分", "人均", "路线", "打车", "到这里", "去这里", "收藏", "详情",
        )

        private val POI_OR_PREVIEW_MARKERS = POI_CARD_MARKERS + ROUTE_PREVIEW_CUES

        private val EXPLICIT_NAV_ACTIVITY_TOKENS = listOf(
            "naviactivity", "navipage", "routeguide", "guideactivity",
            "drivenavi", "walknavi", "footnavi", "ridenavi", "bikenavi",
            "arnavi", "busnavi", "motornavi", "carnavi", "bnrouteguide",
            "navigationactivity", "lightnavi",
        )

        private val EXPLICIT_NON_NAV_ACTIVITY_TOKENS = listOf(
            "searchactivity", "settingactivity", "settingsactivity",
            "loginactivity", "webviewactivity", "mineactivity", "homeactivity",
            "routeplanactivity", "poilistactivity", "poidetailactivity", "favoractivity",
        )

        private val AMAP_NAVI_PAGE_TOKENS = listOf(
            "carnavi", "footnavi", "ridenavi", "walknavi", "busnavi", "motornavi",
            "elecbikenavi", "arnavi", "trucknavi", "energynavi", "lightnavi",
            "navi_page", "navipage", "routeguide", "drive_navi",
            "aiexplorer", "amap_bundle_kaleidoscope",
            "amap_bundle_footnavi", "amap_bundle_ridenavi", "amap_bundle_busnavi",
            "amap_bundle_drive/src/car/navi", "amap_bundle_drive/src/motor/navi",
            "amap_bundle_drive/src/truck/navi", "amap_bundle_drive/src/energy/navi",
            "navigation",
        )

        /**
         * Unambiguous non-navigation pages that must always classify as `false` even if hosted
         * inside a route/navi bundle (e.g. Home map, POI detail, Search, Route plan/result).
         */
        private val AMAP_STRICT_NON_NAVI_PAGE_TOKENS = listOf(
            "maphometabpage", "maphomepage", "amaphome",
            "amap_bundle_poi", "poi.jsx", "poidetail", "poi_detail", "poipage", "poi_page", "/poi/",
            "amap_bundle_search", "searchresult", "search_result", "searchpage", "search_page", "/search/",
            "amap_bundle_planhome", "planhome", "route_plan", "routeplan", "route_result", "routeresult",
            "carresult", "footresult", "rideresult", "busresult",
            "taxi", "mine", "setting", "account", "favorite", "toolbox", "splash",
        )

        /**
         * Broader non-navigation page tokens applied when no explicit active-navigation token
         * matches (covers search, route, plan, bus, subway, hotel, scenic, webview, etc.).
         */
        private val AMAP_NON_NAVI_PAGE_TOKENS = AMAP_STRICT_NON_NAVI_PAGE_TOKENS + listOf(
            "search", "route", "plan", "bus", "subway", "hotel", "scenic", "order", "webview", "feedback",
        )

        private val SKIP_TREE_KEYS = setOf(
            "text",
            "desc",
            "contentDescription",
            "meta",
            "error",
            "className",
            "id",
            "resName",
            "bounds",
            "localBounds",
            "screenBounds",
            "visibleBounds",
            "effectiveVisible",
            "visibility",
            "ok",
        )

        private val ACTIVE_FLAG_KEYS = listOf(
            "isNavigating",
            "mIsNavigating",
            "inNavi",
            "mInNavi",
            "isNaving",
            "mIsNaving",
            "isRunning",
            "mNaviStarted",
            "navigating",
            "isGuideRunning",
        )

        private val ROAD_FIELD_KEYS = listOf(
            "nextRoadName",
            "mNextRoadName",
            "currentRoadName",
            "mCurrentRoadName",
            "roadName",
            "mRoadName",
            "mCurRoadName",
            "destName",
        )

        private val SEG_DIST_FIELD_KEYS = listOf(
            "segmentRemainDist",
            "mSegmentRemainDist",
            "segRemainDis",
            "nextDist",
            "distToTurn",
            "mDistToTurn",
            "curStepRetainDistance",
        )

        private val TOTAL_DIST_FIELD_KEYS = listOf(
            "routeRemainDist",
            "mRouteRemainDist",
            "pathRemainDis",
            "remainDist",
            "totalRemainDist",
        )

        private val REMAIN_TIME_FIELD_KEYS = listOf(
            "routeRemainTime",
            "mRouteRemainTime",
            "pathRemainTime",
            "remainTimeSec",
            "remainTime",
            "remainMin",
            "mRemainMin",
        )

        private val MANEUVER_FIELD_KEYS = listOf(
            "iconType",
            "mIconType",
            "turnIcon",
            "mTurnIcon",
            "maneuver",
            "mManeuver",
            "action",
            "mAction",
        )

        private val NAV_TEXT_FIELD_KEYS = listOf(
            "naviText",
            "mNaviText",
            "tip",
            "mTip",
            "voiceText",
            "mLastVoiceText",
            "guideText",
            "text",
            "desc",
        )

        fun isSupportedNavPackage(pkg: String?): Boolean =
            !pkg.isNullOrBlank() && pkg in NAV_PACKAGES

        /**
         * Returns `true` when [activityName] explicitly names a dedicated navigation / route-guide
         * Activity (e.g. Baidu Map `BNRouteGuideActivity`, `WalkNaviActivity`, Amap `AmapNaviActivity`).
         * Single-activity shells like Amap's `NewMapActivity` or Baidu Map's `MapsActivity` return `false`
         * because they also host the idle home map, search, and POI screens.
         */
        internal fun isExplicitNavigationActivity(activityName: String?): Boolean {
            if (activityName.isNullOrBlank()) return false
            val norm = activityName.trim().lowercase()
            if (isExplicitNonNavActivity(norm)) return false
            if (norm.endsWith(".newmapactivity") || norm == "newmapactivity" ||
                norm.endsWith(".splashactivity") || norm == "splashactivity" ||
                norm.endsWith(".mapsactivity") || norm == "mapsactivity" ||
                norm.endsWith(".mapactivity") || norm == "mapactivity" ||
                norm.endsWith(".mainactivity") || norm == "mainactivity"
            ) {
                return false
            }
            if (EXPLICIT_NAV_ACTIVITY_TOKENS.any { norm.contains(it) }) return true
            val simple = norm.substringAfterLast('.').substringAfterLast('$')
            val hasNavWord = simple.contains("navi") || simple.contains("guide")
            val isPlanOrResult = simple.contains("plan") || simple.contains("search") ||
                simple.contains("setting") || simple.contains("preview")
            return hasNavWord && !isPlanOrResult
        }

        internal fun isExplicitNonNavActivity(activityName: String?): Boolean {
            if (activityName.isNullOrBlank()) return false
            val norm = activityName.trim().lowercase()
            return EXPLICIT_NON_NAV_ACTIVITY_TOKENS.any { norm.contains(it) }
        }

        /**
         * Extracts the live top `PageStack$b` address from an `artseek` `query` scanning
         * `com.amap.pages.framework.PageStack` OR from a `dumpobj` containing a nested
         * `com.amap.pages.framework.PageStack` (e.g. `NewMapActivity -> o -> d -> a`).
         */
        internal fun extractTopPageAddrFromPageStackQuery(queryJson: JSONObject): String? {
            if (queryJson.has("ok") && !queryJson.optBoolean("ok", false)) return null
            val stackObj = findPageStackObject(queryJson.opt("data") ?: queryJson, maxDepth = 5)
            if (stackObj != null) {
                val base = stackObj.optJSONObject("fields") ?: stackObj
                val entries = base.optJSONArray("d")
                if (entries != null && entries.length() > 0) {
                    for (i in entries.length() - 1 downTo 0) {
                        val entry = entries.optJSONObject(i) ?: continue
                        val addr = entry.optString("\$addr", "").trim()
                        if (addr.isNotEmpty()) return addr
                    }
                }
            }
            val stacks = ArrayList<JSONObject>()
            collectDumpedObjects(queryJson.opt("data"), stacks)
            for (stack in stacks) {
                val base = stack.optJSONObject("fields") ?: stack
                val entries = base.optJSONArray("d") ?: continue
                if (entries.length() == 0) continue
                // PageStack.d is ordered bottom-to-top; last entry is the visible top page.
                for (i in entries.length() - 1 downTo 0) {
                    val entry = entries.optJSONObject(i) ?: continue
                    val addr = entry.optString("\$addr", "").trim()
                    if (addr.isNotEmpty()) return addr
                }
            }
            return null
        }

        internal fun findPageStackObject(node: Any?, maxDepth: Int): JSONObject? {
            if (node == null || maxDepth < 0) return null
            when (node) {
                is JSONObject -> {
                    val cls = node.optString("\$class", node.optString("className", ""))
                    if (cls == AMAP_PAGE_STACK_CLASS || cls.endsWith(".PageStack")) {
                        return node
                    }
                    if (maxDepth > 0) {
                        val keys = node.keys()
                        while (keys.hasNext()) {
                            val k = keys.next()
                            if (k.startsWith("$") || k == "meta" || k == "error") continue
                            val child = node.opt(k)
                            if (child is JSONObject || child is JSONArray) {
                                findPageStackObject(child, maxDepth - 1)?.let { return it }
                            }
                        }
                    }
                }
                is JSONArray -> {
                    for (i in 0 until node.length().coerceAtMost(16)) {
                        findPageStackObject(node.opt(i), maxDepth - 1)?.let { return it }
                    }
                }
            }
            return null
        }

        internal fun extractNewMapActivityAddrFromRoots(rootsJson: JSONObject): String? {
            if (rootsJson.has("ok") && !rootsJson.optBoolean("ok", false)) return null
            val data = rootsJson.optJSONObject("data") ?: return null
            val activities = data.optJSONArray("activities") ?: return null
            var fallbackAddr: String? = null
            for (i in 0 until activities.length()) {
                val act = activities.optJSONObject(i) ?: continue
                val cls = act.optString("className", "")
                val addr = act.optString("addr", "").trim()
                if (addr.isEmpty()) continue
                if (cls == AMAP_MAIN_ACTIVITY || cls.endsWith(".NewMapActivity")) {
                    if (act.optBoolean("resumed", false)) return addr
                    if (fallbackAddr == null) fallbackAddr = addr
                }
            }
            return fallbackAddr
        }

        internal fun extractMvpContextCandidateAddrs(activityDumpJson: JSONObject): List<String> {
            if (activityDumpJson.has("ok") && !activityDumpJson.optBoolean("ok", false)) return emptyList()
            val data = activityDumpJson.optJSONObject("data") ?: return emptyList()
            val prioritized = ArrayList<String>(4)
            // Known field names on Amap 17.00 / 17.03 (e.g. `o` = obfuscated MvpActivityContext, or explicit MvpActivityContext)
            val preferredKeys = listOf("o", "mMvpActivityContext", "i", "mPageContext")
            for (k in preferredKeys) {
                val obj = data.optJSONObject(k) ?: continue
                val addr = obj.optString("\$addr", "").trim()
                if (addr.isNotEmpty()) prioritized += addr
            }
            val keys = data.keys()
            while (keys.hasNext()) {
                val k = keys.next()
                val obj = data.optJSONObject(k) ?: continue
                val cls = obj.optString("\$class", "")
                val addr = obj.optString("\$addr", "").trim()
                if (addr.isEmpty() || addr in prioritized) continue
                if (cls.contains("MvpActivityContext") || cls.contains("PageStack") || cls.contains("Pages")) {
                    prioritized += addr
                }
            }
            return prioritized
        }

        /**
         * Parses a `dumpobj(addr, depth = 2)` of Amap's top `com.amap.pages.framework.PageStack$b`
         * into [AmapTopPageInfo] (`pageClass` + AJX3 `pageUrl`).
         */
        internal fun parseAmapTopPageDump(dumpJson: JSONObject): AmapTopPageInfo? {
            if (dumpJson.has("ok") && !dumpJson.optBoolean("ok", false)) return null
            val data = dumpJson.optJSONObject("data") ?: dumpJson
            val host = data.optJSONObject("b")
            val pageObj = host?.optJSONObject("e")
            val metaObj = data.optJSONObject("a")

            val pageClass = pageObj?.optString("\$class", "").orEmpty().trim()
                .ifBlank { metaObj?.optJSONObject("i")?.optString("name", "").orEmpty().trim() }
                .ifBlank { data.optString("\$class", "").trim().takeUnless { it.endsWith("PageStack\$b") }.orEmpty() }

            val pageUrl = listOf(
                metaObj?.optString("o", ""),
                metaObj?.optString("l", ""),
                pageObj?.optString("C", ""),
                pageObj?.optString("i0", ""),
            ).firstOrNull { !it.isNullOrBlank() && it != "null" }?.trim().orEmpty()

            val pageObjAddr = pageObj?.optString("\$addr", "").orEmpty().trim()
            val pageParamsAddr = metaObj?.optJSONObject("j")?.optString("\$addr", "").orEmpty().trim()
            if (pageClass.isBlank() && pageUrl.isBlank()) return null
            return AmapTopPageInfo(
                pageClass = pageClass,
                pageUrl = pageUrl,
                pageObjAddr = pageObjAddr,
                pageParamsAddr = pageParamsAddr,
            )
        }

        /**
         * Classifies Amap's top page from [AmapTopPageInfo]:
         * - `true`: definitely an active navigation page (Car/Foot/Ride/Bus/AR/Light Navi).
         * - `false`: definitely a non-navigation page (MapHome, POI, Search, Route/Plan, Bus, Mine, etc.).
         * - `null`: unknown/ambiguous (caller may inspect hardened view tree / NaviManager).
         */
        internal fun classifyAmapTopPage(info: AmapTopPageInfo?): Boolean? {
            if (info == null) return null
            val combined = "${info.pageClass} ${info.pageUrl}".lowercase()
            if (combined.isBlank()) return null

            // Check strict non-navigation pages first (MapHomeTabPage, poi.jsx.js, amap_bundle_poi,
            // planhome, route result/preview, search result, mine, taxi, settings).
            if (AMAP_STRICT_NON_NAVI_PAGE_TOKENS.any { combined.contains(it) }) return false

            // Explicit active navigation pages (Car/Foot/Ride/Bus/AR/Light Navi)
            if (AMAP_NAVI_PAGE_TOKENS.any { combined.contains(it) }) return true

            // Broader non-navigation pages (search, route, plan, bus, subway, webview, etc.)
            if (AMAP_NON_NAVI_PAGE_TOKENS.any { combined.contains(it) }) return false

            // Generic Ajx3Page without URL or unrecognized page cannot be decided from class alone
            return null
        }

        /**
         * Returns `false` if a view node is explicitly hidden (`effectiveVisible == false` or
         * Android `visibility` is `GONE`/`INVISIBLE`/4/8). Container envelopes without visibility
         * properties default to `true`.
         */
        internal fun isNodeVisible(node: JSONObject): Boolean =
            isNodeVisible(node, ignoreEffectiveVisible = false, isDecorRoot = false)

        /**
         * Visibility check supporting both foreground windows (strict `effectiveVisible`) and
         * backgrounded / screen-off windows (`DecorView.effectiveVisible == false` after Ear-Touch
         * auto-sleep, where Android sets `windowVisibility = 8` on the root while visible child
         * views retain `visibility == "VISIBLE"` and inactive pages keep `visibility == "GONE"`).
         */
        internal fun isNodeVisible(
            node: JSONObject,
            ignoreEffectiveVisible: Boolean,
            isDecorRoot: Boolean = false,
        ): Boolean {
            if (!ignoreEffectiveVisible && node.has("effectiveVisible")) {
                return node.optBoolean("effectiveVisible", true)
            }
            if (isDecorRoot) {
                // Backgrounded / screen-off DecorView has visibility="INVISIBLE" while its subtree holds live UI
                return true
            }
            if (node.has("visibility")) {
                return when (val v = node.opt("visibility")) {
                    is String -> !v.equals("GONE", ignoreCase = true) && !v.equals("INVISIBLE", ignoreCase = true)
                    is Number -> v.toInt() == 0
                    else -> true
                }
            }
            return true
        }

        /**
         * Detects when a root `DecorView` window is backgrounded / screen-off (`effectiveVisible == false`),
         * meaning descendants will all report `effectiveVisible == false` even though their own
         * Android `visibility` accurately distinguishes active (`VISIBLE`) vs hidden (`GONE`) subtrees.
         */
        internal fun isWindowEffectivelyHidden(rootContainer: JSONObject): Boolean {
            val tree = rootContainer.optJSONObject("tree") ?: rootContainer
            val cls = tree.optString("className", "")
            val isDecor = cls.endsWith("DecorView") || rootContainer.has("tree")
            return isDecor && tree.has("effectiveVisible") && !tree.optBoolean("effectiveVisible", true)
        }

        /**
         * Recursively collects visible view `"text"`, `"desc"` (artseek 0.1.2 primary content-desc key),
         * and `"contentDescription"` (fallback) strings from an `artseek` `tree` response or node.
         * Hidden subtrees (`effectiveVisible == false` in foreground, or `GONE`/`INVISIBLE`) are skipped
         * so off-screen Amap strings never pollute navigation parsing.
         */
        internal fun collectTextNodes(
            node: Any?,
            out: MutableList<String>,
            maxNodes: Int = 180,
            seen: MutableSet<String> = LinkedHashSet(),
            ignoreEffectiveVisible: Boolean = false,
            isDecorRoot: Boolean = false,
        ) {
            if (node == null || out.size >= maxNodes) return
            when (node) {
                is JSONObject -> {
                    val isRootEnvelope = node.has("tree") && node.optJSONObject("tree") != null
                    val nextIgnore = if (isRootEnvelope) {
                        ignoreEffectiveVisible || isWindowEffectivelyHidden(node)
                    } else if (!ignoreEffectiveVisible &&
                        node.optString("className", "").endsWith("DecorView") &&
                        node.has("effectiveVisible") &&
                        !node.optBoolean("effectiveVisible", true)
                    ) {
                        true
                    } else {
                        ignoreEffectiveVisible
                    }
                    val nodeIsDecorRoot = isDecorRoot ||
                        (nextIgnore && node.optString("className", "").endsWith("DecorView"))

                    if (!isRootEnvelope && !isNodeVisible(node, ignoreEffectiveVisible = nextIgnore, isDecorRoot = nodeIsDecorRoot)) {
                        return
                    }

                    fun addCandidate(raw: String) {
                        val s = raw.trim()
                        if (s.isNotEmpty() && s.length <= 64 && out.size < maxNodes && seen.add(s)) {
                            out += s
                        }
                    }

                    addCandidate(node.optString("text", ""))
                    addCandidate(node.optString("desc", ""))
                    addCandidate(node.optString("contentDescription", ""))

                    // Prefer standard artseek tree traversal order
                    for (priorityKey in listOf("data", "roots", "tree", "children")) {
                        if (out.size >= maxNodes) return
                        if (node.has(priorityKey)) {
                            collectTextNodes(
                                node = node.opt(priorityKey),
                                out = out,
                                maxNodes = maxNodes,
                                seen = seen,
                                ignoreEffectiveVisible = nextIgnore,
                                isDecorRoot = (priorityKey == "tree" && nextIgnore),
                            )
                        }
                    }

                    val keys = node.keys()
                    while (keys.hasNext() && out.size < maxNodes) {
                        val k = keys.next()
                        if (k in SKIP_TREE_KEYS || k == "data" || k == "roots" || k == "tree" || k == "children") {
                            continue
                        }
                        val v = node.opt(k)
                        if (v is JSONObject || v is JSONArray) {
                            collectTextNodes(v, out, maxNodes, seen, ignoreEffectiveVisible = nextIgnore)
                        }
                    }
                }
                is JSONArray -> {
                    for (i in 0 until node.length()) {
                        if (out.size >= maxNodes) break
                        collectTextNodes(node.opt(i), out, maxNodes, seen, ignoreEffectiveVisible = ignoreEffectiveVisible)
                    }
                }
            }
        }

        /**
         * Extracts visible texts & descriptions from an `artseek 0.1.2` `tree` response envelope.
         */
        internal fun extractVisibleTreeTexts(treeJson: JSONObject, maxNodes: Int = 180): List<String> {
            if (treeJson.has("ok") && !treeJson.optBoolean("ok", false)) return emptyList()
            val out = ArrayList<String>(48)
            collectTextNodes(treeJson.opt("data") ?: treeJson, out, maxNodes = maxNodes)
            return out
        }

        /**
         * Parses an `artseek 0.1.2` `tree` response from `com.autonavi.minimap` into an
         * [OrangeProtocol.NavSummary], returning `null` immediately when [topPage] classifies as a
         * non-navigation page or when the visible texts lack explicit active navigation evidence.
         */
        internal fun parseAmapViewTree(
            treeJson: JSONObject,
            mode: OrangeProtocol.NavDisplayMode = OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
            topPage: AmapTopPageInfo? = null,
        ): OrangeProtocol.NavSummary? {
            if (classifyAmapTopPage(topPage) == false) return null
            val texts = extractVisibleTreeTexts(treeJson, maxNodes = 180)
            return parseAmapNavTexts(texts, mode)
        }

        /**
         * Parses pre-extracted visible view-tree text nodes from `com.autonavi.minimap`, enforcing
         * both [topPage] gating and strict turn-by-turn navigation evidence.
         */
        internal fun parseAmapViewTree(
            texts: List<String>,
            mode: OrangeProtocol.NavDisplayMode = OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
            topPage: AmapTopPageInfo? = null,
        ): OrangeProtocol.NavSummary? {
            if (classifyAmapTopPage(topPage) == false) return null
            return parseAmapNavTexts(texts, mode)
        }

        /**
         * Backwards-compatible alias for [parseAmapViewTree].
         */
        internal fun parseAmapTree(
            treeJson: JSONObject,
            mode: OrangeProtocol.NavDisplayMode,
        ): OrangeProtocol.NavSummary? = parseAmapViewTree(treeJson, mode)

        internal fun parseAmapNavTexts(
            texts: List<String>,
            mode: OrangeProtocol.NavDisplayMode,
        ): OrangeProtocol.NavSummary? {
            if (texts.isEmpty()) return null
            val joined = texts.joinToString(" ")
            if (looksLikeRoutePreviewOnly(joined)) return null
            if (!looksLikeActiveNavigation(joined)) return null

            val roadHint = texts.firstOrNull { isLikelyRoadText(it) } ?: ""
            return parseAmapNotification(
                title = roadHint,
                body = joined,
                mode = mode,
            )
        }

        /**
         * Strong active turn-by-turn navigation HUD cues that distinguish real navigation from
         * POI / business detail cards and route-planning preview screens.
         */
        internal fun hasStrongTurnByTurnNavCue(text: String): Boolean {
            return text.contains("退出导航") ||
                text.contains("结束导航") ||
                text.contains("导航中") ||
                text.contains("左转") ||
                text.contains("右转") ||
                text.contains("左前方") ||
                text.contains("右前方") ||
                text.contains("靠左") ||
                text.contains("靠右") ||
                text.contains("掉头") ||
                text.contains("调头") ||
                text.contains("环岛") ||
                text.contains("直行") ||
                text.contains("到达目的地") ||
                text.contains("到达终点") ||
                text.contains("即将到达") ||
                REMAIN_DURATION_REGEX.containsMatchIn(text) ||
                ENTER_ROAD_REGEX.containsMatchIn(text)
        }

        /**
         * Rejects Amap / Baidu POI detail cards, business cards, search cards, and route-planning
         * preview screens (showing e.g. "640米", "24小时营业", "路线", "打车", "开始导航") when no
         * strong active turn-by-turn navigation HUD cue is present.
         */
        internal fun looksLikeRoutePreviewOnly(text: String): Boolean {
            if (POI_OR_PREVIEW_MARKERS.none { text.contains(it) }) return false
            return !hasStrongTurnByTurnNavCue(text)
        }

        internal fun looksLikeActiveNavigation(text: String): Boolean {
            if (looksLikeRoutePreviewOnly(text)) return false

            val hasExplicitManeuver = text.contains("右转") ||
                text.contains("左转") ||
                text.contains("直行") ||
                text.contains("掉头") ||
                text.contains("调头") ||
                text.contains("环岛") ||
                text.contains("右前方") ||
                text.contains("左前方") ||
                text.contains("靠右") ||
                text.contains("靠左") ||
                text.contains("到达终点") ||
                text.contains("到达目的地") ||
                text.contains("即将到达") ||
                text.contains("已到达")
            if (hasExplicitManeuver) return true

            val hasExplicitNavSessionCue = text.contains("退出导航") ||
                text.contains("结束导航") ||
                text.contains("导航中")
            if (hasExplicitNavSessionCue) return true

            val hasDistance = DIST_M_REGEX.containsMatchIn(text) || DIST_KM_REGEX.containsMatchIn(text)
            if (!hasDistance) return false

            val hasActiveNavHudOrGuidance = text.contains("剩余") ||
                text.contains("全程") ||
                text.contains("前方") ||
                ENTER_ROAD_REGEX.containsMatchIn(text) ||
                ALONG_ROAD_REGEX.containsMatchIn(text) ||
                ETA_ARRIVE_REGEX.containsMatchIn(text) ||
                text.contains("距目的地") ||
                text.contains("距终点") ||
                text.contains("距离目的地") ||
                text.contains("距离终点")
            return hasActiveNavHudOrGuidance
        }

        private fun isLikelyRoadText(text: String): Boolean {
            if (text.length !in 2..20) return false
            if (text.contains("剩余") || text.contains("分钟") || text.contains("预计")) return false
            if (text.contains("路线") || text.contains("退出导航") || text.contains("结束导航")) return false
            if (POI_OR_PREVIEW_MARKERS.any { text.contains(it) }) return false
            if (text.endsWith("店)") || text.endsWith("店）") || text.contains("足道")) return false
            return text.contains("路") ||
                text.contains("街") ||
                text.contains("大道") ||
                text.contains("街道") ||
                text.contains("国道") ||
                text.contains("省道") ||
                text.contains("快速道") ||
                text.contains("主道") ||
                text.contains("辅道") ||
                text.contains("桥") ||
                text.contains("高架") ||
                text.contains("隧道") ||
                text.contains("巷")
        }

        /**
         * Checks whether a `NaviManager` / `FootNaviManager` / `RideNaviManager` ArtSeek query
         * reports an active navigation flag (including live-verified obfuscated `a: true` on
         * `FootNaviManager` / `RideNaviManager`).
         */
        internal fun isNaviManagerQueryActive(queryJson: JSONObject): Boolean {
            if (queryJson.has("ok") && !queryJson.optBoolean("ok", false)) return false
            val objects = ArrayList<JSONObject>()
            collectDumpedObjects(queryJson.opt("data"), objects)
            for (obj in objects) {
                val cls = obj.optString("\$class", obj.optString("className", ""))
                val base = obj.optJSONObject("fields") ?: obj
                for (k in ACTIVE_FLAG_KEYS) {
                    if (!base.has(k)) continue
                    when (val v = base.opt(k)) {
                        is Boolean -> if (v) return true
                        is Number -> if (v.toInt() != 0) return true
                    }
                }
                if ((cls.endsWith("FootNaviManager") || cls.endsWith("RideNaviManager")) &&
                    base.opt("a") == true
                ) {
                    return true
                }
            }
            return false
        }

        /**
         * Parses an `artseek 0.1.2` `query` (`root.kind = "scan"`, `steps = [dump]`) response
         * targeting Amap's `*NaviManager*` / `*FootNaviManager*` / `*RideNaviManager*` instances.
         */
        internal fun parseNaviManagerQueryResult(
            queryJson: JSONObject,
            mode: OrangeProtocol.NavDisplayMode,
        ): OrangeProtocol.NavSummary? {
            if (queryJson.has("ok") && !queryJson.optBoolean("ok", false)) return null
            val objects = ArrayList<JSONObject>()
            collectDumpedObjects(queryJson.opt("data"), objects)
            if (objects.isEmpty()) return null

            for (obj in objects) {
                val parsed = parseSingleNaviManagerDump(obj, mode)
                if (parsed != null) return parsed
            }
            return null
        }

        private fun collectDumpedObjects(node: Any?, out: MutableList<JSONObject>) {
            when (node) {
                is JSONArray -> {
                    for (i in 0 until node.length()) {
                        collectDumpedObjects(node.opt(i), out)
                    }
                }
                is JSONObject -> {
                    val hasCollectionWrapper = node.has("items") || node.has("results")
                    if (hasCollectionWrapper) {
                        collectDumpedObjects(node.opt("items"), out)
                        collectDumpedObjects(node.opt("results"), out)
                    } else {
                        out += node
                    }
                }
            }
        }

        private fun parseSingleNaviManagerDump(
            dumpObj: JSONObject,
            mode: OrangeProtocol.NavDisplayMode,
        ): OrangeProtocol.NavSummary? {
            val scopes = buildList {
                dumpObj.optJSONObject("fields")?.let { add(it) }
                add(dumpObj)
                // Also inspect 1-level nested helper structs (e.g. mNaviInfo / mRouteInfo)
                val base = dumpObj.optJSONObject("fields") ?: dumpObj
                val keys = base.keys()
                while (keys.hasNext()) {
                    val k = keys.next()
                    val nested = base.optJSONObject(k)
                    if (nested != null) {
                        nested.optJSONObject("fields")?.let { add(it) }
                        add(nested)
                    }
                }
            }

            var explicitActive = false
            var explicitInactive = false
            for (s in scopes) {
                for (k in ACTIVE_FLAG_KEYS) {
                    if (!s.has(k)) continue
                    when (val v = s.opt(k)) {
                        is Boolean -> if (v) explicitActive = true else explicitInactive = true
                        is Number -> if (v.toInt() != 0) explicitActive = true else explicitInactive = true
                    }
                }
            }

            val roadName = firstStringField(scopes, ROAD_FIELD_KEYS)
            val segDist = firstPositiveLongField(scopes, SEG_DIST_FIELD_KEYS)
            val totalDist = firstPositiveLongField(scopes, TOTAL_DIST_FIELD_KEYS)
            val rawTime = firstPositiveLongField(scopes, REMAIN_TIME_FIELD_KEYS)
            val maneuverField = firstAnyField(scopes, MANEUVER_FIELD_KEYS)
            val embeddedTexts = scopes.flatMap { s ->
                NAV_TEXT_FIELD_KEYS.mapNotNull { k ->
                    s.optString(k, "").trim().takeIf { it.isNotEmpty() && it.length <= 64 }
                }
            }.distinct()

            val hasStructuredNavData = (segDist != null && segDist > 0L) ||
                (!roadName.isNullOrBlank() && (explicitActive || totalDist != null || maneuverField != null))

            if (explicitInactive && !explicitActive && !hasStructuredNavData) {
                return null
            }

            if (!hasStructuredNavData) {
                return parseAmapNavTexts(embeddedTexts, mode)
            }

            val maneuver = parseManeuverField(maneuverField)
                ?: embeddedTexts.joinToString(" ").takeIf { it.isNotBlank() }?.let { extractManeuver(it) }
                ?: OrangeProtocol.Maneuver.STRAIGHT
            val distToTurnM = (segDist ?: totalDist ?: 120L).coerceAtLeast(0L)
            val remainM = maxOf(totalDist ?: distToTurnM, distToTurnM)
            val remainMin = when {
                rawTime == null -> (remainM / 80L).toInt().coerceAtLeast(1)
                rawTime > 120L -> (rawTime / 60L).toInt().coerceAtLeast(1)
                else -> rawTime.toInt().coerceAtLeast(1)
            }
            val cleanRoad = roadName?.takeIf { it.isNotBlank() } ?: "高德导航"

            return OrangeProtocol.NavSummary(
                maneuver = maneuver,
                distToTurnM = distToTurnM,
                remainingM = remainM,
                remainingMin = remainMin,
                nearJunction = distToTurnM <= 50L,
                mode = mode,
                roadName = OrangeProtocol.truncateUtf8(cleanRoad, OrangeProtocol.MAX_NAV_ROAD_BYTES),
                etaText = "约 ${remainMin} 分钟",
            )
        }

        private fun firstStringField(scopes: List<JSONObject>, keys: List<String>): String? {
            for (s in scopes) {
                for (k in keys) {
                    if (!s.has(k) || s.isNull(k)) continue
                    val v = s.optString(k, "").trim()
                    if (v.isNotEmpty() && v != "null") return v
                }
            }
            return null
        }

        private fun firstPositiveLongField(scopes: List<JSONObject>, keys: List<String>): Long? {
            for (s in scopes) {
                for (k in keys) {
                    if (!s.has(k) || s.isNull(k)) continue
                    val v = s.opt(k)
                    val num = when (v) {
                        is Number -> v.toLong()
                        is String -> v.trim().toLongOrNull()
                        else -> null
                    }
                    if (num != null && num > 0L) return num
                }
            }
            return null
        }

        private fun firstAnyField(scopes: List<JSONObject>, keys: List<String>): Any? {
            for (s in scopes) {
                for (k in keys) {
                    if (!s.has(k) || s.isNull(k)) continue
                    return s.opt(k)
                }
            }
            return null
        }

        private fun parseManeuverField(raw: Any?): OrangeProtocol.Maneuver? = when (raw) {
            is Number -> when (raw.toInt()) {
                2 -> OrangeProtocol.Maneuver.TURN_LEFT
                3 -> OrangeProtocol.Maneuver.TURN_RIGHT
                4, 6 -> OrangeProtocol.Maneuver.SLIGHT_LEFT
                5, 7 -> OrangeProtocol.Maneuver.SLIGHT_RIGHT
                8, 19 -> OrangeProtocol.Maneuver.UTURN
                9 -> OrangeProtocol.Maneuver.STRAIGHT
                11, 12, 17, 18 -> OrangeProtocol.Maneuver.ROUNDABOUT
                15 -> OrangeProtocol.Maneuver.ARRIVE
                else -> null
            }
            is String -> if (raw.isNotBlank()) extractManeuver(raw) else null
            else -> null
        }

        internal fun extractManeuver(combined: String): OrangeProtocol.Maneuver {
            return when {
                combined.contains("掉头") || combined.contains("调头") -> OrangeProtocol.Maneuver.UTURN
                combined.contains("环岛") -> OrangeProtocol.Maneuver.ROUNDABOUT
                combined.contains("右前方") || combined.contains("向右前方") || combined.contains("靠右") ->
                    OrangeProtocol.Maneuver.SLIGHT_RIGHT
                combined.contains("左前方") || combined.contains("向左前方") || combined.contains("靠左") ->
                    OrangeProtocol.Maneuver.SLIGHT_LEFT
                combined.contains("右转") -> OrangeProtocol.Maneuver.TURN_RIGHT
                combined.contains("左转") -> OrangeProtocol.Maneuver.TURN_LEFT
                combined.contains("到达终点") || combined.contains("到达目的地") ||
                    combined.contains("即将到达") || combined.contains("已到达") ->
                    OrangeProtocol.Maneuver.ARRIVE
                combined.contains("直行") -> OrangeProtocol.Maneuver.STRAIGHT
                combined.contains("到达") && !ETA_ARRIVE_REGEX.containsMatchIn(combined) ->
                    OrangeProtocol.Maneuver.ARRIVE
                else -> OrangeProtocol.Maneuver.STRAIGHT
            }
        }

        internal fun parseNavNotification(
            packageName: String,
            title: String,
            body: String,
            mode: OrangeProtocol.NavDisplayMode,
        ): OrangeProtocol.NavSummary? {
            val combined = "$title $body".trim()
            if (combined.isBlank() || looksLikeRoutePreviewOnly(combined) || !looksLikeActiveNavigation(combined)) {
                return null
            }
            val defaultRoad = if (packageName == PKG_BAIDU_MAP) "百度导航" else "高德导航"
            return parseNavigationText(title = title, body = body, mode = mode, defaultRoadName = defaultRoad)
        }

        internal fun parseAmapNotification(
            title: String,
            body: String,
            mode: OrangeProtocol.NavDisplayMode,
        ): OrangeProtocol.NavSummary = parseNavigationText(
            title = title,
            body = body,
            mode = mode,
            defaultRoadName = "高德导航",
        )

        private fun parseNavigationText(
            title: String,
            body: String,
            mode: OrangeProtocol.NavDisplayMode,
            defaultRoadName: String,
        ): OrangeProtocol.NavSummary {
            val combined = "$title $body".trim()
            val maneuver = extractManeuver(combined)

            val remainMatch = REMAIN_DIST_REGEX.find(combined)
            val textForTurnDist = if (remainMatch != null) {
                combined.removeRange(remainMatch.range)
            } else {
                combined
            }

            val turnMMatch = DIST_M_REGEX.find(textForTurnDist)
            val turnKmMatch = DIST_KM_REGEX.find(textForTurnDist)
            val fallbackMMatch = DIST_M_REGEX.find(combined)
            val fallbackKmMatch = DIST_KM_REGEX.find(combined)

            val distToTurnM = when {
                turnMMatch != null -> turnMMatch.groupValues[1].toDoubleOrNull()?.roundToInt()?.toLong() ?: 80L
                turnKmMatch != null -> ((turnKmMatch.groupValues[1].toDoubleOrNull() ?: 1.0) * 1000.0).roundToInt().toLong()
                fallbackMMatch != null -> fallbackMMatch.groupValues[1].toDoubleOrNull()?.roundToInt()?.toLong() ?: 80L
                fallbackKmMatch != null -> ((fallbackKmMatch.groupValues[1].toDoubleOrNull() ?: 1.0) * 1000.0).roundToInt().toLong()
                else -> 120L
            }

            val remainM = when {
                remainMatch != null -> {
                    val value = remainMatch.groupValues[1].toDoubleOrNull() ?: 0.0
                    val unit = remainMatch.groupValues[2]
                    val meters = if (unit.contains("公里") || unit.contains("千米") || unit.equals("km", ignoreCase = true)) {
                        (value * 1000.0).roundToInt().toLong()
                    } else {
                        value.roundToInt().toLong()
                    }
                    maxOf(meters, distToTurnM)
                }
                fallbackKmMatch != null -> {
                    maxOf(((fallbackKmMatch.groupValues[1].toDoubleOrNull() ?: 1.2) * 1000.0).roundToInt().toLong(), distToTurnM)
                }
                else -> maxOf(distToTurnM, 500L)
            }

            val hourMinMatch = HOUR_MIN_REGEX.find(combined)
            val minMatch = MIN_REGEX.find(combined)
            val remainMin = when {
                hourMinMatch != null -> {
                    val hours = hourMinMatch.groupValues[1].toIntOrNull() ?: 0
                    val mins = hourMinMatch.groupValues[2].toIntOrNull() ?: 0
                    (hours * 60 + mins).coerceAtLeast(1)
                }
                minMatch != null -> minMatch.groupValues[1].toIntOrNull()?.coerceAtLeast(1) ?: 1
                else -> ((remainM / 80L).toInt().coerceAtLeast(1))
            }

            val extractedRoad = ROAD_REGEX.find(combined)?.groupValues?.get(1)
                ?.substringBefore("剩余")
                ?.substringBefore("预计")
                ?.substringBefore("直行")
                ?.substringBefore("右转")
                ?.substringBefore("左转")
                ?.substringBefore("掉头")
                ?.substringBefore("调头")
                ?.substringBefore("靠右")
                ?.substringBefore("靠左")
                ?.substringBefore("距")
                ?.substringBefore("约")
                ?.trim()
                ?.takeIf { it.length >= 2 }

            val cleanedTitle = title.trim()
                .takeIf { it.isNotBlank() && it.length <= 20 && it !in GENERIC_NAV_TITLES && !DIST_M_REGEX.containsMatchIn(it) && !DIST_KM_REGEX.containsMatchIn(it) }

            val roadName = extractedRoad
                ?: cleanedTitle
                ?: defaultRoadName

            val etaText = if (remainMin >= 60) {
                val h = remainMin / 60
                val m = remainMin % 60
                if (m > 0) "约 ${h}小时${m}分" else "约 ${h}小时"
            } else {
                "约 ${remainMin} 分钟"
            }

            return OrangeProtocol.NavSummary(
                maneuver = maneuver,
                distToTurnM = distToTurnM,
                remainingM = remainM,
                remainingMin = remainMin,
                nearJunction = distToTurnM <= 50L,
                mode = mode,
                roadName = OrangeProtocol.truncateUtf8(roadName, OrangeProtocol.MAX_NAV_ROAD_BYTES),
                etaText = etaText,
            )
        }

        internal fun hasActiveNavNotification(
            packageName: String,
            notifications: List<CapturedNotification>,
            nowMs: Long = System.currentTimeMillis(),
        ): Boolean {
            for (notif in notifications) {
                if (notif.packageName != packageName) continue
                if (!notif.ongoing && (nowMs - notif.timestampMs) >= NON_ONGOING_STALE_MS) continue
                val parsed = parseNavNotification(
                    packageName = notif.packageName,
                    title = notif.title,
                    body = notif.bigText.ifBlank { notif.text },
                    mode = OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
                )
                if (parsed != null) return true
            }
            return false
        }

        /**
         * Pure decision logic for [AmapNavCollector.isActivelyNavigating], enabling deterministic
         * unit testing of every foreground-package / Activity / ArtSeek / notification combination.
         */
        internal fun evaluateActiveNavigation(
            foregroundPackage: String?,
            foregroundActivity: String?,
            amapTopPage: AmapTopPageInfo?,
            artSeekTreeNavActive: Boolean,
            artSeekNaviManagerActive: Boolean,
            hasOngoingNavNotification: Boolean,
        ): Boolean {
            if (!isSupportedNavPackage(foregroundPackage)) return false
            if (isExplicitNavigationActivity(foregroundActivity)) return true
            if (isExplicitNonNavActivity(foregroundActivity)) return false

            if (foregroundPackage == PKG_AMAP && amapTopPage != null) {
                when (classifyAmapTopPage(amapTopPage)) {
                    true -> return true
                    false -> return false
                    null -> Unit
                }
            }
            if (artSeekTreeNavActive || artSeekNaviManagerActive) return true
            return hasOngoingNavNotification
        }

        /**
         * Synthesizes a smooth dynamic 3D waveguide corridor frame (curved route polyline,
         * roadside 3D building blocks, and road/maneuver POI markers) driven by live turn
         * distance and maneuver.
         */
        internal fun synthesizeCorridorFrame(
            seq: Int,
            maneuver: OrangeProtocol.Maneuver,
            distToTurnM: Long,
            phase: Float,
            roadName: String,
        ): OrangeProtocol.NavVectorFrame {
            val tick = (phase * 4f).roundToInt()
            val clampedDistM = distToTurnM.toFloat().coerceIn(5f, 220f)
            // Map real turn distance (5m..220m) smoothly across the visible 3D waveguide corridor
            // (55..330 dm) so the upcoming turn bend & POI visually glide closer from 200m down to 5m.
            val turnZdm = (
                50f +
                    clampedDistM.coerceAtMost(60f) * 2.4f +
                    (clampedDistM - 60f).coerceAtLeast(0f) * 0.85f
                ).coerceIn(55f, 330f)

            val turnSign = when (maneuver) {
                OrangeProtocol.Maneuver.TURN_LEFT -> -1.0f
                OrangeProtocol.Maneuver.SLIGHT_LEFT -> -0.52f
                OrangeProtocol.Maneuver.TURN_RIGHT -> 1.0f
                OrangeProtocol.Maneuver.SLIGHT_RIGHT -> 0.52f
                else -> 0f
            }

            val route = List(14) { idx ->
                val z = idx * 32f
                when (maneuver) {
                    OrangeProtocol.Maneuver.UTURN -> {
                        if (z <= turnZdm) {
                            val x = (sin((z + tick * 6f) * 0.012f) * 4f)
                            OrangeProtocol.RoutePoint(xDm = x.roundToInt(), zDm = z.roundToInt())
                        } else {
                            val u = ((z - turnZdm) / 140f).coerceIn(0f, 1f)
                            val angle = u * PI.toFloat()
                            val x = (-sin(angle) * 75f - u * 45f)
                            val zLoop = turnZdm + sin(angle) * 42f - u * 35f
                            OrangeProtocol.RoutePoint(
                                xDm = x.roundToInt(),
                                zDm = zLoop.roundToInt().coerceAtLeast(30),
                            )
                        }
                    }
                    OrangeProtocol.Maneuver.ROUNDABOUT -> {
                        if (z <= turnZdm) {
                            OrangeProtocol.RoutePoint(xDm = 0, zDm = z.roundToInt())
                        } else {
                            val u = ((z - turnZdm) / 150f).coerceIn(0f, 1f)
                            val angle = u * (PI.toFloat() * 0.85f)
                            val x = (sin(angle) * 95f)
                            val zArc = turnZdm + (1f - cos(angle)) * 70f
                            OrangeProtocol.RoutePoint(xDm = x.roundToInt(), zDm = zArc.roundToInt())
                        }
                    }
                    else -> {
                        val x = if (z <= turnZdm || turnSign == 0f) {
                            (sin((z + tick * 6f) * 0.012f) * 5f)
                        } else {
                            val beyond = z - turnZdm
                            turnSign * (beyond * 0.85f).coerceAtMost(260f)
                        }
                        val zClamped = if (z > turnZdm && turnSign != 0f) {
                            turnZdm + (z - turnZdm) * 0.38f
                        } else {
                            z
                        }
                        OrangeProtocol.RoutePoint(xDm = x.roundToInt(), zDm = zClamped.roundToInt())
                    }
                }
            }

            // Smooth scrolling combined with distance progression so buildings glide steadily past
            val distOffset = ((220f - clampedDistM) * 4f).roundToInt()
            val scrollDm = ((tick * 8) + distOffset).mod(90)
            val buildings = ArrayList<OrangeProtocol.BuildingFootprint>(10)
            for (i in 0 until 5) {
                val z = 50 + i * 85 - scrollDm
                if (z < 20) continue
                val hLeft = 140 + ((i * 37) % 140)
                val hRight = 160 + ((i * 53) % 160)
                buildings += OrangeProtocol.BuildingFootprint(
                    cxDm = -115,
                    czDm = z,
                    wDm = 78,
                    dDm = 62,
                    hDm = hLeft,
                    yawCdeg = 0,
                )
                buildings += OrangeProtocol.BuildingFootprint(
                    cxDm = 118,
                    czDm = z + 24,
                    wDm = 82,
                    dDm = 66,
                    hDm = hRight,
                    yawCdeg = 0,
                )
            }

            val maneuverCue = when (maneuver) {
                OrangeProtocol.Maneuver.TURN_LEFT -> "前方左转"
                OrangeProtocol.Maneuver.SLIGHT_LEFT -> "前方靠左"
                OrangeProtocol.Maneuver.TURN_RIGHT -> "前方右转"
                OrangeProtocol.Maneuver.SLIGHT_RIGHT -> "前方靠右"
                OrangeProtocol.Maneuver.UTURN -> "前方掉头"
                OrangeProtocol.Maneuver.ROUNDABOUT -> "进入环岛"
                OrangeProtocol.Maneuver.ARRIVE -> "即将到达"
                OrangeProtocol.Maneuver.STRAIGHT -> "沿路直行"
            }
            val poiZ1 = turnZdm.roundToInt().coerceIn(55, 320)
            val poiZ2 = (poiZ1 + 95).coerceIn(110, 420)
            val pois = listOf(
                OrangeProtocol.PoiLabel(
                    xDm = if (turnSign < 0f) -74 else 72,
                    zDm = poiZ1,
                    name = OrangeProtocol.truncateUtf8(roadName.ifBlank { "前方道路" }, OrangeProtocol.MAX_NAV_POI_NAME_BYTES),
                ),
                OrangeProtocol.PoiLabel(
                    xDm = if (turnSign < 0f) 76 else -76,
                    zDm = poiZ2,
                    name = OrangeProtocol.truncateUtf8(maneuverCue, OrangeProtocol.MAX_NAV_POI_NAME_BYTES),
                ),
            )

            return OrangeProtocol.NavVectorFrame(
                seq = seq,
                headingCdeg = (cos(phase.toDouble()) * 260.0).roundToInt(),
                speedCms = if (maneuver == OrangeProtocol.Maneuver.ARRIVE && distToTurnM <= 25L) 85 else 155,
                route = route,
                buildings = buildings,
                pois = pois,
            )
        }
    }

    private val rootLocRouteReader: AmapRootLocRouteReader? =
        context?.let { AmapRootLocRouteReader(it, artSeekClient) }
    private val sdkMapEngine: AmapSdkMapEngine? =
        context?.let { AmapSdkMapEngine(it, onLog) }
    private val compassProvider: PhoneCompassProvider? =
        context?.let { PhoneCompassProvider(it) }
    private val xposedBridge: AmapXposedBridge? =
        context?.let { AmapXposedBridge(it, onLog).apply { register() } }

    private val _liveActive = MutableStateFlow(false)
    val liveActive: StateFlow<Boolean> = _liveActive.asStateFlow()

    private val _demoActive = MutableStateFlow(false)
    val demoActive: StateFlow<Boolean> = _demoActive.asStateFlow()

    private val _currentSummary = MutableStateFlow<OrangeProtocol.NavSummary?>(null)
    val currentSummary: StateFlow<OrangeProtocol.NavSummary?> = _currentSummary.asStateFlow()
    val liveNavSummary: StateFlow<OrangeProtocol.NavSummary?> = _currentSummary.asStateFlow()

    private val _currentLocation = MutableStateFlow<LocationFix?>(null)
    val currentLocation: StateFlow<LocationFix?> = _currentLocation.asStateFlow()

    private val _activeRoutePoints = MutableStateFlow<List<GeoPoint>>(emptyList())
    val activeRoutePoints: StateFlow<List<GeoPoint>> = _activeRoutePoints.asStateFlow()

    val sdkMapContext: StateFlow<SdkMapContext?>?
        get() = sdkMapEngine?.mapContext

    private val _lastSource = MutableStateFlow("空闲")
    val lastSource: StateFlow<String> = _lastSource.asStateFlow()

    private var liveJob: Job? = null
    private var demoJob: Job? = null
    private var sdkRefreshJob: Job? = null
    private var frameSeq: Int = 0
    @Volatile private var forceResync: Boolean = false

    fun requestImmediateResync() {
        forceResync = true
    }

    /**
     * Strict active-navigation check for Ear-Touch Handoff:
     * Returns `true` ONLY when [foregroundPackage] is Amap or Baidu Map AND active navigation
     * is confirmed via dedicated nav Activity, Amap `PageStack` top page, ArtSeek view tree /
     * NaviManager state, or an active ongoing nav notification.
     * Opening Amap/Baidu home map, search, POI, or route-preview screen returns `false`.
     */
    suspend fun isActivelyNavigating(
        foregroundPackage: String?,
        foregroundActivity: String?,
    ): Boolean {
        if (!isSupportedNavPackage(foregroundPackage)) return false
        // Priority 0: UI-independent native Amap route pushed by embedded LSPosed module
        val xposedState = xposedBridge?.state?.value
        if (foregroundPackage == PKG_AMAP && xposedState != null &&
            xposedState.active && xposedState.routePoints.size >= 2
        ) {
            onLog("[Nav] 贴耳检测命中 LSPosed 原生路径: pathId=${xposedState.pathId} (${xposedState.routePoints.size}点)")
            return true
        }
        if (isExplicitNavigationActivity(foregroundActivity)) return true
        if (isExplicitNonNavActivity(foregroundActivity)) return false

        val pkg = foregroundPackage!!
        val notifs = NotificationBridge.allForPackage(pkg)
        val hasNotif = hasActiveNavNotification(pkg, notifs)

        var topPage: AmapTopPageInfo? = null
        var treeNavActive = false
        var mgrNavActive = false

        if (settingsStore.state.value.artSeekAmapHookEnabled && artSeekClient.ensureConnected()) {
            if (pkg == PKG_AMAP) {
                topPage = queryAmapTopPage()
                val clsState = classifyAmapTopPage(topPage)
                onLog("[Nav] 贴耳检测 PageStack: class=${topPage?.pageClass.orEmpty()} url=${topPage?.pageUrl.orEmpty()} -> $clsState")
                when (clsState) {
                    true -> return true
                    false -> return false
                    null -> Unit
                }
                // Also accept active route/destination directly on Amap's live top page / AJX PageBundle
                val rootRoute = rootLocRouteReader?.readRouteFromTopNavPage(
                    pageObjAddr = topPage?.pageObjAddr,
                    pageClass = topPage?.pageClass.orEmpty(),
                    pageUrl = topPage?.pageUrl.orEmpty(),
                    pageParamsAddr = topPage?.pageParamsAddr,
                )
                if (rootRoute != null && rootRoute.active) {
                    return true
                }
            }
            val mode = settingsStore.state.value.navDisplayMode
            val treeJson = artSeekClient.tree(pkg, maxDepth = AMAP_TREE_MAX_DEPTH).getOrNull()
            if (treeJson != null && parseAmapViewTree(treeJson, mode, topPage) != null) {
                treeNavActive = true
            }
            if (!treeNavActive && pkg == PKG_AMAP) {
                for (pattern in listOf("*FootNaviManager*", "*RideNaviManager*", "*NaviManager*")) {
                    val spec = ArtSeekWire.buildScanDumpQuerySpec(
                        typePattern = pattern,
                        limit = 8,
                        dumpDepth = 2,
                        collection = true,
                    )
                    val q = artSeekClient.query(PKG_AMAP, spec).getOrNull() ?: continue
                    if (isNaviManagerQueryActive(q) || parseNaviManagerQueryResult(q, mode) != null) {
                        mgrNavActive = true
                        break
                    }
                }
            }
        }

        return evaluateActiveNavigation(
            foregroundPackage = pkg,
            foregroundActivity = foregroundActivity,
            amapTopPage = topPage,
            artSeekTreeNavActive = treeNavActive,
            artSeekNaviManagerActive = mgrNavActive,
            hasOngoingNavNotification = hasNotif,
        )
    }

    fun startLiveCollection() {
        stopDemoStream(sendStopToGlasses = false)
        if (_liveActive.value) {
            forceResync = true
            return
        }
        _liveActive.value = true
        _lastSource.value = "导航监听中（空闲）"
        compassProvider?.start()
        onLog("[Nav] 启动实时导航采集 (Root 仅读当前位置与路径 + ReadyAMapSDK 3D/2D 地图引擎)")

        liveJob = scope.launch(Dispatchers.IO) {
            var tick = 0
            var hadActiveNav = false
            var missingNavSinceMs = 0L
            var lastSentSummary: OrangeProtocol.NavSummary? = null
            var lastSummarySentMs = 0L
            var cachedLocation: LocationFix? = null
            var cachedRoutePoints: List<GeoPoint> = emptyList()
            var cachedRouteSteps: List<RouteStepHint> = emptyList()
            var cachedTravelMode: NavTravelMode = NavTravelMode.WALK
            var cachedDestination: GeoPoint? = null
            var cachedRouteSourceLabel = "高德 SDK 地图"

            while (isActive && _liveActive.value) {
                val now = System.currentTimeMillis()
                val mode = settingsStore.state.value.navDisplayMode
                val useRoot = settingsStore.state.value.artSeekAmapHookEnabled
                var emittedSummary: OrangeProtocol.NavSummary? = null
                var emittedFrame: OrangeProtocol.NavVectorFrame? = null

                // 0. Priority 0: UI-independent native Amap route & location from embedded LSPosed hook
                //    Directly consumes Amap's exact pre-planned polyline vertices — NEVER re-routes!
                val xposed = xposedBridge?.state?.value
                val hasNativeXposedRoute = xposed != null && xposed.routePoints.size >= 2 &&
                    (xposed.active || (now - xposed.lastRouteAtMs) < 30 * 60_000L)
                if (xposed?.location != null && (now - xposed.lastLocationAtMs) < 8_000L) {
                    val trueHeading = resolveTrueHeadingDeg(xposed.location)
                    cachedLocation = xposed.location.copy(headingDeg = trueHeading)
                    _currentLocation.value = cachedLocation
                }
                if (hasNativeXposedRoute && xposed != null) {
                    cachedRoutePoints = xposed.routePoints
                    cachedRouteSteps = xposed.steps
                    cachedDestination = xposed.routePoints.lastOrNull()
                    cachedRouteSourceLabel = "高德原生路径 (${xposed.routePoints.size}点) + SDK 地图"
                    _activeRoutePoints.value = cachedRoutePoints
                }

                // 1. Read real ego location (Root Amap memory -> System GPS GCJ-02) + fuse phone compass true heading
                val pollPeriod = if (hadActiveNav) ARTSEEK_ACTIVE_POLL_TICKS else ARTSEEK_IDLE_POLL_TICKS
                val shouldPollRoot = forceResync || tick == 0 || (tick % pollPeriod == 0)

                if (shouldPollRoot && rootLocRouteReader != null) {
                    if (xposed?.location == null || (now - xposed.lastLocationAtMs) >= 8_000L) {
                        val rawFix = rootLocRouteReader.readCurrentLocation(useRoot)
                        if (rawFix != null) {
                            val trueHeading = resolveTrueHeadingDeg(rawFix)
                            cachedLocation = rawFix.copy(headingDeg = trueHeading)
                            _currentLocation.value = cachedLocation
                        }
                    }

                    // 2. Fallback when LSPosed native route is not yet active: check Amap PageStack + Route
                    if (!hasNativeXposedRoute && useRoot && artSeekClient.ensureConnected()) {
                        val topPage = queryAmapTopPage()
                        val pageClassState = classifyAmapTopPage(topPage)
                        if (pageClassState == false) {
                            // Explicitly on Amap non-navigation page (home / search / POI / plan) -> clear route
                            cachedRoutePoints = emptyList()
                            cachedRouteSteps = emptyList()
                            cachedDestination = null
                            _activeRoutePoints.value = emptyList()
                        } else {
                            val rootRoute = rootLocRouteReader.readRouteFromTopNavPage(
                                pageObjAddr = topPage?.pageObjAddr,
                                pageClass = topPage?.pageClass.orEmpty(),
                                pageUrl = topPage?.pageUrl.orEmpty(),
                                pageParamsAddr = topPage?.pageParamsAddr,
                            )
                            if (rootRoute != null && rootRoute.active) {
                                cachedTravelMode = rootRoute.travelMode
                                if (rootRoute.points.size >= 2) {
                                    cachedRoutePoints = rootRoute.points
                                    cachedDestination = rootRoute.destination ?: rootRoute.points.last()
                                    cachedRouteSourceLabel = "Root 路径 + 高德 SDK 地图"
                                } else if (rootRoute.destination != null && cachedLocation != null) {
                                    val destChanged = cachedDestination == null ||
                                        NavGeoMath.haversineMeters(cachedDestination!!, rootRoute.destination) > 20.0
                                    if (destChanged || cachedRoutePoints.size < 2) {
                                        val sdkRoute = sdkMapEngine?.calculateRoute(
                                            origin = cachedLocation!!.point,
                                            destination = rootRoute.destination,
                                            travelMode = rootRoute.travelMode,
                                        )
                                        if (sdkRoute != null && sdkRoute.points.size >= 2) {
                                            cachedRoutePoints = sdkRoute.points
                                            cachedRouteSteps = sdkRoute.steps
                                            cachedDestination = rootRoute.destination
                                            cachedRouteSourceLabel = "Root 目的地 + 高德 SDK 算路"
                                        } else {
                                            // Keep immediate direct guidance line if RouteSearch is temporarily offline
                                            cachedRoutePoints = listOf(cachedLocation!!.point, rootRoute.destination)
                                            cachedRouteSteps = emptyList()
                                            cachedDestination = rootRoute.destination
                                            cachedRouteSourceLabel = "Root 目的地直连 + 高德 SDK 地图"
                                        }
                                    }
                                }
                                _activeRoutePoints.value = cachedRoutePoints
                            } else if (pageClassState == true && cachedLocation != null && cachedRoutePoints.isEmpty()) {
                                // Confirmed active Amap navigation page even before route/dest extracted:
                                // keep navigation alive via ArtSeek HUD summary enriched with real SDK map & compass!
                                val artParsed = pollAmapViaArtSeek(mode)
                                if (artParsed != null) {
                                    emittedSummary = artParsed.summary
                                    emittedFrame = enrichFrameWithSdkAndCompass(artParsed.frame, cachedLocation, sdkMapEngine?.mapContext?.value)
                                    _lastSource.value = "高德导航 + 高德 SDK 地图"
                                }
                            }
                        }
                    }
                } else if (cachedLocation != null) {
                    // Continuously refresh true magnetic/gyro compass heading at 4 Hz even between Root polls
                    val updatedHeading = resolveTrueHeadingDeg(cachedLocation!!)
                    cachedLocation = cachedLocation!!.copy(headingDeg = updatedHeading)
                    _currentLocation.value = cachedLocation
                }

                // 3. Refresh real surrounding buildings, shops & current road from ReadyAMapSDK
                //    ASYNCHRONOUSLY so network queries NEVER stall the 6 Hz BLE vector frame stream!
                val activeLoc = cachedLocation
                val mapCtx = if (activeLoc != null && sdkMapEngine != null) {
                    if (shouldPollRoot && sdkRefreshJob?.isActive != true) {
                        val centerCopy = activeLoc.point
                        sdkRefreshJob = scope.launch(Dispatchers.IO) {
                            sdkMapEngine.refreshContextIfNeeded(centerCopy)
                        }
                    }
                    sdkMapEngine.mapContext.value
                } else {
                    null
                }

                // 4. Primary: Real Root location + real route + ReadyAMapSDK buildings & shops
                if (emittedSummary == null && activeLoc != null && cachedRoutePoints.size >= 2) {
                    val (summary, frame) = NavGeoMath.buildRealNavPacket(
                        seq = (++frameSeq) and 0xFFFF,
                        location = activeLoc,
                        routePoints = cachedRoutePoints,
                        stepHints = cachedRouteSteps,
                        sdkBuildings = mapCtx?.buildings.orEmpty(),
                        sdkPois = mapCtx?.pois.orEmpty(),
                        mode = mode,
                        travelMode = cachedTravelMode,
                        fallbackRoadName = mapCtx?.currentRoadName.orEmpty(),
                    )
                    emittedSummary = summary
                    emittedFrame = frame
                    _lastSource.value = cachedRouteSourceLabel
                }

                // 5. Fallback: Active Amap / Baidu Map notification enriched with real SDK buildings, shops & true compass heading
                if (emittedSummary == null) {
                    val navNotifs = (
                        NotificationBridge.allForPackage(PKG_AMAP) +
                            NotificationBridge.allForPackage(PKG_BAIDU_MAP)
                        ).sortedByDescending { it.timestampMs }

                    for (notif in navNotifs) {
                        if (!notif.ongoing && (now - notif.timestampMs) >= NON_ONGOING_STALE_MS) {
                            continue
                        }
                        val parsed = parseNavNotification(
                            packageName = notif.packageName,
                            title = notif.title,
                            body = notif.bigText.ifBlank { notif.text },
                            mode = mode,
                        )
                        if (parsed != null) {
                            emittedSummary = parsed
                            val baseFrame = synthesizeCorridorFrame(
                                seq = (++frameSeq) and 0xFFFF,
                                maneuver = parsed.maneuver,
                                distToTurnM = parsed.distToTurnM,
                                phase = tick * 0.25f,
                                roadName = parsed.roadName,
                            )
                            emittedFrame = enrichFrameWithSdkAndCompass(baseFrame, activeLoc, mapCtx)
                            _lastSource.value = if (notif.packageName == PKG_BAIDU_MAP) {
                                "百度导航通知 + 高德 SDK 地图"
                            } else {
                                "高德导航通知 + 高德 SDK 地图"
                            }
                            break
                        }
                    }
                }

                if (emittedSummary != null) {
                    hadActiveNav = true
                    missingNavSinceMs = 0L
                    _currentSummary.value = emittedSummary

                    val needSummary = forceResync ||
                        emittedSummary != lastSentSummary ||
                        (now - lastSummarySentMs) >= SUMMARY_HEARTBEAT_MS
                    if (needSummary) {
                        forceResync = false
                        lastSentSummary = emittedSummary
                        lastSummarySentMs = now
                        bleClient.sendNav(OrangeProtocol.NavMessage.Summary(emittedSummary))
                    }
                    // Send vector frames for BOTH 3D Map and 2D Map modes!
                    if (emittedFrame != null && mode != OrangeProtocol.NavDisplayMode.LITE) {
                        bleClient.sendNav(OrangeProtocol.NavMessage.VectorFrame(emittedFrame))
                    }
                } else {
                    if (hadActiveNav) {
                        if (missingNavSinceMs == 0L) {
                            missingNavSinceMs = now
                        } else if ((now - missingNavSinceMs) > NAV_END_GRACE_MS) {
                            hadActiveNav = false
                            missingNavSinceMs = 0L
                            lastSentSummary = null
                            lastSummarySentMs = 0L
                            cachedRoutePoints = emptyList()
                            cachedRouteSteps = emptyList()
                            cachedDestination = null
                            _activeRoutePoints.value = emptyList()
                            _currentSummary.value = null
                            _lastSource.value = "导航监听中（空闲）"
                            onLog("[Nav] 导航状态已结束，向眼镜发送 NavMessage.Stop")
                            bleClient.sendNav(OrangeProtocol.NavMessage.Stop)
                        }
                    } else {
                        if (!_demoActive.value && _currentSummary.value != null) {
                            _currentSummary.value = null
                        }
                        _lastSource.value = if (activeLoc != null) {
                            "已定位 (${activeLoc.source}) · 等待路径"
                        } else {
                            "导航监听中（空闲）"
                        }
                    }
                }
                tick++
                delay(160)
            }
        }
    }

    private fun resolveTrueHeadingDeg(fix: LocationFix): Float {
        // When moving fast (>1.5 m/s) with valid GPS bearing, prefer GPS course;
        // otherwise use hardware-fused phone compass so standing/walking orientation is always true!
        if (fix.speedMs >= 1.5f && fix.headingDeg.isFinite() && fix.headingDeg > 0.01f) {
            return fix.headingDeg
        }
        val compass = compassProvider
        if (compass != null && compass.hasValidHeading()) {
            return compass.currentHeadingDeg
        }
        return fix.headingDeg
    }

    private fun enrichFrameWithSdkAndCompass(
        base: OrangeProtocol.NavVectorFrame,
        loc: LocationFix?,
        ctx: SdkMapContext?,
    ): OrangeProtocol.NavVectorFrame {
        val trueHeading = loc?.let { resolveTrueHeadingDeg(it) }
            ?: compassProvider?.takeIf { it.hasValidHeading() }?.currentHeadingDeg
            ?: 0f
        val wrapped = NavGeoMath.wrapAngleDeltaDeg(trueHeading)
        val trueHeadingCdeg = (wrapped * 100f).roundToInt().coerceIn(-18000, 18000)

        if (loc == null || ctx == null || (ctx.buildings.isEmpty() && ctx.pois.isEmpty())) {
            return base.copy(headingCdeg = trueHeadingCdeg)
        }
        val (_, realFrame) = NavGeoMath.buildRealNavPacket(
            seq = base.seq,
            location = loc.copy(headingDeg = trueHeading),
            routePoints = emptyList(),
            stepHints = emptyList(),
            sdkBuildings = ctx.buildings,
            sdkPois = ctx.pois,
            mode = settingsStore.state.value.navDisplayMode,
        )
        return base.copy(
            headingCdeg = trueHeadingCdeg,
            buildings = if (realFrame.buildings.isNotEmpty()) realFrame.buildings else base.buildings,
            pois = if (realFrame.pois.isNotEmpty()) realFrame.pois else base.pois,
        )
    }

    fun stopLiveCollection(sendStopToGlasses: Boolean = false) {
        liveJob?.cancel()
        liveJob = null
        compassProvider?.stop()
        _liveActive.value = false
        if (!_demoActive.value) {
            _currentSummary.value = null
            _lastSource.value = "空闲"
        }
        if (sendStopToGlasses) {
            scope.launch(Dispatchers.IO) {
                bleClient.sendNav(OrangeProtocol.NavMessage.Stop)
            }
        }
    }

    /**
     * One-tap realistic 4 Hz 3D Navigation Demo Stream for verifying glasses 2.5D waveguide rendering
     * anytime (even indoors without GPS/Amap!).
     */
    fun startDemoStream() {
        stopLiveCollection(sendStopToGlasses = false)
        if (_demoActive.value) return
        _demoActive.value = true
        _lastSource.value = "3D 导航演示流 (4 Hz)"
        onLog("[Nav] 启动 4 Hz 3D 导航演示流 (复兴中路 -> 瑞金二路)")

        demoJob = scope.launch(Dispatchers.IO) {
            bleClient.sendHandoff(OrangeProtocol.HandoffCmd.START_NAV)
            delay(120)

            var tick = 0
            var distToTurn = 185f
            var totalRemain = 1_640f
            var leg = 0

            while (isActive && _demoActive.value) {
                val mode = settingsStore.state.value.navDisplayMode
                val speedMs = 3.2f
                val dt = 0.25f
                distToTurn -= speedMs * dt
                totalRemain = (totalRemain - speedMs * dt).coerceAtLeast(20f)

                if (distToTurn <= 6f) {
                    leg = (leg + 1) % 3
                    distToTurn = when (leg) {
                        0 -> 185f
                        1 -> 140f
                        else -> 110f
                    }
                    if (totalRemain <= 40f) totalRemain = 1_640f
                }

                val (maneuver, roadName, poiA, poiB) = when (leg) {
                    0 -> Quad(OrangeProtocol.Maneuver.TURN_RIGHT, "复兴中路", "全家便利店", "复兴中路地铁口")
                    1 -> Quad(OrangeProtocol.Maneuver.TURN_LEFT, "瑞金二路", "思南公馆", "瑞金医院")
                    else -> Quad(OrangeProtocol.Maneuver.STRAIGHT, "淮海中路", "IAPM 环贸", "陕西南路站")
                }

                val nearJunction = distToTurn <= 45f
                val remainMin = ((totalRemain / 78f).roundToInt()).coerceAtLeast(1)
                val summary = OrangeProtocol.NavSummary(
                    maneuver = maneuver,
                    distToTurnM = distToTurn.roundToInt().toLong().coerceAtLeast(0L),
                    remainingM = totalRemain.roundToInt().toLong(),
                    remainingMin = remainMin,
                    nearJunction = nearJunction,
                    mode = mode,
                    roadName = roadName,
                    etaText = "约 ${remainMin} 分钟到达",
                )
                _currentSummary.value = summary

                if (tick % 4 == 0) {
                    bleClient.sendNav(OrangeProtocol.NavMessage.Summary(summary))
                }

                if (mode != OrangeProtocol.NavDisplayMode.LITE) {
                    val headingDeg = (sin(tick * 0.06) * 8.0).toFloat()
                    val frame = buildRealisticDemoVectorFrame(
                        seq = (++frameSeq) and 0xFFFF,
                        tick = tick,
                        maneuver = maneuver,
                        distToTurnM = distToTurn,
                        headingCdeg = (headingDeg * 100f).roundToInt(),
                        speedCms = (speedMs * 100f).roundToInt(),
                        poiA = poiA,
                        poiB = poiB,
                    )
                    bleClient.sendNav(OrangeProtocol.NavMessage.VectorFrame(frame))
                }

                tick++
                delay(160)
            }
        }
    }

    fun stopDemoStream(sendStopToGlasses: Boolean = true) {
        val wasRunning = _demoActive.value
        demoJob?.cancel()
        demoJob = null
        _demoActive.value = false
        if (!_liveActive.value) {
            _currentSummary.value = null
            _lastSource.value = "空闲"
        }
        if (wasRunning && sendStopToGlasses) {
            onLog("[Nav] 停止 3D 导航演示流")
            scope.launch(Dispatchers.IO) {
                bleClient.sendNav(OrangeProtocol.NavMessage.Stop)
            }
        }
    }

    fun pausePolling() {
        liveJob?.cancel()
        liveJob = null
        demoJob?.cancel()
        demoJob = null
        compassProvider?.stop()
        _liveActive.value = false
        _demoActive.value = false
        _currentSummary.value = null
        _lastSource.value = "已暂停（手机亮屏）"
    }

    fun pushDisplayModeUpdate(mode: OrangeProtocol.NavDisplayMode) {
        val current = _currentSummary.value ?: return
        val updated = current.copy(mode = mode)
        _currentSummary.value = updated
        scope.launch(Dispatchers.IO) {
            bleClient.sendNav(OrangeProtocol.NavMessage.Summary(updated))
        }
    }

    fun stopAll(sendStopToGlasses: Boolean = true) {
        stopDemoStream(sendStopToGlasses = false)
        stopLiveCollection(sendStopToGlasses = false)
        _currentSummary.value = null
        if (sendStopToGlasses) {
            scope.launch(Dispatchers.IO) {
                bleClient.sendNav(OrangeProtocol.NavMessage.Stop)
            }
        }
    }

    private data class ArtNavPollResult(
        val summary: OrangeProtocol.NavSummary,
        val frame: OrangeProtocol.NavVectorFrame,
        val sourceLabel: String,
    )

    @Volatile private var cachedPageStackAddr: String? = null

    private suspend fun queryAmapTopPage(): AmapTopPageInfo? {
        // Fast path 1: reuse cached PageStack address (1 dumpobj instead of full heap scan!)
        val cachedAddr = cachedPageStackAddr
        if (!cachedAddr.isNullOrBlank()) {
            val stackDump = artSeekClient.dumpobj(PKG_AMAP, cachedAddr, depth = 1).getOrNull()
            val topAddr = stackDump?.let { extractTopPageAddrFromPageStackQuery(it) }
            if (topAddr != null) {
                val topDump = artSeekClient.dumpobj(PKG_AMAP, topAddr, depth = 2).getOrNull()
                val parsed = topDump?.let { parseAmapTopPageDump(it) }
                if (parsed != null) return parsed
            }
            cachedPageStackAddr = null
        }

        // Fast path 2: traverse from `roots` -> `NewMapActivity` -> `MvpActivityContext` (`o`) -> `Pages.a` (`PageStack`)
        // Works reliably on Android 15/16 HyperOS where heap `scan` misses CMC/AppImage regions!
        val rootsJson = artSeekClient.roots(PKG_AMAP).getOrNull()
        val actAddr = rootsJson?.let { extractNewMapActivityAddrFromRoots(it) }
        if (actAddr != null) {
            val actDump = artSeekClient.dumpobj(PKG_AMAP, actAddr, depth = 1).getOrNull()
            val candidates = actDump?.let { extractMvpContextCandidateAddrs(it) }.orEmpty()
            for (ctxAddr in candidates) {
                val ctxDump = artSeekClient.dumpobj(PKG_AMAP, ctxAddr, depth = 3).getOrNull() ?: continue
                val stackObj = findPageStackObject(ctxDump.opt("data") ?: ctxDump, maxDepth = 4)
                if (stackObj != null) {
                    val stackAddr = stackObj.optString("\$addr", "").trim()
                    if (stackAddr.isNotEmpty()) {
                        cachedPageStackAddr = stackAddr
                    }
                    val topAddr = extractTopPageAddrFromPageStackQuery(ctxDump)
                    if (topAddr != null) {
                        val topDump = artSeekClient.dumpobj(PKG_AMAP, topAddr, depth = 2).getOrNull()
                        val parsed = topDump?.let { parseAmapTopPageDump(it) }
                        if (parsed != null) return parsed
                    }
                }
            }
        }

        // Fallback path 3: full heap scan for PageStack (works on Amap 17.03 / older ART)
        val stackSpec = ArtSeekWire.buildScanDumpQuerySpec(
            typePattern = AMAP_PAGE_STACK_CLASS,
            limit = 8,
            dumpDepth = 1,
            collection = true,
        )
        val stackQuery = artSeekClient.query(PKG_AMAP, stackSpec).getOrNull() ?: return null
        val topAddr = extractTopPageAddrFromPageStackQuery(stackQuery) ?: return null
        val topDump = artSeekClient.dumpobj(PKG_AMAP, topAddr, depth = 2).getOrNull() ?: return null
        return parseAmapTopPageDump(topDump)
    }

    private suspend fun queryAmapTopPageState(): Boolean? =
        classifyAmapTopPage(queryAmapTopPage())

    private suspend fun pollAmapViaArtSeek(
        mode: OrangeProtocol.NavDisplayMode,
    ): ArtNavPollResult? {
        // 0. Gate on Amap PageStack top page FIRST:
        //    If PageStack explicitly classifies the top page as NOT navigation (MapHomeTabPage,
        //    poi.jsx.js, amap_bundle_poi, search, route, plan, mine, bus, etc.), immediately return
        //    null (idle) and never parse the view tree as turn-by-turn navigation.
        if (queryAmapTopPageState() == false) {
            return null
        }

        // 1. Primary: inspect visible view tree at depth 36 (reaches Amap AJX3 Label widgets!)
        //    Only runs when PageStack confirmed active nav (true) or PageStack is unavailable (null).
        val treeJson = artSeekClient.tree(PKG_AMAP, maxDepth = AMAP_TREE_MAX_DEPTH).getOrNull()
        val treeSummary = treeJson?.let { parseAmapViewTree(it, mode) }
        if (treeSummary != null) {
            val frame = synthesizeCorridorFrame(
                seq = (++frameSeq) and 0xFFFF,
                maneuver = treeSummary.maneuver,
                distToTurnM = treeSummary.distToTurnM,
                phase = (frameSeq % 40) * 0.25f,
                roadName = treeSummary.roadName,
            )
            return ArtNavPollResult(treeSummary, frame, "ArtSeek 视图树采集")
        }

        // 2. Secondary: query live Amap NaviManager / FootNaviManager / RideNaviManager / GuideControl objects
        for (pattern in AMAP_NAVI_QUERY_PATTERNS) {
            val spec = ArtSeekWire.buildScanDumpQuerySpec(
                typePattern = pattern,
                limit = 8,
                dumpDepth = 2,
                collection = true,
            )
            val queryJson = artSeekClient.query(PKG_AMAP, spec).getOrNull() ?: continue
            val mgrSummary = parseNaviManagerQueryResult(queryJson, mode)
            if (mgrSummary != null) {
                val frame = synthesizeCorridorFrame(
                    seq = (++frameSeq) and 0xFFFF,
                    maneuver = mgrSummary.maneuver,
                    distToTurnM = mgrSummary.distToTurnM,
                    phase = (frameSeq % 40) * 0.25f,
                    roadName = mgrSummary.roadName,
                )
                return ArtNavPollResult(mgrSummary, frame, "ArtSeek NaviManager 采集")
            }
        }
        return null
    }

    private fun buildRealisticDemoVectorFrame(
        seq: Int,
        tick: Int,
        maneuver: OrangeProtocol.Maneuver,
        distToTurnM: Float,
        headingCdeg: Int,
        speedCms: Int,
        poiA: String,
        poiB: String,
    ): OrangeProtocol.NavVectorFrame {
        val turnZdm = (distToTurnM * 10f).coerceIn(40f, 380f)
        val turnSign = when (maneuver) {
            OrangeProtocol.Maneuver.TURN_LEFT, OrangeProtocol.Maneuver.SLIGHT_LEFT -> -1f
            OrangeProtocol.Maneuver.TURN_RIGHT, OrangeProtocol.Maneuver.SLIGHT_RIGHT -> 1f
            else -> 0f
        }

        val route = List(14) { idx ->
            val z = idx * 32f
            val x = if (z <= turnZdm || turnSign == 0f) {
                (sin((z + tick * 6f) * 0.012f) * 5f)
            } else {
                val beyond = z - turnZdm
                turnSign * (beyond * 0.85f).coerceAtMost(260f)
            }
            val zClamped = if (z > turnZdm && turnSign != 0f) {
                turnZdm + (z - turnZdm) * 0.35f
            } else {
                z
            }
            OrangeProtocol.RoutePoint(xDm = x.roundToInt(), zDm = zClamped.roundToInt())
        }

        val scrollDm = (tick * 8) % 90
        val buildings = ArrayList<OrangeProtocol.BuildingFootprint>(10)
        for (i in 0 until 5) {
            val z = 50 + i * 85 - scrollDm
            if (z < 20) continue
            val hLeft = 140 + ((i * 37) % 140)
            val hRight = 160 + ((i * 53) % 160)
            buildings += OrangeProtocol.BuildingFootprint(
                cxDm = -115,
                czDm = z,
                wDm = 78,
                dDm = 62,
                hDm = hLeft,
                yawCdeg = 0,
            )
            buildings += OrangeProtocol.BuildingFootprint(
                cxDm = 118,
                czDm = z + 24,
                wDm = 82,
                dDm = 66,
                hDm = hRight,
                yawCdeg = 0,
            )
        }

        val poiZ1 = ((240 - scrollDm).coerceIn(60, 320))
        val poiZ2 = ((340 - scrollDm).coerceIn(120, 420))
        val pois = listOf(
            OrangeProtocol.PoiLabel(xDm = 72, zDm = poiZ1, name = poiA),
            OrangeProtocol.PoiLabel(xDm = -78, zDm = poiZ2, name = poiB),
        )

        return OrangeProtocol.NavVectorFrame(
            seq = seq,
            headingCdeg = headingCdeg,
            speedCms = speedCms,
            route = route,
            buildings = buildings,
            pois = pois,
        )
    }

    private data class Quad<A, B, C, D>(val a: A, val b: B, val c: C, val d: D)
}
