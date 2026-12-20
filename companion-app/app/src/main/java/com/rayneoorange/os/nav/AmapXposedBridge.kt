package com.rayneoorange.os.nav

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import androidx.core.content.ContextCompat
import com.rayneoorange.os.protocol.OrangeProtocol
import com.rayneoorange.os.xposed.AmapXposedEntry
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import org.json.JSONArray

/**
 * Snapshot of Amap's exact native pre-planned route & map-matched location pushed by
 * the embedded LSPosed module (`AmapXposedEntry`).
 */
data class XposedNativeNavState(
    val active: Boolean = false,
    val pathId: Long = 0L,
    val routePoints: List<GeoPoint> = emptyList(),
    val steps: List<RouteStepHint> = emptyList(),
    val location: LocationFix? = null,
    val routeSource: String = "",
    val lastRouteAtMs: Long = 0L,
    val lastLocationAtMs: Long = 0L,
)

/**
 * Companion-side IPC receiver consuming native Amap route polylines & locations pushed
 * from `AmapXposedEntry` inside `com.autonavi.minimap`.
 */
class AmapXposedBridge(
    private val context: Context,
    private val onLog: (String) -> Unit = {},
) {
    private val _state = MutableStateFlow(XposedNativeNavState())
    val state: StateFlow<XposedNativeNavState> = _state.asStateFlow()

    @Volatile
    private var registered = false

    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(ctx: Context, intent: Intent) {
            if (intent.action != AmapXposedEntry.ACTION_AMAP_XPOSED_NAV) return
            val type = intent.getStringExtra(AmapXposedEntry.EXTRA_TYPE) ?: return
            val now = System.currentTimeMillis()
            val cur = _state.value

            when (type) {
                "route" -> {
                    val rawCoords = intent.getDoubleArrayExtra(AmapXposedEntry.EXTRA_COORDS) ?: return
                    val pts = parseCoordsArray(rawCoords)
                    if (pts.size < 2) return
                    val steps = parseStepsJson(intent.getStringExtra(AmapXposedEntry.EXTRA_STEPS_JSON).orEmpty())
                    val pathId = intent.getLongExtra(AmapXposedEntry.EXTRA_PATH_ID, 0L)
                    val active = intent.getBooleanExtra(AmapXposedEntry.EXTRA_ACTIVE, true)
                    val source = intent.getStringExtra(AmapXposedEntry.EXTRA_SOURCE).orEmpty()
                    _state.value = cur.copy(
                        active = active || cur.active,
                        pathId = pathId,
                        routePoints = pts,
                        steps = steps,
                        routeSource = source,
                        lastRouteAtMs = now,
                    )
                    onLog("[Xposed] 收到高德原生完整路径: pathId=$pathId, 路径点=${pts.size}, 转向段=${steps.size} ($source)")
                }
                "location" -> {
                    val lat = intent.getDoubleExtra(AmapXposedEntry.EXTRA_LAT, Double.NaN)
                    val lng = intent.getDoubleExtra(AmapXposedEntry.EXTRA_LNG, Double.NaN)
                    val geo = GeoPoint(lat, lng)
                    if (!geo.isValid()) return
                    val bearing = intent.getFloatExtra(AmapXposedEntry.EXTRA_BEARING, 0f)
                    val speed = intent.getFloatExtra(AmapXposedEntry.EXTRA_SPEED, 0f)
                    val active = intent.getBooleanExtra(AmapXposedEntry.EXTRA_ACTIVE, cur.active)
                    val source = intent.getStringExtra(AmapXposedEntry.EXTRA_SOURCE).orEmpty()
                    val fix = LocationFix(
                        point = geo,
                        headingDeg = ((bearing % 360f) + 360f) % 360f,
                        speedMs = speed.coerceAtLeast(0f),
                        timestampMs = now,
                        source = "高德引擎定位 ($source)",
                    )
                    _state.value = cur.copy(
                        active = active,
                        location = fix,
                        lastLocationAtMs = now,
                    )
                }
                "stop" -> {
                    _state.value = cur.copy(
                        active = false,
                        routePoints = emptyList(),
                        steps = emptyList(),
                        pathId = 0L,
                    )
                    onLog("[Xposed] 收到高德导航结束事件 (stopNavi)")
                }
            }
        }
    }

    fun register() {
        if (registered) return
        val filter = IntentFilter(AmapXposedEntry.ACTION_AMAP_XPOSED_NAV)
        ContextCompat.registerReceiver(context, receiver, filter, ContextCompat.RECEIVER_EXPORTED)
        registered = true
    }

    fun unregister() {
        if (!registered) return
        runCatching { context.unregisterReceiver(receiver) }
        registered = false
    }

    companion object {
        internal fun parseCoordsArray(raw: DoubleArray): List<GeoPoint> {
            val n = raw.size / 2
            val out = ArrayList<GeoPoint>(n)
            for (i in 0 until n) {
                val pt = GeoPoint(raw[i * 2], raw[i * 2 + 1])
                if (pt.isValid()) out += pt
            }
            return out
        }

        internal fun parseStepsJson(raw: String): List<RouteStepHint> {
            if (raw.isBlank()) return emptyList()
            return runCatching {
                val arr = JSONArray(raw)
                val out = ArrayList<RouteStepHint>(arr.length())
                for (i in 0 until arr.length()) {
                    val obj = arr.optJSONObject(i) ?: continue
                    val pt = GeoPoint(obj.optDouble("lat", Double.NaN), obj.optDouble("lng", Double.NaN))
                    if (!pt.isValid()) continue
                    val action = obj.optInt("action", 0)
                    val road = obj.optString("road", "").trim()
                    out += RouteStepHint(
                        point = pt,
                        maneuver = mapNativeMainAction(action),
                        roadName = road,
                    )
                }
                out
            }.getOrDefault(emptyList())
        }

        /**
         * Maps Amap native `RouteSegment.getMainAction()` integer codes to [OrangeProtocol.Maneuver].
         */
        internal fun mapNativeMainAction(action: Int): OrangeProtocol.Maneuver = when (action) {
            1 -> OrangeProtocol.Maneuver.TURN_LEFT
            2 -> OrangeProtocol.Maneuver.TURN_RIGHT
            3, 5 -> OrangeProtocol.Maneuver.SLIGHT_LEFT
            4, 6 -> OrangeProtocol.Maneuver.SLIGHT_RIGHT
            7 -> OrangeProtocol.Maneuver.UTURN
            8 -> OrangeProtocol.Maneuver.STRAIGHT
            11, 12 -> OrangeProtocol.Maneuver.ROUNDABOUT
            15 -> OrangeProtocol.Maneuver.ARRIVE
            else -> OrangeProtocol.Maneuver.STRAIGHT
        }
    }
}
