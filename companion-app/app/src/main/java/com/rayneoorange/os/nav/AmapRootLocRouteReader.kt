package com.rayneoorange.os.nav

import android.annotation.SuppressLint
import android.content.Context
import android.location.Location
import android.location.LocationManager
import com.rayneoorange.os.root.ArtSeekClient
import com.rayneoorange.os.root.ArtSeekWire
import org.json.JSONArray
import org.json.JSONObject
import kotlin.math.abs

/**
 * Snapshot of active navigation route extracted from Amap memory via ArtSeek Root.
 * Root ONLY extracts location & route geometry/destination — never fragile UI view trees.
 */
data class RootRouteSnapshot(
    val active: Boolean,
    val points: List<GeoPoint>,
    val destination: GeoPoint? = null,
    val destinationName: String = "",
    val travelMode: NavTravelMode = NavTravelMode.WALK,
    val sourceDetail: String = "",
)

/**
 * Minimal, resilient Root (ArtSeek) reader that ONLY reads:
 * 1. Current position (latitude, longitude, heading, speed) from Amap process memory,
 *    with automatic fallback to Android system GPS (WGS-84 -> GCJ-02).
 * 2. Current navigation route polyline or destination coordinate from Amap process memory.
 *
 * All map rendering (3D & 2D), nearby buildings, POIs, road names, and route-step enrichment
 * are delegated to ReadyAMapSDK (`AmapSdkMapEngine`).
 */
