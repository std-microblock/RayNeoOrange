package com.rayneoorange.os.nav

import android.graphics.Color
import android.os.Bundle
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.amap.api.maps.AMap
import com.amap.api.maps.CameraUpdateFactory
import com.amap.api.maps.MapView
import com.amap.api.maps.model.CameraPosition
import com.amap.api.maps.model.LatLng
import com.amap.api.maps.model.Marker
import com.amap.api.maps.model.MarkerOptions
import com.amap.api.maps.model.Polyline
import com.amap.api.maps.model.PolylineOptions

/**
 * Interactive ReadyAMapSDK MapView supporting both:
 * - **3D Map** (`is3d = true`): 3D extruded buildings enabled, tilted drone chase camera (`tilt = 52°`).
 * - **2D Map** (`is3d = false`): Top-down flat orthographic road map (`tilt = 0°`, buildings off).
 *
 * Renders the live ego location, heading orientation, real route polyline, and nearby shops.
 */
@Composable
fun AmapSdkMapView(
    location: LocationFix?,
    routePoints: List<GeoPoint>,
    is3d: Boolean,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current

    val mapView = remember(context) {
        MapView(context).apply {
            onCreate(Bundle())
        }
    }

    var aMapRef by remember { mutableStateOf<AMap?>(null) }
    var egoMarker by remember { mutableStateOf<Marker?>(null) }
    var routePolyline by remember { mutableStateOf<Polyline?>(null) }

    DisposableEffect(lifecycleOwner, mapView) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_RESUME -> runCatching { mapView.onResume() }
                Lifecycle.Event.ON_PAUSE -> runCatching { mapView.onPause() }
                Lifecycle.Event.ON_DESTROY -> runCatching { mapView.onDestroy() }
                else -> Unit
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose {
            lifecycleOwner.lifecycle.removeObserver(observer)
            runCatching { mapView.onPause() }
            runCatching { mapView.onDestroy() }
        }
    }

    AndroidView(
        modifier = modifier,
        factory = {
            mapView.also { mv ->
                val map = mv.map
                aMapRef = map
                map.uiSettings.apply {
                    isZoomControlsEnabled = false
                    isCompassEnabled = true
                    isScaleControlsEnabled = true
                    isTiltGesturesEnabled = true
                    isRotateGesturesEnabled = true
                }
                map.showBuildings(is3d)
                map.showMapText(true)
                val initPos = location?.point ?: GeoPoint(31.2198, 121.4648) // Shanghai default
                map.moveCamera(
                    CameraUpdateFactory.newCameraPosition(
                        CameraPosition(
                            LatLng(initPos.lat, initPos.lng),
                            if (is3d) 18.0f else 17.0f,
                            if (is3d) 52f else 0f,
                            location?.headingDeg ?: 0f,
                        ),
                    ),
                )
            }
        },
        update = { mv ->
            val map = aMapRef ?: mv.map.also { aMapRef = it }
            map.showBuildings(is3d)
        },
    )

    // Smoothly update camera tilt/bearing/position and overlays whenever location, route, or 3D/2D mode changes
    LaunchedEffect(aMapRef, location, routePoints, is3d) {
        val map = aMapRef ?: return@LaunchedEffect
        map.showBuildings(is3d)

        val targetGeo = location?.point ?: routePoints.firstOrNull()
        if (targetGeo != null && targetGeo.isValid()) {
            val latLng = LatLng(targetGeo.lat, targetGeo.lng)
            val heading = location?.headingDeg ?: 0f
            val cam = CameraPosition(
                latLng,
                if (is3d) 18.0f else 17.0f,
                if (is3d) 52f else 0f,
                heading,
            )
            map.animateCamera(CameraUpdateFactory.newCameraPosition(cam), 260L, null)

            if (egoMarker == null) {
                egoMarker = map.addMarker(
                    MarkerOptions()
                        .position(latLng)
                        .title("当前位置")
                        .anchor(0.5f, 0.5f),
                )
            } else {
                egoMarker?.position = latLng
            }
        }

        routePolyline?.remove()
        routePolyline = null
        if (routePoints.size >= 2) {
            val latLngs = routePoints.map { LatLng(it.lat, it.lng) }
            routePolyline = map.addPolyline(
                PolylineOptions()
                    .addAll(latLngs)
                    .width(14f)
                    .color(Color.rgb(255, 114, 32)),
            )
        }
    }
}
