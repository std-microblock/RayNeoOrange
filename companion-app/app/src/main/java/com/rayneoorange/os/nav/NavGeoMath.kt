package com.rayneoorange.os.nav

import com.rayneoorange.os.protocol.OrangeProtocol
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.atan2
import kotlin.math.cos
import kotlin.math.hypot
import kotlin.math.roundToInt
import kotlin.math.sin
import kotlin.math.sqrt

/**
 * Geographic coordinate in GCJ-02 (Mars / Amap coordinate system).
 */
data class GeoPoint(
    val lat: Double,
    val lng: Double,
) {
    fun isValid(): Boolean =
        lat.isFinite() && lng.isFinite() &&
            lat in -85.0..85.0 && lng in -180.0..180.0 &&
            (abs(lat) > 0.01 || abs(lng) > 0.01)
}

/**
 * Travel mode for route matching & AMap SDK RouteSearch fallback.
 */
enum class NavTravelMode {
    DRIVE,
    WALK,
    RIDE,
}

/**
 * Real-time ego position fix (GCJ-02).
 */
data class LocationFix(
    val point: GeoPoint,
    val headingDeg: Float,
    val speedMs: Float,
    val accuracyM: Float = 10f,
    val timestampMs: Long = System.currentTimeMillis(),
    val source: String = "GPS",
)

/**
 * Optional step-level turn hint provided by AMap SDK RouteSearch or Amap native route object.
 */
data class RouteStepHint(
    val point: GeoPoint,
    val maneuver: OrangeProtocol.Maneuver,
    val roadName: String,
)

/**
 * Real nearby POI fetched from AMap SDK (`PoiSearch` / `GeocodeSearch`).
 */
data class SdkMapPoi(
    val name: String,
    val point: GeoPoint,
    val typeDes: String = "",
)

/**
 * Real nearby building / block footprint synthesized from AMap SDK `AoiItem` & building POIs.
 */
data class SdkMapBuilding(
    val center: GeoPoint,
    val widthM: Float,
    val depthM: Float,
    val heightM: Float,
    val yawDeg: Float,
    val label: String = "",
)

/**
 * Pure geographic, coordinate-transform, and real-route ego projection engine.
 *
 * All outputs strictly match the glasses `orange-protocol` coordinate conventions:
 * - `+X`: right of ego (decimeters)
 * - `+Z`: forward ahead of ego (decimeters)
 * - `headingCdeg`: clockwise degrees * 100 from North (`0..36000` wrapped to `i16`)
 */
object NavGeoMath {
    private const val EARTH_RADIUS_M = 6_378_137.0
    private const val GCJ_A = 6378245.0
    private const val GCJ_EE = 0.00669342162296594323

    fun isInChinaMainland(lat: Double, lng: Double): Boolean =
        lng in 72.004..137.8347 && lat in 0.8293..55.8271

    /**
     * Converts standard GPS WGS-84 coordinates into GCJ-02 (used by Amap & ReadyAMapSDK).
     */
    fun wgs84ToGcj02(lat: Double, lng: Double): GeoPoint {
        if (!isInChinaMainland(lat, lng)) return GeoPoint(lat, lng)
        var dLat = transformLat(lng - 105.0, lat - 35.0)
        var dLng = transformLng(lng - 105.0, lat - 35.0)
        val radLat = lat / 180.0 * PI
        var magic = sin(radLat)
        magic = 1.0 - GCJ_EE * magic * magic
        val sqrtMagic = sqrt(magic)
        dLat = (dLat * 180.0) / ((GCJ_A * (1.0 - GCJ_EE)) / (magic * sqrtMagic) * PI)
        dLng = (dLng * 180.0) / (GCJ_A / sqrtMagic * cos(radLat) * PI)
        return GeoPoint(lat + dLat, lng + dLng)
    }

    /**
     * Converts Amap internal 20-level pixel coordinates (`p20X`, `p20Y`) to GCJ-02 `(lat, lng)`.
     * Used when Amap native memory stores route vertices in 20-level tile pixel space.
     */
    fun amapP20ToGcj02(p20X: Long, p20Y: Long): GeoPoint? {
        // Level-20 world size = 2^28 = 268,435,456 px
        val worldSize = 268_435_456.0
        if (p20X <= 0L || p20Y <= 0L || p20X >= worldSize || p20Y >= worldSize) return null
        val lng = (p20X.toDouble() / worldSize) * 360.0 - 180.0
        val n = PI - (2.0 * PI * p20Y.toDouble()) / worldSize
        val lat = Math.toDegrees(atan2(0.5 * (kotlin.math.exp(n) - kotlin.math.exp(-n)), 1.0))
        val pt = GeoPoint(lat, lng)
        return pt.takeIf { it.isValid() }
    }