class AmapRootLocRouteReader(
    private val context: Context,
    private val artSeekClient: ArtSeekClient,
) {
    companion object {
        const val PKG_AMAP = "com.autonavi.minimap"

        private val LOCATION_SCAN_PATTERNS = listOf(
            "com.amap.location.sdkh.base.type.location.AmapLocation",
            "com.amap.location.sdkh.base.type.location.AmapLocationMatch",
            "*AmapLocation*",
            "*AMapLocation*",
            "*NaviLocation*",
        )

        private val ROUTE_SCAN_PATTERNS = listOf(
            "*CalcRouteResult*",
            "*NaviPath*",
            "*RoutePath*",
            "*NavigationPath*",
            "*PathResult*",
        )

        private val LAT_KEYS = listOf("latitude", "mLatitude", "lat", "mLat", "coordY")
        private val LNG_KEYS = listOf("longitude", "mLongitude", "lon", "lng", "mLon", "mLng", "coordX")
        private val TIME_KEYS = listOf("locationUtcTime", "osTickMillis", "locationTickTime", "time", "timestamp")
        private val BEARING_KEYS = listOf("bearing", "mBearing", "heading", "mHeading", "course", "mCourse", "dir", "mDir", "angle")
        private val SPEED_KEYS = listOf("speed", "mSpeed", "curSpeed")
        private val P20_X_KEYS = listOf("x", "mX", "p20x", "pixelX", "mPixelX")
        private val P20_Y_KEYS = listOf("y", "mY", "p20y", "pixelY", "mPixelY")

        private val COORD_LIST_KEYS = listOf(
            "coordList",
            "mCoordList",
            "points",
            "mPoints",
            "routePoints",
            "mRoutePoints",
            "pathPoints",
            "mPathPoints",
            "polyline",
            "mPolyline",
            "shapePoints",
            "geoPoints",
            "mGeoPoints",
            "coords",
            "mCoords",
        )

        private val DEST_KEYS = listOf(
            "toPOI",
            "mSharedEndPOI",
            "lastPoint",
            "endPoint",
            "mEndPoint",
            "toPoi",
            "mToPoi",
            "destPoint",
            "mDestPoint",
            "destination",
            "mDestination",
            "endPoi",
            "mEndPoi",
            "endPOI",
        )

        /**
         * Parses an ArtSeek `query` dump response to extract the most recent valid GCJ-02 [LocationFix]
         * (selecting the newest `locationUtcTime` / `osTickMillis` among live AmapLocation instances).
         */
        internal fun parseLocationFromQuery(queryJson: JSONObject): LocationFix? {
            if (queryJson.has("ok") && !queryJson.optBoolean("ok", false)) return null
            val objs = ArrayList<JSONObject>()
            collectObjects(queryJson.opt("data"), objs, maxDepth = 4)
            var best: LocationFix? = null
            var bestTime = Long.MIN_VALUE
            for (obj in objs) {
                val base = obj.optJSONObject("fields") ?: obj
                val pt = extractGeoPoint(base) ?: continue
                val bearing = firstDouble(base, BEARING_KEYS)?.toFloat()?.takeIf { it.isFinite() } ?: 0f
                val speed = firstDouble(base, SPEED_KEYS)?.toFloat()?.takeIf { it.isFinite() && it >= 0f } ?: 0f
                val locTime = firstLong(base, TIME_KEYS) ?: 0L
                val fix = LocationFix(
                    point = pt,
                    headingDeg = ((bearing % 360f) + 360f) % 360f,
                    speedMs = speed,
                    timestampMs = if (locTime > 0L) locTime else System.currentTimeMillis(),
                    source = "高德 Root 定位",
                )
                if (best == null || locTime > bestTime || (locTime == bestTime && speed > best.speedMs)) {
                    best = fix
                    bestTime = locTime
                }
            }
            return best
        }

        /**
         * Parses Amap AJX3 `PageBundle.mMap` (`ArrayMap.mArray` key-value pairs) containing `"jsData"`
         * (used by Amap 17.x `AIExplorer.page.js`, Foot/Ride/Car AJX3 navigation pages) into a
         * [RootRouteSnapshot] with exact GCJ-02 destination coordinates and travel mode.
         */
        internal fun parseRouteFromAjxBundleMap(
            mapDumpJson: JSONObject,
            pageClassHint: String = "",
            pageUrlHint: String = "",
        ): RootRouteSnapshot? {
            if (mapDumpJson.has("ok") && !mapDumpJson.optBoolean("ok", false)) return null
            val data = mapDumpJson.optJSONObject("data") ?: mapDumpJson
            val mArray = data.optJSONArray("mArray") ?: return null
            var jsDataRaw: String? = null
            var bundleUrl: String = pageUrlHint
            var i = 0
            while (i + 1 < mArray.length()) {
                val key = mArray.optString(i, "")
                if (key == "jsData") {
                    jsDataRaw = mArray.optString(i + 1, "").takeIf { it.isNotBlank() && it != "null" }
                } else if (key == "url" && bundleUrl.isBlank()) {
                    bundleUrl = mArray.optString(i + 1, "").takeIf { it != "null" }.orEmpty()
                }
                i += 2
            }
            if (jsDataRaw.isNullOrBlank()) return null
            return parseRouteFromAjxJsData(jsDataRaw, pageClassHint, bundleUrl)
        }

        internal fun parseRouteFromAjxJsData(
            jsDataRaw: String,
            pageClassHint: String = "",
            pageUrlHint: String = "",
        ): RootRouteSnapshot? {
            val js = runCatching { JSONObject(jsDataRaw) }.getOrNull() ?: return null
            val fromStr = js.optString("from", "").lowercase()
            val combinedHint = "$pageClassHint $pageUrlHint $fromStr".lowercase()
            val travelMode = when {
                combinedHint.contains("foot") || combinedHint.contains("walk") -> NavTravelMode.WALK
                combinedHint.contains("ride") || combinedHint.contains("bike") || combinedHint.contains("elec") -> NavTravelMode.RIDE
                else -> NavTravelMode.DRIVE
            }

            // `pointInfo` may be a nested JSON string OR a JSONObject
            val pointInfoObj: JSONObject? = when (val pi = js.opt("pointInfo")) {
                is JSONObject -> pi
                is String -> runCatching { JSONObject(pi) }.getOrNull()
                else -> null
            }

            val endObj = pointInfoObj?.optJSONObject("endPoint")
                ?: js.optJSONObject("endPoint")
                ?: js.optJSONObject("endPoi")
                ?: js.optJSONObject("toPoi")
                ?: js.optJSONObject("toPOI")
                ?: return null

            val destPt = extractGeoPoint(endObj)
                ?: endObj.optJSONObject("point")?.let { extractGeoPoint(it) }
                ?: return null
            val destName = endObj.optString("name", "").trim()

            return RootRouteSnapshot(
                active = true,
                points = emptyList(),
                destination = destPt,
                destinationName = destName,
                travelMode = travelMode,
                sourceDetail = if (destName.isNotBlank()) "高德导航 -> $destName" else "高德 AJX 导航目的地",
            )
        }

        /**
         * Extracts active navigation destination / route geometry directly from an ArtSeek `dumpobj`
         * of Amap's live top navigation page (e.g. `AjxRouteCarNaviPage`, `AjxFootNaviPage`,
         * `AjxRideNaviPage`), reading verified `toPOI` / `mSharedEndPOI` / `lastPoint` `GeoPoint`
         * (including Amap 20-level pixel coordinates).
         */
        internal fun parseRouteFromNavPageDump(
            pageDumpJson: JSONObject,
            pageClassHint: String = "",
            pageUrlHint: String = "",
        ): RootRouteSnapshot? {
            if (pageDumpJson.has("ok") && !pageDumpJson.optBoolean("ok", false)) return null
            val combinedHint = "$pageClassHint $pageUrlHint".lowercase()
            val travelMode = when {
                combinedHint.contains("foot") || combinedHint.contains("walk") -> NavTravelMode.WALK
                combinedHint.contains("ride") || combinedHint.contains("bike") || combinedHint.contains("elec") -> NavTravelMode.RIDE
                else -> NavTravelMode.DRIVE
            }
            val root = pageDumpJson.optJSONObject("data") ?: pageDumpJson
            val objs = ArrayList<JSONObject>()
            collectObjects(root, objs, maxDepth = 4)

            var destPt: GeoPoint? = null
            var destName = ""

            for (obj in objs) {
                val base = obj.optJSONObject("fields") ?: obj
                for (dk in DEST_KEYS) {
                    val destObj = base.optJSONObject(dk) ?: continue
                    val destBase = destObj.optJSONObject("fields") ?: destObj
                    val pt = extractGeoPoint(destBase)
                        ?: destBase.optJSONObject("point")?.let { extractGeoPoint(it) }
                        ?: destBase.optJSONObject("mPoint")?.let { extractGeoPoint(it) }
                    if (pt != null) {
                        destPt = pt
                        destName = destBase.optString("name", destBase.optString("mName", "")).trim()
                        break
                    }
                }
                if (destPt != null) break
            }

            if (destPt != null) {
                return RootRouteSnapshot(
                    active = true,
                    points = emptyList(),
                    destination = destPt,
                    destinationName = destName,
                    travelMode = travelMode,
                    sourceDetail = "高德导航页目的地",
                )
            }
            return null
        }

        /**
         * Parses an ArtSeek `query` dump response to extract a real GCJ-02 route polyline
         * or destination point from Amap's route/path objects.
         */
        internal fun parseRouteFromQuery(
            queryJson: JSONObject,
            defaultTravelMode: NavTravelMode = NavTravelMode.WALK,
        ): RootRouteSnapshot? {
            if (queryJson.has("ok") && !queryJson.optBoolean("ok", false)) return null
            val objs = ArrayList<JSONObject>()
            collectObjects(queryJson.opt("data"), objs, maxDepth = 5)
            var bestPoints: List<GeoPoint> = emptyList()
            var destPt: GeoPoint? = null
            var destName = ""
            var detectedMode = defaultTravelMode

            for (obj in objs) {
                val cls = obj.optString("\$class", obj.optString("className", "")).lowercase()
                if (cls.contains("foot") || cls.contains("walk")) detectedMode = NavTravelMode.WALK
                else if (cls.contains("ride") || cls.contains("bike")) detectedMode = NavTravelMode.RIDE
                else if (cls.contains("drive") || cls.contains("car")) detectedMode = NavTravelMode.DRIVE

                val base = obj.optJSONObject("fields") ?: obj

                // 1. Look for explicit coordinate arrays
                for (key in COORD_LIST_KEYS) {
                    val arr = base.optJSONArray(key) ?: continue
                    val parsed = parseGeoPointArray(arr)
                    if (parsed.size > bestPoints.size) {
                        bestPoints = parsed
                    }
                }

                // 2. Also inspect nested step/segment lists that carry sub-polylines
                for (segKey in listOf("steps", "mSteps", "segments", "mSegments", "links", "mLinks")) {
                    val segArr = base.optJSONArray(segKey) ?: continue
                    val merged = ArrayList<GeoPoint>()
                    for (i in 0 until segArr.length().coerceAtMost(120)) {
                        val segObj = segArr.optJSONObject(i) ?: continue
                        val segBase = segObj.optJSONObject("fields") ?: segObj
                        for (ck in COORD_LIST_KEYS) {
                            val subArr = segBase.optJSONArray(ck) ?: continue
                            merged.addAll(parseGeoPointArray(subArr))
                        }
                    }
                    if (merged.size > bestPoints.size) {
                        bestPoints = merged
                    }
                }

                // 3. Look for destination point / POI
                if (destPt == null) {
                    for (dk in DEST_KEYS) {
                        val destObj = base.optJSONObject(dk) ?: continue
                        val destBase = destObj.optJSONObject("fields") ?: destObj
                        val pt = extractGeoPoint(destBase)
                            ?: destBase.optJSONObject("point")?.let { extractGeoPoint(it) }
                            ?: destBase.optJSONObject("mPoint")?.let { extractGeoPoint(it) }
                        if (pt != null) {
                            destPt = pt
                            destName = destBase.optString("name", destBase.optString("mName", "")).trim()
                            break
                        }
                    }
                }
            }

            if (bestPoints.size >= 2) {
                return RootRouteSnapshot(
                    active = true,
                    points = bestPoints,
                    destination = destPt ?: bestPoints.last(),
                    destinationName = destName,
                    travelMode = detectedMode,
                    sourceDetail = "高德 Root 路径 (${bestPoints.size}点)",
                )
            }
            if (destPt != null) {
                return RootRouteSnapshot(
                    active = true,
                    points = emptyList(),
                    destination = destPt,
                    destinationName = destName,
                    travelMode = detectedMode,
                    sourceDetail = "高德 Root 目的地",
                )
            }
            return null
        }

        internal fun extractGeoPoint(obj: JSONObject): GeoPoint? {
            val rawLat = firstDouble(obj, LAT_KEYS)
            val rawLng = firstDouble(obj, LNG_KEYS)
            if (rawLat != null && rawLng != null) {
                normalizeLatLng(rawLat, rawLng)?.let { return it }
            }
            val p20x = firstLong(obj, P20_X_KEYS)
            val p20y = firstLong(obj, P20_Y_KEYS)
            if (p20x != null && p20y != null && p20x > 10_000_000L && p20y > 10_000_000L) {
                NavGeoMath.amapP20ToGcj02(p20x, p20y)?.let { return it }
            }
            return null
        }

        internal fun normalizeLatLng(rawLat: Double, rawLng: Double): GeoPoint? {
            if (!rawLat.isFinite() || !rawLng.isFinite()) return null
            if (abs(rawLat) < 1e-4 && abs(rawLng) < 1e-4) return null
            // Standard decimal degrees
            if (rawLat in -85.0..85.0 && rawLng in -180.0..180.0) {
                return GeoPoint(rawLat, rawLng).takeIf { it.isValid() }
            }
            // Microdegrees (1e6)
            val lat1e6 = rawLat / 1_000_000.0
            val lng1e6 = rawLng / 1_000_000.0
            if (lat1e6 in -85.0..85.0 && lng1e6 in -180.0..180.0) {
                return GeoPoint(lat1e6, lng1e6).takeIf { it.isValid() }
            }
            // 1e7 scaled degrees
            val lat1e7 = rawLat / 10_000_000.0
            val lng1e7 = rawLng / 10_000_000.0
            if (lat1e7 in -85.0..85.0 && lng1e7 in -180.0..180.0) {
                return GeoPoint(lat1e7, lng1e7).takeIf { it.isValid() }
            }
            return null
        }

        private fun parseGeoPointArray(arr: JSONArray): List<GeoPoint> {
            val out = ArrayList<GeoPoint>(arr.length().coerceAtMost(256))
            for (i in 0 until arr.length().coerceAtMost(512)) {
                val elem = arr.opt(i) ?: continue
                when (elem) {
                    is JSONObject -> {
                        val base = elem.optJSONObject("fields") ?: elem
                        val pt = extractGeoPoint(base)
                        if (pt != null) out += pt
                    }
                    is Number -> {
                        // Interleaved [lng, lat, lng, lat, ...] or [lat, lng, ...]
                        if (i % 2 == 0 && i + 1 < arr.length()) {
                            val a = elem.toDouble()
                            val b = (arr.opt(i + 1) as? Number)?.toDouble() ?: continue
                            val pt = if (abs(a) > 70.0 && abs(b) < 60.0) {
                                normalizeLatLng(b, a)
                            } else {
                                normalizeLatLng(a, b)
                            }
                            if (pt != null) out += pt
                        }
                    }
                }
            }
            return out
        }

        private fun collectObjects(node: Any?, out: MutableList<JSONObject>, maxDepth: Int) {
            if (node == null || maxDepth < 0 || out.size >= 180) return
            when (node) {
                is JSONArray -> {
                    for (i in 0 until node.length().coerceAtMost(64)) {
                        collectObjects(node.opt(i), out, maxDepth - 1)
                    }
                }
                is JSONObject -> {
                    if (node.has("items") || node.has("results")) {
                        collectObjects(node.opt("items"), out, maxDepth)
                        collectObjects(node.opt("results"), out, maxDepth)
                    } else {
                        out += node
                        val target = node.optJSONObject("fields") ?: node
                        if (maxDepth > 0) {
                            val keys = target.keys()
                            while (keys.hasNext() && out.size < 180) {
                                val k = keys.next()
                                if (k.startsWith("$") || k == "meta" || k == "error") continue
                                val child = target.opt(k)
                                if (child is JSONObject) {
                                    collectObjects(child, out, maxDepth - 1)
                                }
                            }
                        }
                    }
                }
            }
        }

        private fun firstDouble(obj: JSONObject, keys: List<String>): Double? {
            for (k in keys) {
                if (!obj.has(k) || obj.isNull(k)) continue
                when (val v = obj.opt(k)) {
                    is Number -> return v.toDouble()
                    is String -> v.trim().toDoubleOrNull()?.let { return it }
                }
            }
            return null
        }

        private fun firstLong(obj: JSONObject, keys: List<String>): Long? {
            for (k in keys) {
                if (!obj.has(k) || obj.isNull(k)) continue
                when (val v = obj.opt(k)) {
                    is Number -> return v.toLong()
                    is String -> v.trim().toLongOrNull()?.let { return it }
                }
            }
            return null
        }
    }

    /**
     * Reads current ego position: prefers Amap process memory via ArtSeek Root,
     * falling back transparently to Android system GPS (converted WGS-84 -> GCJ-02).
     */
    suspend fun readCurrentLocation(useRoot: Boolean): LocationFix? {
        if (useRoot && artSeekClient.ensureConnected()) {
            for (pattern in LOCATION_SCAN_PATTERNS) {
                val spec = ArtSeekWire.buildScanDumpQuerySpec(
                    typePattern = pattern,
                    limit = 12,
                    dumpDepth = 1,
                    collection = true,
                )
                val q = artSeekClient.query(PKG_AMAP, spec).getOrNull() ?: continue
                parseLocationFromQuery(q)?.let { return it }
            }
        }
        return readSystemGpsLocation()
    }

    /**
     * Extracts destination/route directly from Amap's live top navigation page object address
     * (obtained from `PageStack.d[last].b.e.$addr`), falling back to route object scan if needed.
     */
    suspend fun readRouteFromTopNavPage(
        pageObjAddr: String?,
        pageClass: String = "",
        pageUrl: String = "",
        pageParamsAddr: String? = null,
    ): RootRouteSnapshot? {
        if (!artSeekClient.ensureConnected()) return null

        // 1. Primary for Amap 17.x AJX3 navigation pages (`AIExplorer.page.js`, Foot/Ride/Car AJX3):
        //    PageParams (`a.j`) -> `b.CUSCTOM_BUNDLE.mMap` (`ArrayMap`) -> `"jsData"` JSON!
        if (!pageParamsAddr.isNullOrBlank()) {
            val paramsDump = artSeekClient.dumpobj(PKG_AMAP, pageParamsAddr, depth = 3).getOrNull()
            val mMapAddr = paramsDump
                ?.optJSONObject("data")
                ?.optJSONObject("b")
                ?.optJSONObject("CUSCTOM_BUNDLE")
                ?.optJSONObject("mMap")
                ?.optString("\$addr", "")
                ?.trim()
                ?.takeIf { it.isNotEmpty() }
            if (mMapAddr != null) {
                val mapDump = artSeekClient.dumpobj(PKG_AMAP, mMapAddr, depth = 2).getOrNull()
                if (mapDump != null) {
                    parseRouteFromAjxBundleMap(mapDump, pageClass, pageUrl)?.let { return it }
                }
            }
        }

        // 2. Native navigation page object (`AjxRouteCarNaviPage.toPOI` / `lastPoint`)
        if (!pageObjAddr.isNullOrBlank()) {
            val dump = artSeekClient.dumpobj(PKG_AMAP, pageObjAddr, depth = 3).getOrNull()
            if (dump != null) {
                parseRouteFromNavPageDump(dump, pageClass, pageUrl)?.let { return it }
            }
        }
        return readActiveRoute()
    }

    /**
     * Reads active navigation route polyline or destination coordinate from Amap memory via ArtSeek Root.
     */
    suspend fun readActiveRoute(defaultTravelMode: NavTravelMode = NavTravelMode.WALK): RootRouteSnapshot? {
        if (!artSeekClient.ensureConnected()) return null
        for (pattern in ROUTE_SCAN_PATTERNS) {
            val spec = ArtSeekWire.buildScanDumpQuerySpec(
                typePattern = pattern,
                limit = 6,
                dumpDepth = 3,
                collection = true,
            )
            val q = artSeekClient.query(PKG_AMAP, spec).getOrNull() ?: continue
            parseRouteFromQuery(q, defaultTravelMode)?.let { return it }
        }
        return null
    }

    @SuppressLint("MissingPermission")
    fun readSystemGpsLocation(): LocationFix? {
        val lm = context.getSystemService(LocationManager::class.java) ?: return null
        val providers = listOf(
            LocationManager.GPS_PROVIDER,
            LocationManager.NETWORK_PROVIDER,
            LocationManager.PASSIVE_PROVIDER,
        )
        var best: Location? = null
        for (p in providers) {
            val loc = runCatching { lm.getLastKnownLocation(p) }.getOrNull() ?: continue
            if (best == null || loc.time > best.time) {
                best = loc
            }
        }
        val chosen = best ?: return null
        val gcj = NavGeoMath.wgs84ToGcj02(chosen.latitude, chosen.longitude)
        if (!gcj.isValid()) return null
        return LocationFix(
            point = gcj,
            headingDeg = if (chosen.hasBearing()) chosen.bearing else 0f,
            speedMs = if (chosen.hasSpeed()) chosen.speed else 0f,
            accuracyM = if (chosen.hasAccuracy()) chosen.accuracy else 15f,
            timestampMs = chosen.time,
            source = "系统 GPS",
        )
    }
}
