package com.rayneoorange.os.xposed

import android.app.Application
import android.content.Context
import android.content.Intent
import de.robv.android.xposed.IXposedHookLoadPackage
import de.robv.android.xposed.XC_MethodHook
import de.robv.android.xposed.XposedBridge
import de.robv.android.xposed.XposedHelpers
import de.robv.android.xposed.callbacks.XC_LoadPackage
import org.json.JSONArray
import org.json.JSONObject
import java.util.Collections
import java.util.concurrent.ConcurrentHashMap
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.atan2
import kotlin.math.exp

/**
 * Embedded LSPosed / Xposed hook running inside Amap (`com.autonavi.minimap`).
 *
 * Completely UI-independent: hooks Amap's native C++ JNI route/guide/location bridges
 * (`RouteService`, `GuideService`, `NaviManager`, `LocManager`) to read Amap's exact
 * pre-planned route polyline vertices (`RouteSegment.getSegCoor()`), turn actions, road names,
 * and map-matched ego location — NEVER re-planning routes.
 */
class AmapXposedEntry : IXposedHookLoadPackage {

    companion object {
        private const val TAG = "RayNeoOrangeXposed"
        const val TARGET_PKG = "com.autonavi.minimap"
        const val COMPANION_PKG = "com.rayneoorange.os"
        const val ACTION_AMAP_XPOSED_NAV = "com.rayneoorange.os.ACTION_AMAP_XPOSED_NAV"

        const val EXTRA_TYPE = "type" // "route" | "location" | "stop"
        const val EXTRA_ACTIVE = "active"
        const val EXTRA_PATH_ID = "path_id"
        const val EXTRA_COORDS = "coords" // interleaved [lat0, lng0, lat1, lng1, ...]
        const val EXTRA_STEPS_JSON = "steps_json"
        const val EXTRA_LAT = "lat"
        const val EXTRA_LNG = "lng"
        const val EXTRA_BEARING = "bearing"
        const val EXTRA_SPEED = "speed"
        const val EXTRA_SOURCE = "source"
        const val EXTRA_TS = "ts"

        private const val LOC_THROTTLE_MS = 220L
        private const val MAX_EMIT_POINTS = 600
    }

    private data class ExtractedRoute(
        val pathId: Long,
        val coordsLatLng: DoubleArray,
        val stepsJson: String,
        val source: String,
    )

    @Volatile
    private var appContext: Context? = null

    @Volatile
    private var navActive: Boolean = false

    @Volatile
    private var currentPathId: Long = 0L

    @Volatile
    private var lastLocEmitMs: Long = 0L

    private val routeCache = ConcurrentHashMap<Long, ExtractedRoute>()
    private val hookedObserverClasses = Collections.newSetFromMap(ConcurrentHashMap<String, Boolean>())
    private val hookedReceiverClasses = Collections.newSetFromMap(ConcurrentHashMap<String, Boolean>())
    private val hookedLocClasses = Collections.newSetFromMap(ConcurrentHashMap<String, Boolean>())

    override fun handleLoadPackage(lpparam: XC_LoadPackage.LoadPackageParam) {
        if (lpparam.packageName != TARGET_PKG) return
        // Skip isolated auxiliary processes (keep main process & locationservice if needed)
        if (lpparam.processName != TARGET_PKG) return

        val cl = lpparam.classLoader
        log("Loaded in $TARGET_PKG (process=${lpparam.processName}), installing native route & location hooks")

        hookApplicationContext(cl)
        hookRouteService(cl)
        hookGuideService(cl)
        hookNaviManager(cl)
        hookLocManager(cl)
    }

    private fun hookApplicationContext(cl: ClassLoader) {
        runCatching {
            XposedHelpers.findAndHookMethod(
                Application::class.java,
                "onCreate",
                object : XC_MethodHook() {
                    override fun afterHookedMethod(param: MethodHookParam) {
                        val ctx = (param.thisObject as? Context)?.applicationContext
                        if (ctx != null) {
                            appContext = ctx
                            log("Captured Amap Application context")
                        }
                    }
                },
            )
        }
    }

