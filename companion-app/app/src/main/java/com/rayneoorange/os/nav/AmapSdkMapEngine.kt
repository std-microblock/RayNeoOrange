package com.rayneoorange.os.nav

import android.content.Context
import com.amap.api.services.core.LatLonPoint
import com.amap.api.services.core.PoiItem
import com.amap.api.services.geocoder.GeocodeResult
import com.amap.api.services.geocoder.GeocodeSearch
import com.amap.api.services.geocoder.RegeocodeQuery
import com.amap.api.services.geocoder.RegeocodeResult
import com.amap.api.services.poisearch.PoiResult
import com.amap.api.services.poisearch.PoiSearch
import com.amap.api.services.route.BusRouteResult
import com.amap.api.services.route.DriveRouteResult
import com.amap.api.services.route.RideRouteResult
import com.amap.api.services.route.RouteSearch
import com.amap.api.services.route.WalkRouteResult
import com.rayneoorange.os.protocol.OrangeProtocol
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull
import kotlin.coroutines.resume
import kotlin.math.sqrt

/**
 * Cached real-world map context around the ego position fetched from ReadyAMapSDK
 * (`PoiSearch` + `GeocodeSearch`).
 */
data class SdkMapContext(
    val center: GeoPoint,
    val currentRoadName: String = "",
    val pois: List<SdkMapPoi> = emptyList(),
    val buildings: List<SdkMapBuilding> = emptyList(),
    val updatedAtMs: Long = 0L,
)

/**
 * Result of a real AMap SDK route calculation (`RouteSearch`) used when Root only provides
 * origin/destination or when full turn-by-turn step hints are needed.
 */
data class SdkRouteResult(
    val points: List<GeoPoint>,
    val steps: List<RouteStepHint>,
    val totalDistanceM: Long,
    val durationSec: Long,
)

/**
 * High-level ReadyAMapSDK map data engine:
 * - Fetches real nearby shops / POIs (`PoiSearch`) for clean knockout shop labels on glasses.
 * - Fetches real nearby roads, crossroads, AOIs & building footprints (`GeocodeSearch` + building POIs)
 *   for authentic 360° 3D drone & 2D top-down waveguide maps.
 * - Computes full turn-by-turn routes (`RouteSearch`) whenever Root provides destination coordinates
 *   without a full vertex polyline.
 */