    private fun transformLat(x: Double, y: Double): Double {
        var ret = -100.0 + 2.0 * x + 3.0 * y + 0.2 * y * y + 0.1 * x * y + 0.2 * sqrt(abs(x))
        ret += (20.0 * sin(6.0 * x * PI) + 20.0 * sin(2.0 * x * PI)) * 2.0 / 3.0
        ret += (20.0 * sin(y * PI) + 40.0 * sin(y / 3.0 * PI)) * 2.0 / 3.0
        ret += (160.0 * sin(y / 12.0 * PI) + 320.0 * sin(y * PI / 30.0)) * 2.0 / 3.0
        return ret
    }

    private fun transformLng(x: Double, y: Double): Double {
        var ret = 300.0 + x + 2.0 * y + 0.1 * x * x + 0.1 * x * y + 0.1 * sqrt(abs(x))
        ret += (20.0 * sin(6.0 * x * PI) + 20.0 * sin(2.0 * x * PI)) * 2.0 / 3.0
        ret += (20.0 * sin(x * PI) + 40.0 * sin(x / 3.0 * PI)) * 2.0 / 3.0
        ret += (150.0 * sin(x / 12.0 * PI) + 300.0 * sin(x / 30.0 * PI)) * 2.0 / 3.0
        return ret
    }

    fun haversineMeters(a: GeoPoint, b: GeoPoint): Double {
        val dLat = Math.toRadians(b.lat - a.lat)
        val dLng = Math.toRadians(b.lng - a.lng)
        val lat1 = Math.toRadians(a.lat)
        val lat2 = Math.toRadians(b.lat)
        val sinDLat = sin(dLat * 0.5)
        val sinDLng = sin(dLng * 0.5)
        val h = sinDLat * sinDLat + cos(lat1) * cos(lat2) * sinDLng * sinDLng
        return 2.0 * EARTH_RADIUS_M * atan2(sqrt(h), sqrt((1.0 - h).coerceAtLeast(0.0)))
    }

    /**
     * Initial compass bearing from [a] to [b] in degrees `[0, 360)` (0 = North, 90 = East).
     */
    fun bearingDeg(a: GeoPoint, b: GeoPoint): Float {
        val (east, north) = toLocalEnMeters(a, b)
        if (hypot(east, north) < 1e-3) return 0f
        val deg = Math.toDegrees(atan2(east, north))
        return ((deg % 360.0 + 360.0) % 360.0).toFloat()
    }

    /**
     * Local flat-earth offset `(eastM, northM)` from [origin] to [target].
     */
    fun toLocalEnMeters(origin: GeoPoint, target: GeoPoint): Pair<Double, Double> {
        val latRad = Math.toRadians(origin.lat)
        val north = Math.toRadians(target.lat - origin.lat) * EARTH_RADIUS_M
        val east = Math.toRadians(target.lng - origin.lng) * EARTH_RADIUS_M * cos(latRad)
        return east to north
    }

    /**
     * Rotates `(eastM, northM)` into ego-centric frame (`+X` right, `+Z` forward) in meters,
     * where [headingDeg] is compass heading clockwise from North.
     */
    fun enToEgoMeters(eastM: Double, northM: Double, headingDeg: Float): Pair<Double, Double> {
        val rad = Math.toRadians(headingDeg.toDouble())
        val sinH = sin(rad)
        val cosH = cos(rad)
        // Forward unit vector = (sinH, cosH); Right unit vector = (cosH, -sinH)
        val xRight = eastM * cosH - northM * sinH
        val zForward = eastM * sinH + northM * cosH
        return xRight to zForward
    }

    fun wrapAngleDeltaDeg(deltaDeg: Float): Float {
        var d = deltaDeg % 360f
        if (d > 180f) d -= 360f
        if (d < -180f) d += 360f
        return d
    }