    private fun resolveContext(): Context? {
        appContext?.let { return it }
        return runCatching {
            val atClass = Class.forName("android.app.ActivityThread")
            val app = atClass.getMethod("currentApplication").invoke(null) as? Context
            app?.applicationContext?.also { appContext = it }
        }.getOrNull()
    }

    // -------------------------------------------------------------------------
    // 1. RouteService & RouteObserver -> CalcRouteResult -> Route -> RouteSegment.getSegCoor()
    // -------------------------------------------------------------------------

    private fun hookRouteService(cl: ClassLoader) {
        val routeServiceClass = findClassOrNull("com.autonavi.jni.ae.route.RouteService", cl) ?: return

        // Hook decodeRouteData / decodeRouteDataEx returning CalcRouteResult
        for (methodName in listOf("decodeRouteData", "decodeRouteDataEx")) {
            runCatching {
                XposedBridge.hookAllMethods(
                    routeServiceClass,
                    methodName,
                    object : XC_MethodHook() {
                        override fun afterHookedMethod(param: MethodHookParam) {
                            val result = param.result ?: return
                            handleCalcRouteResult(result, "RouteService.$methodName")
                        }
                    },
                )
            }
        }

        // Hook setRouteObserver(RouteObserver) to dynamically hook observer.onNewRoute(...)
        runCatching {
            XposedBridge.hookAllMethods(
                routeServiceClass,
                "setRouteObserver",
                object : XC_MethodHook() {
                    override fun beforeHookedMethod(param: MethodHookParam) {
                        val obs = param.args.firstOrNull() ?: return
                        val obsClass = obs.javaClass
                        if (hookedObserverClasses.add(obsClass.name)) {
                            XposedBridge.hookAllMethods(
                                obsClass,
                                "onNewRoute",
                                object : XC_MethodHook() {
                                    override fun beforeHookedMethod(p: MethodHookParam) {
                                        val calcResult = p.args.getOrNull(1) ?: return
                                        handleCalcRouteResult(calcResult, "RouteObserver.onNewRoute")
                                    }
                                },
                            )
                            log("Hooked RouteObserver: ${obsClass.name}")
                        }
                    }
                },
            )
        }
    }

    // -------------------------------------------------------------------------
    // 2. GuideService -> startNavi / stopNavi / selectMainPathID / setNaviPath
    // -------------------------------------------------------------------------

    private fun hookGuideService(cl: ClassLoader) {
        val guideClass = findClassOrNull("com.autonavi.jni.ae.guide.GuideService", cl) ?: return

        runCatching {
            XposedBridge.hookAllMethods(
                guideClass,
                "startNavi",
                object : XC_MethodHook() {
                    override fun afterHookedMethod(param: MethodHookParam) {
                        navActive = true
                        log("GuideService.startNavi() -> navActive=true")
                        reemitCurrentRoute()
                    }
                },
            )
        }

        runCatching {
            XposedBridge.hookAllMethods(
                guideClass,
                "stopNavi",
                object : XC_MethodHook() {
                    override fun afterHookedMethod(param: MethodHookParam) {
                        navActive = false
                        log("GuideService.stopNavi() -> navActive=false")
                        sendStopBroadcast()
                    }
                },
            )
        }

        runCatching {
            XposedBridge.hookAllMethods(
                guideClass,
                "selectMainPathID",
                object : XC_MethodHook() {
                    override fun afterHookedMethod(param: MethodHookParam) {
                        val id = (param.args.firstOrNull() as? Number)?.toLong() ?: return
                        currentPathId = id
                        navActive = true
                        routeCache[id]?.let { sendRouteBroadcast(it, active = true) }
                            ?: tryFetchRouteByPathId(cl, id, "selectMainPathID")
                    }
                },
            )
        }

        runCatching {
            XposedBridge.hookAllMethods(
                guideClass,
                "setNaviPath",
                object : XC_MethodHook() {
                    override fun afterHookedMethod(param: MethodHookParam) {
                        val gNaviPath = param.args.firstOrNull() ?: return
                        navActive = true
                        extractFromGNaviPath(cl, gNaviPath)
                    }
                },
            )
        }
    }