class AmapSdkMapEngine(
    private val context: Context,
    private val onLog: (String) -> Unit = {},
) {
    companion object {
        private const val REFRESH_MIN_DIST_M = 55.0
        private const val REFRESH_MIN_INTERVAL_MS = 12_000L
        private const val SDK_QUERY_TIMEOUT_MS = 6_000L
    }

    private val _mapContext = MutableStateFlow<SdkMapContext?>(null)
    val mapContext: StateFlow<SdkMapContext?> = _mapContext.asStateFlow()

    @Volatile
    private var lastFetchCenter: GeoPoint? = null

    @Volatile
    private var lastFetchAtMs: Long = 0L

    /**
     * Refreshes nearby real shops, buildings, and road name via ReadyAMapSDK when ego has moved
     * more than [REFRESH_MIN_DIST_M] or cache is stale.
     */
    suspend fun refreshContextIfNeeded(center: GeoPoint, force: Boolean = false): SdkMapContext? {
        if (!center.isValid()) return _mapContext.value
        val now = System.currentTimeMillis()
        val prevCenter = lastFetchCenter
        val movedEnough = prevCenter == null || NavGeoMath.haversineMeters(prevCenter, center) >= REFRESH_MIN_DIST_M
        val staleEnough = (now - lastFetchAtMs) >= REFRESH_MIN_INTERVAL_MS
        if (!force && !movedEnough && !staleEnough) {
            return _mapContext.value
        }

        lastFetchCenter = center
        lastFetchAtMs = now

        val poiItems = queryNearbyPois(center)
        val regeo = queryRegeocode(center)

        val pois = ArrayList<SdkMapPoi>(16)
        val buildings = ArrayList<SdkMapBuilding>(24)
        val seenNames = HashSet<String>()

        // 1. Add AOIs (real malls / complexes / residential blocks) as larger 3D/2D building blocks
        val aois = regeo?.regeocodeAddress?.aois.orEmpty()
        for (aoi in aois) {
            val pt = aoi.aoiCenterPoint ?: continue
            val geo = GeoPoint(pt.latitude, pt.longitude)
            if (!geo.isValid()) continue
            val areaM2 = aoi.aoiArea.toDouble().coerceIn(300.0, 9000.0)
            val side = sqrt(areaM2).toFloat().coerceIn(14f, 44f)
            buildings += SdkMapBuilding(
                center = geo,
                widthM = side,
                depthM = (side * 0.82f).coerceIn(12f, 38f),
                heightM = estimateHeightFromType(aoi.aoiName.orEmpty(), isAoi = true),
                yawDeg = 0f,
                label = aoi.aoiName.orEmpty(),
            )
        }

        // 2. Convert real PoiItems into shop labels AND street-side building volumes
        for (item in poiItems) {
            val lp = item.latLonPoint ?: continue
            val geo = GeoPoint(lp.latitude, lp.longitude)
            if (!geo.isValid()) continue
            val rawName = item.title?.trim().orEmpty()
            if (rawName.isBlank()) continue
            val shortName = cleanShopLabel(rawName)
            val typeDes = item.typeDes.orEmpty()

            if (seenNames.add(shortName)) {
                pois += SdkMapPoi(name = shortName, point = geo, typeDes = typeDes)
            }

            // Keep buildings cleanly spaced (>=26m apart) and aligned cleanly instead of cluttered overlapping cubes
            val tooClose = buildings.any { NavGeoMath.haversineMeters(it.center, geo) < 26.0 }
            if (!tooClose && buildings.size < 14) {
                val (wM, dM, hM) = estimateBuildingDims(rawName, typeDes)
                buildings += SdkMapBuilding(
                    center = geo,
                    widthM = wM,
                    depthM = dM,
                    heightM = hM,
                    yawDeg = 0f,
                    label = shortName,
                )
            }
        }

        val roadName = regeo?.regeocodeAddress?.roads?.firstOrNull()?.name?.trim()
            ?.takeIf { it.isNotBlank() }
            ?: regeo?.regeocodeAddress?.streetNumber?.street?.trim()?.takeIf { it.isNotBlank() }
            ?: regeo?.regeocodeAddress?.neighborhood?.trim()?.takeIf { it.isNotBlank() }
            ?: ""

        val updated = SdkMapContext(
            center = center,
            currentRoadName = roadName,
            pois = pois,
            buildings = buildings,
            updatedAtMs = now,
        )
        _mapContext.value = updated
        onLog("[AMapSDK] 地图上下文刷新: 道路=${roadName.ifBlank { "-" }}, 建筑=${buildings.size}, 店铺=${pois.size}")
        return updated
    }

    /**
     * Calculates a real turn-by-turn route using ReadyAMapSDK `RouteSearch`.
     */
    suspend fun calculateRoute(
        origin: GeoPoint,
        destination: GeoPoint,
        travelMode: NavTravelMode,
    ): SdkRouteResult? {
        if (!origin.isValid() || !destination.isValid()) return null
        val fromAndTo = RouteSearch.FromAndTo(
            LatLonPoint(origin.lat, origin.lng),
            LatLonPoint(destination.lat, destination.lng),
        )
        return withTimeoutOrNull(SDK_QUERY_TIMEOUT_MS) {
            suspendCancellableCoroutine { cont ->
                val search = RouteSearch(context)
                search.setRouteSearchListener(object : RouteSearch.OnRouteSearchListener {
                    override fun onWalkRouteSearched(result: WalkRouteResult?, code: Int) {
                        val path = result?.paths?.firstOrNull()
                        if (code == 1000 && path != null) {
                            val pts = ArrayList<GeoPoint>()
                            val hints = ArrayList<RouteStepHint>()
                            for (step in path.steps.orEmpty()) {
                                val stepPts = step.polyline.orEmpty().map { GeoPoint(it.latitude, it.longitude) }
                                if (stepPts.isNotEmpty()) {
                                    pts.addAll(stepPts)
                                    hints += RouteStepHint(
                                        point = stepPts.first(),
                                        maneuver = mapAmapActionToManeuver(step.action.orEmpty()),
                                        roadName = step.road.orEmpty(),
                                    )
                                }
                            }
                            if (cont.isActive) {
                                cont.resume(
                                    SdkRouteResult(
                                        points = pts,
                                        steps = hints,
                                        totalDistanceM = path.distance.toLong(),
                                        durationSec = path.duration,
                                    ),
                                )
                            }
                        } else if (cont.isActive) {
                            cont.resume(null)
                        }
                    }

                    override fun onRideRouteSearched(result: RideRouteResult?, code: Int) {
                        val path = result?.paths?.firstOrNull()
                        if (code == 1000 && path != null) {
                            val pts = ArrayList<GeoPoint>()
                            val hints = ArrayList<RouteStepHint>()
                            for (step in path.steps.orEmpty()) {
                                val stepPts = step.polyline.orEmpty().map { GeoPoint(it.latitude, it.longitude) }
                                if (stepPts.isNotEmpty()) {
                                    pts.addAll(stepPts)
                                    hints += RouteStepHint(
                                        point = stepPts.first(),
                                        maneuver = mapAmapActionToManeuver(step.action.orEmpty()),
                                        roadName = step.road.orEmpty(),
                                    )
                                }
                            }
                            if (cont.isActive) {
                                cont.resume(
                                    SdkRouteResult(
                                        points = pts,
                                        steps = hints,
                                        totalDistanceM = path.distance.toLong(),
                                        durationSec = path.duration,
                                    ),
                                )
                            }
                        } else if (cont.isActive) {
                            cont.resume(null)
                        }
                    }

                    override fun onDriveRouteSearched(result: DriveRouteResult?, code: Int) {
                        val path = result?.paths?.firstOrNull()
                        if (code == 1000 && path != null) {
                            val pts = ArrayList<GeoPoint>()
                            val hints = ArrayList<RouteStepHint>()
                            for (step in path.steps.orEmpty()) {
                                val stepPts = step.polyline.orEmpty().map { GeoPoint(it.latitude, it.longitude) }
                                if (stepPts.isNotEmpty()) {
                                    pts.addAll(stepPts)
                                    hints += RouteStepHint(
                                        point = stepPts.first(),
                                        maneuver = mapAmapActionToManeuver(step.action.orEmpty()),
                                        roadName = step.road.orEmpty(),
                                    )
                                }
                            }
                            if (cont.isActive) {
                                cont.resume(
                                    SdkRouteResult(
                                        points = pts,
                                        steps = hints,
                                        totalDistanceM = path.distance.toLong(),
                                        durationSec = path.duration,
                                    ),
                                )
                            }
                        } else if (cont.isActive) {
                            cont.resume(null)
                        }
                    }

                    override fun onBusRouteSearched(result: BusRouteResult?, code: Int) {
                        if (cont.isActive) cont.resume(null)
                    }
                })

                when (travelMode) {
                    NavTravelMode.WALK -> search.calculateWalkRouteAsyn(RouteSearch.WalkRouteQuery(fromAndTo))
                    NavTravelMode.RIDE -> search.calculateRideRouteAsyn(RouteSearch.RideRouteQuery(fromAndTo))
                    NavTravelMode.DRIVE -> search.calculateDriveRouteAsyn(
                        RouteSearch.DriveRouteQuery(fromAndTo, RouteSearch.DRIVING_SINGLE_DEFAULT, null, null, ""),
                    )
                }
            }
        }
    }

    private suspend fun queryNearbyPois(center: GeoPoint): List<PoiItem> =
        withTimeoutOrNull(SDK_QUERY_TIMEOUT_MS) {
            suspendCancellableCoroutine { cont ->
                runCatching {
                    // Broad nearby search covering shops, dining, malls, buildings, subway & landmarks
                    val query = PoiSearch.Query(
                        "",
                        "050000|060000|070000|100000|120000|150500|190000",
                        "",
                    ).apply {
                        pageSize = 20
                        pageNum = 1
                    }
                    val search = PoiSearch(context, query).apply {
                        bound = PoiSearch.SearchBound(LatLonPoint(center.lat, center.lng), 220, true)
                        setOnPoiSearchListener(object : PoiSearch.OnPoiSearchListener {
                            override fun onPoiSearched(result: PoiResult?, code: Int) {
                                if (cont.isActive) {
                                    cont.resume(if (code == 1000) result?.pois.orEmpty() else emptyList())
                                }
                            }

                            override fun onPoiItemSearched(item: PoiItem?, code: Int) = Unit
                        })
                    }
                    search.searchPOIAsyn()
                }.onFailure {
                    if (cont.isActive) cont.resume(emptyList())
                }
            }
        }.orEmpty()

    private suspend fun queryRegeocode(center: GeoPoint): RegeocodeResult? =
        withTimeoutOrNull(SDK_QUERY_TIMEOUT_MS) {
            suspendCancellableCoroutine { cont ->
                runCatching {
                    val search = GeocodeSearch(context)
                    search.setOnGeocodeSearchListener(object : GeocodeSearch.OnGeocodeSearchListener {
                        override fun onRegeocodeSearched(result: RegeocodeResult?, code: Int) {
                            if (cont.isActive) {
                                cont.resume(if (code == 1000) result else null)
                            }
                        }

                        override fun onGeocodeSearched(result: GeocodeResult?, code: Int) = Unit
                    })
                    val query = RegeocodeQuery(LatLonPoint(center.lat, center.lng), 180f, GeocodeSearch.AMAP)
                    search.getFromLocationAsyn(query)
                }.onFailure {
                    if (cont.isActive) cont.resume(null)
                }
            }
        }

    private fun cleanShopLabel(raw: String): String {
        val noParens = raw.substringBefore("(").substringBefore("（").trim()
        return noParens.ifBlank { raw }.take(10)
    }

    private fun estimateHeightFromType(text: String, isAoi: Boolean): Float = when {
        text.contains("大厦") || text.contains("中心") || text.contains("塔") || text.contains("写字楼") -> 34f
        text.contains("广场") || text.contains("商场") || text.contains("百货") || text.contains("酒店") -> 24f
        text.contains("小区") || text.contains("公寓") || text.contains("苑") -> 20f
        isAoi -> 18f
        else -> 13f
    }

    private fun estimateBuildingDims(name: String, typeDes: String): Triple<Float, Float, Float> {
        val combined = "$name $typeDes"
        return when {
            combined.contains("大厦") || combined.contains("写字楼") || combined.contains("商务楼") ->
                Triple(20f, 16f, 34f)
            combined.contains("商场") || combined.contains("广场") || combined.contains("购物中心") ->
                Triple(26f, 20f, 24f)
            combined.contains("住宅") || combined.contains("小区") || combined.contains("酒店") ->
                Triple(18f, 14f, 22f)
            else -> Triple(12f, 10f, 12f)
        }
    }

    private fun mapAmapActionToManeuver(action: String): OrangeProtocol.Maneuver = when {
        action.contains("掉头") || action.contains("调头") -> OrangeProtocol.Maneuver.UTURN
        action.contains("环岛") -> OrangeProtocol.Maneuver.ROUNDABOUT
        action.contains("左前方") || action.contains("靠左") -> OrangeProtocol.Maneuver.SLIGHT_LEFT
        action.contains("右前方") || action.contains("靠右") -> OrangeProtocol.Maneuver.SLIGHT_RIGHT
        action.contains("左转") -> OrangeProtocol.Maneuver.TURN_LEFT
        action.contains("右转") -> OrangeProtocol.Maneuver.TURN_RIGHT
        action.contains("到达") -> OrangeProtocol.Maneuver.ARRIVE
        else -> OrangeProtocol.Maneuver.STRAIGHT
    }
}