    /**
     * Computes real-time [OrangeProtocol.NavSummary] and [OrangeProtocol.NavVectorFrame]
     * from a real ego [location], real GCJ-02 [routePoints], optional [stepHints], and
     * real AMap SDK [sdkBuildings] + [sdkPois].
     */
    fun buildRealNavPacket(
        seq: Int,
        location: LocationFix,
        routePoints: List<GeoPoint>,
        stepHints: List<RouteStepHint>,
        sdkBuildings: List<SdkMapBuilding>,
        sdkPois: List<SdkMapPoi>,
        mode: OrangeProtocol.NavDisplayMode,
        travelMode: NavTravelMode = NavTravelMode.WALK,
        fallbackRoadName: String = "",
    ): Pair<OrangeProtocol.NavSummary, OrangeProtocol.NavVectorFrame> {
        val ego = location.point

        // 1. Project ego onto route polyline to determine snapped position, heading, remaining distance,
        //    upcoming turn maneuver, and forward 0..160m ego-relative polyline.
        var snappedSegIdx = 0
        var snappedPt = ego
        var bestDistSq = Double.MAX_VALUE

        if (routePoints.size >= 2) {
            for (i in 0 until routePoints.size - 1) {
                val (ax, ay) = toLocalEnMeters(ego, routePoints[i])
                val (bx, by) = toLocalEnMeters(ego, routePoints[i + 1])
                val dx = bx - ax
                val dy = by - ay
                val lenSq = dx * dx + dy * dy
                val t = if (lenSq > 1e-6) {
                    ((-ax * dx - ay * dy) / lenSq).coerceIn(0.0, 1.0)
                } else {
                    0.0
                }
                val px = ax + dx * t
                val py = ay + dy * t
                val dSq = px * px + py * py
                if (dSq < bestDistSq) {
                    bestDistSq = dSq
                    snappedSegIdx = i
                    snappedPt = GeoPoint(
                        lat = routePoints[i].lat + (routePoints[i + 1].lat - routePoints[i].lat) * t,
                        lng = routePoints[i].lng + (routePoints[i + 1].lng - routePoints[i].lng) * t,
                    )
                }
            }
        }

        // If location heading is invalid or stationary (<0.3 m/s), align heading with forward route tangent.
        val routeForwardHeading = if (routePoints.size >= 2) {
            val nextIdx = (snappedSegIdx + 1).coerceAtMost(routePoints.size - 1)
            bearingDeg(snappedPt, routePoints[nextIdx])
        } else {
            location.headingDeg
        }
        val effectiveHeadingDeg = if (location.speedMs >= 0.4f && location.headingDeg.isFinite() && location.headingDeg > 0.01f) {
            location.headingDeg
        } else {
            routeForwardHeading
        }

        // Compute remaining route distance & forward polyline vertices from snappedPt onward.
        val forwardGeo = ArrayList<GeoPoint>(32)
        var remainingM = 0.0
        if (routePoints.size >= 2) {
            forwardGeo += snappedPt
            var prev = snappedPt
            for (i in (snappedSegIdx + 1) until routePoints.size) {
                val cur = routePoints[i]
                val segLen = haversineMeters(prev, cur)
                if (segLen < 0.5 && i < routePoints.size - 1) continue
                remainingM += segLen
                if (remainingM <= 240.0 || forwardGeo.size < 2) {
                    forwardGeo += cur
                }
                prev = cur
            }
        } else {
            // Free-cruise / map-only mode without an active route: draw short forward guide vector
            forwardGeo += ego
        }

        // Detect next real turn maneuver along forwardGeo (or match nearest upcoming RouteStepHint).
        var distToTurnM = remainingM.roundToInt().toLong().coerceAtLeast(0L)
        var maneuver = if (remainingM <= 25.0 && routePoints.size >= 2) {
            OrangeProtocol.Maneuver.ARRIVE
        } else {
            OrangeProtocol.Maneuver.STRAIGHT
        }
        var nextRoadName = fallbackRoadName

        if (forwardGeo.size >= 3) {
            var accM = 0.0
            var foundTurn = false
            for (i in 1 until forwardGeo.size - 1) {
                val segIn = haversineMeters(forwardGeo[i - 1], forwardGeo[i])
                accM += segIn
                if (accM < 5.0) continue
                val segOut = haversineMeters(forwardGeo[i], forwardGeo[i + 1])
                if (segIn < 2.0 || segOut < 2.0) continue
                val bIn = bearingDeg(forwardGeo[i - 1], forwardGeo[i])
                val bOut = bearingDeg(forwardGeo[i], forwardGeo[i + 1])
                val turnDelta = wrapAngleDeltaDeg(bOut - bIn)
                if (abs(turnDelta) >= 24f) {
                    distToTurnM = accM.roundToInt().toLong().coerceAtLeast(5L)
                    maneuver = classifyTurnAngle(turnDelta)
                    foundTurn = true
                    // Match step hint close to this junction if available
                    val matchedStep = stepHints.minByOrNull { haversineMeters(it.point, forwardGeo[i]) }
                    if (matchedStep != null && haversineMeters(matchedStep.point, forwardGeo[i]) <= 35.0) {
                        if (matchedStep.maneuver != OrangeProtocol.Maneuver.STRAIGHT) {
                            maneuver = matchedStep.maneuver
                        }
                        if (matchedStep.roadName.isNotBlank()) {
                            nextRoadName = matchedStep.roadName
                        }
                    }
                    break
                }
            }
            if (!foundTurn && stepHints.isNotEmpty()) {
                val aheadStep = stepHints.firstOrNull { step ->
                    val (e, n) = toLocalEnMeters(ego, step.point)
                    val (_, z) = enToEgoMeters(e, n, effectiveHeadingDeg)
                    z > 4.0
                }
                if (aheadStep != null) {
                    distToTurnM = haversineMeters(ego, aheadStep.point).roundToInt().toLong().coerceAtLeast(5L)
                    maneuver = aheadStep.maneuver
                    if (aheadStep.roadName.isNotBlank()) nextRoadName = aheadStep.roadName
                }
            }
        }

        // Convert forwardGeo into ego-relative decimeter RoutePoints (<= MAX_ROUTE_POINTS).
        val routeEgo = ArrayList<OrangeProtocol.RoutePoint>(OrangeProtocol.MAX_ROUTE_POINTS)
        if (forwardGeo.size >= 2) {
            val sampled = resamplePolyline(forwardGeo, OrangeProtocol.MAX_ROUTE_POINTS)
            for (pt in sampled) {
                val (e, n) = toLocalEnMeters(ego, pt)
                val (xM, zM) = enToEgoMeters(e, n, effectiveHeadingDeg)
                routeEgo += OrangeProtocol.RoutePoint(
                    xDm = (xM * 10.0).roundToInt().coerceIn(-3000, 3000),
                    zDm = (zM * 10.0).roundToInt().coerceIn(-500, 3000),
                )
            }
        }

        // Transform real AMap SDK buildings to ego-relative decimeters across full 360° around ego,
        // keeping a clean >=11m clearance corridor from the route polyline so buildings never clip
        // across the glowing road or clutter the center view.
        val egoBuildings = sdkBuildings.mapNotNull { b ->
            val (e, n) = toLocalEnMeters(ego, b.center)
            val (xM, zM) = enToEgoMeters(e, n, effectiveHeadingDeg)
            val distSq = xM * xM + zM * zM
            if (distSq > 135.0 * 135.0 || distSq < 12.0 * 12.0) return@mapNotNull null
            // Reject buildings sitting directly on top of the active route corridor
            val onRoute = routeEgo.any { rp ->
                val dx = xM - rp.xDm * 0.1
                val dz = zM - rp.zDm * 0.1
                dx * dx + dz * dz < 11.0 * 11.0
            }
            if (onRoute) return@mapNotNull null
            val relYawDeg = wrapAngleDeltaDeg(b.yawDeg - effectiveHeadingDeg)
            distSq to OrangeProtocol.BuildingFootprint(
                cxDm = (xM * 10.0).roundToInt().coerceIn(-3000, 3000),
                czDm = (zM * 10.0).roundToInt().coerceIn(-3000, 3000),
                wDm = (b.widthM * 10f).roundToInt().coerceIn(50, 260),
                dDm = (b.depthM * 10f).roundToInt().coerceIn(50, 220),
                hDm = (b.heightM * 10f).roundToInt().coerceIn(60, 420),
                yawCdeg = (relYawDeg * 100f).roundToInt().coerceIn(-18000, 18000),
            )
        }
            .sortedBy { it.first }
            .take(10)
            .map { it.second }

        // Transform real AMap SDK POIs (shops/landmarks) across full 360° around ego.
        val egoPois = sdkPois.mapNotNull { poi ->
            if (poi.name.isBlank()) return@mapNotNull null
            val (e, n) = toLocalEnMeters(ego, poi.point)
            val (xM, zM) = enToEgoMeters(e, n, effectiveHeadingDeg)
            val distSq = xM * xM + zM * zM
            if (distSq > 120.0 * 120.0 || distSq < 4.0 * 4.0) return@mapNotNull null
            distSq to OrangeProtocol.PoiLabel(
                xDm = (xM * 10.0).roundToInt().coerceIn(-3000, 3000),
                zDm = (zM * 10.0).roundToInt().coerceIn(-3000, 3000),
                name = OrangeProtocol.truncateUtf8(poi.name.trim(), OrangeProtocol.MAX_NAV_POI_NAME_BYTES),
            )
        }
            .sortedBy { it.first }
            .take(OrangeProtocol.MAX_POIS)
            .map { it.second }

        val nominalSpeedMs = when (travelMode) {
            NavTravelMode.DRIVE -> maxOf(location.speedMs.toDouble(), 9.0)
            NavTravelMode.RIDE -> maxOf(location.speedMs.toDouble(), 4.2)
            NavTravelMode.WALK -> maxOf(location.speedMs.toDouble(), 1.35)
        }
        val remainMInt = remainingM.roundToInt().toLong().coerceAtLeast(0L)
        val remainMin = if (remainMInt == 0L) 0 else ((remainMInt / nominalSpeedMs) / 60.0).roundToInt().coerceAtLeast(1)
        val etaText = when {
            remainMin <= 0 -> "实时地图"
            remainMin >= 60 -> {
                val h = remainMin / 60
                val m = remainMin % 60
                if (m > 0) "约 ${h}小时${m}分" else "约 ${h}小时"
            }
            else -> "约 ${remainMin} 分钟"
        }

        val cleanRoad = nextRoadName.trim().ifBlank { "高德地图" }
        val summary = OrangeProtocol.NavSummary(
            maneuver = maneuver,
            distToTurnM = distToTurnM,
            remainingM = remainMInt,
            remainingMin = remainMin,
            nearJunction = routePoints.size >= 2 && distToTurnM <= 55L,
            mode = mode,
            roadName = OrangeProtocol.truncateUtf8(cleanRoad, OrangeProtocol.MAX_NAV_ROAD_BYTES),
            etaText = OrangeProtocol.truncateUtf8(etaText, OrangeProtocol.MAX_NAV_ETA_BYTES),
        )

        // Wrap heading [0, 360) into signed centidegrees [-18000, 18000]
        val wrappedHeading = wrapAngleDeltaDeg(effectiveHeadingDeg)
        val frame = OrangeProtocol.NavVectorFrame(
            seq = seq and 0xFFFF,
            headingCdeg = (wrappedHeading * 100f).roundToInt().coerceIn(-18000, 18000),
            speedCms = (location.speedMs.coerceIn(0f, 60f) * 100f).roundToInt(),
            route = routeEgo,
            buildings = egoBuildings,
            pois = egoPois,
        )

        return summary to frame
    }

    private fun classifyTurnAngle(deltaDeg: Float): OrangeProtocol.Maneuver = when {
        abs(deltaDeg) >= 145f -> OrangeProtocol.Maneuver.UTURN
        deltaDeg >= 55f -> OrangeProtocol.Maneuver.TURN_RIGHT
        deltaDeg <= -55f -> OrangeProtocol.Maneuver.TURN_LEFT
        deltaDeg >= 24f -> OrangeProtocol.Maneuver.SLIGHT_RIGHT
        deltaDeg <= -24f -> OrangeProtocol.Maneuver.SLIGHT_LEFT
        else -> OrangeProtocol.Maneuver.STRAIGHT
    }

    private fun resamplePolyline(points: List<GeoPoint>, maxCount: Int): List<GeoPoint> {
        if (points.size <= maxCount) return points
        val out = ArrayList<GeoPoint>(maxCount)
        val step = (points.size - 1).toDouble() / (maxCount - 1).toDouble()
        for (i in 0 until maxCount) {
            val idx = (i * step).roundToInt().coerceIn(0, points.lastIndex)
            out += points[idx]
        }
        return out
    }
}