    // -------------------------------------------------------------------------
    // 3. Eyrie NaviManager -> registerEventReceiver / createPathResult / setGpsInfo
    //    Covers Walk / Ride / AIExplorer / Drive uniformly!
    // -------------------------------------------------------------------------

    private fun hookNaviManager(cl: ClassLoader) {
        val naviMgrClass = findClassOrNull("com.autonavi.jni.eyrie.amap.tbt.NaviManager", cl) ?: return

        // Hook createPathResult(int[] pathIds) -> long ptr
        runCatching {
            XposedBridge.hookAllMethods(
                naviMgrClass,
                "createPathResult",
                object : XC_MethodHook() {
                    override fun afterHookedMethod(param: MethodHookParam) {
                        val ptr = (param.result as? Number)?.toLong() ?: return
                        if (ptr == 0L) return
                        val ids = param.args.firstOrNull() as? IntArray
                        val pathId = ids?.firstOrNull()?.toLong() ?: 0L
                        extractFromCalcRoutePtr(cl, ptr, pathId, "NaviManager.createPathResult")
                    }
                },
            )
        }

        // Hook registerEventReceiver(NaviEventReceiver) -> onNaviEvent(String json)
        runCatching {
            XposedBridge.hookAllMethods(
                naviMgrClass,
                "registerEventReceiver",
                object : XC_MethodHook() {
                    override fun beforeHookedMethod(param: MethodHookParam) {
                        val receiver = param.args.firstOrNull() ?: return
                        val rClass = receiver.javaClass
                        if (hookedReceiverClasses.add(rClass.name)) {
                            XposedBridge.hookAllMethods(
                                rClass,
                                "onNaviEvent",
                                object : XC_MethodHook() {
                                    override fun beforeHookedMethod(p: MethodHookParam) {
                                        val jsonStr = p.args.firstOrNull() as? String ?: return
                                        handleEyrieNaviEvent(cl, jsonStr)
                                    }
                                },
                            )
                            log("Hooked NaviEventReceiver: ${rClass.name}")
                        }
                    }
                },
            )
        }

        // Hook setGpsInfo / setGpsInformation(int, double lon, double lat, double speed, double bearing, ...)
        for (mName in listOf("setGpsInfo", "setGpsInformation")) {
            runCatching {
                XposedBridge.hookAllMethods(
                    naviMgrClass,
                    mName,
                    object : XC_MethodHook() {
                        override fun beforeHookedMethod(param: MethodHookParam) {
                            if (param.args.size < 5) return
                            val a1 = (param.args[1] as? Number)?.toDouble() ?: return
                            val a2 = (param.args[2] as? Number)?.toDouble() ?: return
                            val speed = (param.args[3] as? Number)?.toDouble() ?: 0.0
                            val bearing = (param.args[4] as? Number)?.toDouble() ?: 0.0
                            val (lat, lng) = normalizeLatLngOrder(a1, a2) ?: return
                            emitLocationThrottled(lat, lng, bearing.toFloat(), speed.toFloat(), "AmapJNI.NaviManager")
                        }
                    },
                )
            }
        }
    }

    // -------------------------------------------------------------------------
    // 4. LocManager -> addLocListener -> LocListener.updateNaviInfo(LocInfo)
    // -------------------------------------------------------------------------

    private fun hookLocManager(cl: ClassLoader) {
        val locMgrClass = findClassOrNull("com.autonavi.jni.ae.pos.LocManager", cl) ?: return
        runCatching {
            XposedBridge.hookAllMethods(
                locMgrClass,
                "addLocListener",
                object : XC_MethodHook() {
                    override fun beforeHookedMethod(param: MethodHookParam) {
                        val listener = param.args.firstOrNull() ?: return
                        val lClass = listener.javaClass
                        if (hookedLocClasses.add(lClass.name)) {
                            XposedBridge.hookAllMethods(
                                lClass,
                                "updateNaviInfo",
                                object : XC_MethodHook() {
                                    override fun beforeHookedMethod(p: MethodHookParam) {
                                        val locInfo = p.args.firstOrNull() ?: return
                                        extractAndEmitLocInfo(locInfo)
                                    }
                                },
                            )
                            log("Hooked LocListener: ${lClass.name}")
                        }
                    }
                },
            )
        }
    }

    // -------------------------------------------------------------------------
    // Native route & location extraction helpers
    // -------------------------------------------------------------------------

    private fun handleCalcRouteResult(calcResult: Any, source: String) {
        runCatching {
            val count = (XposedHelpers.callMethod(calcResult, "getPathCount") as? Number)?.toInt() ?: 0
            if (count <= 0) return
            for (i in 0 until count.coerceAtMost(4)) {
                val route = XposedHelpers.callMethod(calcResult, "getRoute", i) ?: continue
                val extracted = extractRouteObject(route, source) ?: continue
                routeCache[extracted.pathId] = extracted
                if (i == 0) {
                    currentPathId = extracted.pathId
                    sendRouteBroadcast(extracted, active = navActive)
                }
            }
        }.onFailure {
            log("handleCalcRouteResult error: ${it.message}")
        }
    }

    private fun extractFromCalcRoutePtr(cl: ClassLoader, ptr: Long, pathIdHint: Long, source: String) {
        if (ptr == 0L) return
        runCatching {
            val crrClass = findClassOrNull("com.autonavi.jni.ae.route.route.CalcRouteResult", cl) ?: return
            val crr = crrClass.getDeclaredConstructor().newInstance()
            XposedHelpers.callMethod(crr, "setPtr", ptr)
            val count = (XposedHelpers.callMethod(crr, "getPathCount") as? Number)?.toInt() ?: 0
            if (count > 0) {
                val route = XposedHelpers.callMethod(crr, "getRoute", 0)
                if (route != null) {
                    val extracted = extractRouteObject(route, source, pathIdHint)
                    if (extracted != null) {
                        routeCache[extracted.pathId] = extracted
                        currentPathId = extracted.pathId
                        sendRouteBroadcast(extracted, active = true)
                        return
                    }
                }
            }
            // Fallback: ptr might be a direct Route* handle
            val routeClass = findClassOrNull("com.autonavi.jni.ae.route.route.Route", cl) ?: return
            val route = routeClass.getDeclaredConstructor(Long::class.javaPrimitiveType).newInstance(ptr)
            val extracted = extractRouteObject(route, "$source(RoutePtr)", pathIdHint)
            if (extracted != null) {
                routeCache[extracted.pathId] = extracted
                currentPathId = extracted.pathId
                sendRouteBroadcast(extracted, active = true)
            }
        }.onFailure {
            log("extractFromCalcRoutePtr error: ${it.message}")
        }
    }

    private fun tryFetchRouteByPathId(cl: ClassLoader, pathId: Long, source: String) {
        if (pathId == 0L) return
        routeCache[pathId]?.let {
            sendRouteBroadcast(it, active = true)
            return
        }
        runCatching {
            val naviMgrClass = findClassOrNull("com.autonavi.jni.eyrie.amap.tbt.NaviManager", cl) ?: return
            val ptr = (XposedHelpers.callStaticMethod(
                naviMgrClass,
                "createPathResult",
                intArrayOf(pathId.toInt()),
            ) as? Number)?.toLong() ?: 0L
            if (ptr != 0L) {
                try {
                    extractFromCalcRoutePtr(cl, ptr, pathId, "$source->createPathResult")
                } finally {
                    runCatching {
                        XposedHelpers.callStaticMethod(naviMgrClass, "releasePathResult", ptr)
                    }
                }
            }
        }
    }

    private fun extractFromGNaviPath(cl: ClassLoader, gNaviPath: Any) {
        runCatching {
            val ptrs = runCatching { XposedHelpers.getObjectField(gNaviPath, "pathPtrs") as? LongArray }.getOrNull()
            if (ptrs != null && ptrs.isNotEmpty() && ptrs[0] != 0L) {
                extractFromCalcRoutePtr(cl, ptrs[0], 0L, "GuideService.setNaviPath")
                return
            }
            val calRouteResult = runCatching { XposedHelpers.getObjectField(gNaviPath, "calRouteResult") }.getOrNull()
            if (calRouteResult != null) {
                handleCalcRouteResult(calRouteResult, "GuideService.setNaviPath")
            }
        }
    }

    private fun handleEyrieNaviEvent(cl: ClassLoader, jsonStr: String) {
        if (jsonStr.length < 10) return
        runCatching {
            val root = JSONObject(jsonStr)
            val eventType = root.optInt("eventType", -1)
            val dataStr = root.optString("data", "")
            val dataObj = if (dataStr.startsWith("{")) runCatching { JSONObject(dataStr) }.getOrNull() else null

            // Extract pathID if present in root or nested data/routeParam
            var pathId = root.optLong("pathID", root.optLong("pathId", 0L))
            if (pathId == 0L && dataObj != null) {
                pathId = dataObj.optLong("pathID", dataObj.optLong("pathId", 0L))
                if (pathId == 0L) {
                    val pathsInfo = dataObj.optJSONObject("routeParam")?.optJSONArray("paths_info")
                    if (pathsInfo != null && pathsInfo.length() > 0) {
                        val first = pathsInfo.optJSONObject(0)
                        pathId = first?.optLong("pathID", first.optLong("path_id", 0L)) ?: 0L
                    }
                }
            }

            if (pathId != 0L && pathId != currentPathId) {
                navActive = true
                currentPathId = pathId
                tryFetchRouteByPathId(cl, pathId, "EyrieEvent($eventType)")
            } else if (dataObj != null && dataObj.has("naviid") && !navActive) {
                navActive = true
                reemitCurrentRoute()
            }
        }
    }

    private fun extractRouteObject(route: Any, source: String, pathIdFallback: Long = 0L): ExtractedRoute? {
        val segCount = (XposedHelpers.callMethod(route, "getSegmentCount") as? Number)?.toInt() ?: 0
        if (segCount <= 0) return null

        val pathId = runCatching {
            (XposedHelpers.callMethod(route, "getPathId") as? Number)?.toLong() ?: 0L
        }.getOrDefault(0L).takeIf { it != 0L }
            ?: runCatching {
                (XposedHelpers.callMethod(route, "getRouteId") as? Number)?.toLong() ?: 0L
            }.getOrDefault(0L).takeIf { it != 0L }
            ?: pathIdFallback

        val latLngList = ArrayList<Double>(256)
        val stepsArr = JSONArray()

        for (i in 0 until segCount.coerceAtMost(200)) {
            val seg = XposedHelpers.callMethod(route, "getSegment", i) ?: continue
            val coors = XposedHelpers.callMethod(seg, "getSegCoor") as? DoubleArray ?: continue
            if (coors.size < 2) continue

            var firstLat = Double.NaN
            var firstLng = Double.NaN
            var idx = 0
            while (idx + 1 < coors.size) {
                val pair = normalizeLatLngOrder(coors[idx], coors[idx + 1])
                if (pair != null) {
                    val (lat, lng) = pair
                    if (firstLat.isNaN()) {
                        firstLat = lat
                        firstLng = lng
                    }
                    // Deduplicate consecutive identical points
                    val n = latLngList.size
                    if (n < 2 || abs(latLngList[n - 2] - lat) > 1e-6 || abs(latLngList[n - 1] - lng) > 1e-6) {
                        latLngList.add(lat)
                        latLngList.add(lng)
                    }
                }
                idx += 2
            }

            if (!firstLat.isNaN()) {
                val mainAction = runCatching {
                    (XposedHelpers.callMethod(seg, "getMainAction") as? Number)?.toInt() ?: 0
                }.getOrDefault(0)
                val roadName = runCatching {
                    val lc = (XposedHelpers.callMethod(seg, "getLinkCount") as? Number)?.toInt() ?: 0
                    if (lc > 0) {
                        val link = XposedHelpers.callMethod(seg, "getLink", 0)
                        (XposedHelpers.callMethod(link, "getLinkRoadName") as? String).orEmpty()
                    } else {
                        ""
                    }
                }.getOrDefault("")
                stepsArr.put(
                    JSONObject()
                        .put("lat", firstLat)
                        .put("lng", firstLng)
                        .put("action", mainAction)
                        .put("road", roadName),
                )
            }
        }

        val totalPts = latLngList.size / 2
        if (totalPts < 2) return null

        // Decimate gently only if route is extremely long (>600 vertices) so Intent stays compact
        val finalCoords = if (totalPts <= MAX_EMIT_POINTS) {
            latLngList.toDoubleArray()
        } else {
            val out = DoubleArray(MAX_EMIT_POINTS * 2)
            val step = (totalPts - 1).toDouble() / (MAX_EMIT_POINTS - 1).toDouble()
            for (k in 0 until MAX_EMIT_POINTS) {
                val srcIdx = (k * step).toInt().coerceIn(0, totalPts - 1)
                out[k * 2] = latLngList[srcIdx * 2]
                out[k * 2 + 1] = latLngList[srcIdx * 2 + 1]
            }
            out
        }

        log("Extracted native Amap route: pathId=$pathId pts=${finalCoords.size / 2} (raw=$totalPts) steps=${stepsArr.length()} via $source")
        return ExtractedRoute(
            pathId = pathId,
            coordsLatLng = finalCoords,
            stepsJson = stepsArr.toString(),
            source = source,
        )
    }

    private fun extractAndEmitLocInfo(locInfo: Any) {
        runCatching {
            val speed = runCatching { (XposedHelpers.getFloatField(locInfo, "speed")) }.getOrDefault(0f)
            val course = runCatching { (XposedHelpers.getFloatField(locInfo, "course")) }.getOrDefault(0f)

            // Prefer map-matched coordinate from matchInfos[0].stPos, fallback to stPos
            var lat = Double.NaN
            var lng = Double.NaN
            val matchInfos = runCatching { XposedHelpers.getObjectField(locInfo, "matchInfos") as? Array<*> }.getOrNull()
            val posObj = matchInfos?.firstOrNull()?.let { m ->
                runCatching { XposedHelpers.getObjectField(m, "stPos") }.getOrNull()
            } ?: runCatching { XposedHelpers.getObjectField(locInfo, "stPos") }.getOrNull()

            if (posObj != null) {
                val lonVal = runCatching { (XposedHelpers.getDoubleField(posObj, "lon")) }.getOrNull()
                    ?: runCatching { (XposedHelpers.getIntField(posObj, "x")).toDouble() }.getOrNull()
                val latVal = runCatching { (XposedHelpers.getDoubleField(posObj, "lat")) }.getOrNull()
                    ?: runCatching { (XposedHelpers.getIntField(posObj, "y")).toDouble() }.getOrNull()
                if (lonVal != null && latVal != null) {
                    val norm = normalizeLatLngOrder(lonVal, latVal)
                    if (norm != null) {
                        lat = norm.first
                        lng = norm.second
                    }
                }
            }
            if (!lat.isNaN() && !lng.isNaN()) {
                emitLocationThrottled(lat, lng, course, speed, "AmapJNI.LocManager")
            }
        }
    }

    private fun normalizeLatLngOrder(a: Double, b: Double): Pair<Double, Double>? {
        if (!a.isFinite() || !b.isFinite()) return null
        // Check P20 pixel coordinates (> 1e7)
        if (a > 10_000_000.0 && b > 10_000_000.0) {
            return amapP20ToLatLng(a, b)
        }
        // Standard degrees: China lng ~ 72..138, lat ~ 1..56
        if (a in 70.0..140.0 && b in 0.5..60.0) return b to a
        if (b in 70.0..140.0 && a in 0.5..60.0) return a to b
        if (a in -180.0..180.0 && b in -85.0..85.0 && (abs(a) > 0.01 || abs(b) > 0.01)) {
            return b to a
        }
        return null
    }

    private fun amapP20ToLatLng(p20X: Double, p20Y: Double): Pair<Double, Double>? {
        val world = 268_435_456.0
        if (p20X <= 0.0 || p20Y <= 0.0 || p20X >= world || p20Y >= world) return null
        val lng = (p20X / world) * 360.0 - 180.0
        val n = PI - (2.0 * PI * p20Y) / world
        val lat = Math.toDegrees(atan2(0.5 * (exp(n) - exp(-n)), 1.0))
        return if (lat in -85.0..85.0 && lng in -180.0..180.0) lat to lng else null
    }

    private fun reemitCurrentRoute() {
        val route = routeCache[currentPathId] ?: routeCache.values.firstOrNull() ?: return
        sendRouteBroadcast(route, active = navActive)
    }

    private fun sendRouteBroadcast(route: ExtractedRoute, active: Boolean) {
        val ctx = resolveContext() ?: return
        runCatching {
            val intent = Intent(ACTION_AMAP_XPOSED_NAV)
                .setPackage(COMPANION_PKG)
                .putExtra(EXTRA_TYPE, "route")
                .putExtra(EXTRA_ACTIVE, active)
                .putExtra(EXTRA_PATH_ID, route.pathId)
                .putExtra(EXTRA_COORDS, route.coordsLatLng)
                .putExtra(EXTRA_STEPS_JSON, route.stepsJson)
                .putExtra(EXTRA_SOURCE, route.source)
                .putExtra(EXTRA_TS, System.currentTimeMillis())
            ctx.sendBroadcast(intent)
        }
    }

    private fun emitLocationThrottled(lat: Double, lng: Double, bearing: Float, speed: Float, source: String) {
        val now = System.currentTimeMillis()
        if (now - lastLocEmitMs < LOC_THROTTLE_MS) return
        lastLocEmitMs = now
        val ctx = resolveContext() ?: return
        runCatching {
            val intent = Intent(ACTION_AMAP_XPOSED_NAV)
                .setPackage(COMPANION_PKG)
                .putExtra(EXTRA_TYPE, "location")
                .putExtra(EXTRA_ACTIVE, navActive)
                .putExtra(EXTRA_LAT, lat)
                .putExtra(EXTRA_LNG, lng)
                .putExtra(EXTRA_BEARING, bearing)
                .putExtra(EXTRA_SPEED, speed)
                .putExtra(EXTRA_SOURCE, source)
                .putExtra(EXTRA_TS, now)
            ctx.sendBroadcast(intent)
        }
    }

    private fun sendStopBroadcast() {
        val ctx = resolveContext() ?: return
        runCatching {
            val intent = Intent(ACTION_AMAP_XPOSED_NAV)
                .setPackage(COMPANION_PKG)
                .putExtra(EXTRA_TYPE, "stop")
                .putExtra(EXTRA_ACTIVE, false)
                .putExtra(EXTRA_TS, System.currentTimeMillis())
            ctx.sendBroadcast(intent)
        }
    }

    private fun findClassOrNull(name: String, cl: ClassLoader): Class<*>? =
        runCatching { XposedHelpers.findClass(name, cl) }.getOrNull()

    private fun log(msg: String) {
        runCatching { XposedBridge.log("[$TAG] $msg") }
    }
}
