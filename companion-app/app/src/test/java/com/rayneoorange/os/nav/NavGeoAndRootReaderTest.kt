package com.rayneoorange.os.nav

import com.rayneoorange.os.protocol.OrangeProtocol
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.math.abs

class NavGeoAndRootReaderTest {

    @Test
    fun `wgs84ToGcj02 shifts mainland China coordinates and preserves overseas coordinates`() {
        val shanghaiGcj = NavGeoMath.wgs84ToGcj02(31.2304, 121.4737)
        assertTrue(shanghaiGcj.isValid())
        assertTrue(abs(shanghaiGcj.lat - 31.2304) > 0.0005)
        assertTrue(abs(shanghaiGcj.lng - 121.4737) > 0.002)

        val tokyo = NavGeoMath.wgs84ToGcj02(35.6762, 139.6503)
        assertEquals(35.6762, tokyo.lat, 1e-6)
        assertEquals(139.6503, tokyo.lng, 1e-6)
    }

    @Test
    fun `buildRealNavPacket computes real turn maneuver, true heading, and 360 degree surrounding buildings and shops`() {
        val ego = GeoPoint(31.2198, 121.4648)
        // Route goes North 60m then turns right (East) 80m
        val northTurn = GeoPoint(31.2198 + 60.0 / 111_320.0, 121.4648)
        val eastEnd = GeoPoint(northTurn.lat, northTurn.lng + 80.0 / (111_320.0 * kotlin.math.cos(Math.toRadians(ego.lat))))

        // Place buildings on ALL sides (front, right, left, behind) to verify 360° drone look-around coverage
        val bFront = SdkMapBuilding(GeoPoint(ego.lat + 35.0 / 111_320.0, ego.lng + 15.0 / 95_000.0), 16f, 14f, 24f, 0f, "前楼")
        val bRight = SdkMapBuilding(GeoPoint(ego.lat, ego.lng + 30.0 / 95_000.0), 18f, 12f, 28f, 0f, "右楼")
        val bBehind = SdkMapBuilding(GeoPoint(ego.lat - 28.0 / 111_320.0, ego.lng - 12.0 / 95_000.0), 14f, 14f, 20f, 0f, "后楼")
        val shopRight = SdkMapPoi("星巴克", GeoPoint(ego.lat + 5.0 / 111_320.0, ego.lng + 22.0 / 95_000.0))

        val (summary, frame) = NavGeoMath.buildRealNavPacket(
            seq = 7,
            location = LocationFix(point = ego, headingDeg = 0f, speedMs = 1.4f, source = "高德 Root 定位"),
            routePoints = listOf(ego, northTurn, eastEnd),
            stepHints = emptyList(),
            sdkBuildings = listOf(bFront, bRight, bBehind),
            sdkPois = listOf(shopRight),
            mode = OrangeProtocol.NavDisplayMode.MAP_2D,
            travelMode = NavTravelMode.WALK,
            fallbackRoadName = "复兴中路",
        )

        assertEquals(OrangeProtocol.NavDisplayMode.MAP_2D, summary.mode)
        assertEquals(OrangeProtocol.Maneuver.TURN_RIGHT, summary.maneuver)
        assertTrue("distToTurnM should be ~60m, got ${summary.distToTurnM}", summary.distToTurnM in 50L..70L)
        assertTrue("remainingM should be ~140m, got ${summary.remainingM}", summary.remainingM in 125L..155L)
        assertEquals("复兴中路", summary.roadName)

        // All 3 buildings (including behind ego!) and the right-side shop must be included for 360° drone view
        assertEquals(3, frame.buildings.size)
        assertTrue(frame.buildings.any { it.czDm < 0 })
        assertEquals(1, frame.pois.size)
        assertEquals("星巴克", frame.pois[0].name)
        assertEquals(0, frame.headingCdeg)
    }

    @Test
    fun `root location and route parsers extract valid coordinates without UI view tree scraping`() {
        val locQuery = JSONObject().put(
            "ok",
            true,
        ).put(
            "data",
            JSONArray().put(
                JSONObject().put(
                    "fields",
                    JSONObject()
                        .put("latitude", 31.2215)
                        .put("longitude", 121.4662)
                        .put("bearing", 88.5)
                        .put("speed", 4.2),
                ),
            ),
        )
        val fix = AmapRootLocRouteReader.parseLocationFromQuery(locQuery)
        assertNotNull(fix)
        assertEquals(31.2215, fix!!.point.lat, 1e-5)
        assertEquals(121.4662, fix.point.lng, 1e-5)
        assertEquals(88.5f, fix.headingDeg, 0.1f)

        val routeQuery = JSONObject().put(
            "ok",
            true,
        ).put(
            "data",
            JSONArray().put(
                JSONObject()
                    .put("\$class", "com.amap.api.navi.model.AMapNaviPath")
                    .put(
                        "fields",
                        JSONObject().put(
                            "coordList",
                            JSONArray()
                                .put(JSONObject().put("lat", 31.2215).put("lon", 121.4662))
                                .put(JSONObject().put("lat", 31.2225).put("lon", 121.4662))
                                .put(JSONObject().put("lat", 31.2225).put("lon", 121.4680)),
                        ),
                    ),
            ),
        )
        val route = AmapRootLocRouteReader.parseRouteFromQuery(routeQuery)
        assertNotNull(route)
        assertTrue(route!!.active)
        assertEquals(3, route.points.size)
    }

    @Test
    fun `real Amap 17_03 AmapLocation and AjxRouteCarNaviPage dump parse exact newest fix and P20 destination`() {
        // Real Amap 17.03.0.2008 AmapLocation dump format (picks newest locationUtcTime)
        val locQuery = JSONObject(
            """
            {
              "ok": true,
              "data": [
                {"${'$'}class":"com.amap.location.sdkh.base.type.location.AmapLocation","locationUtcTime":1797778170432,"latitude":30.276341,"longitude":120.176251,"bearing":10,"speed":0},
                {"${'$'}class":"com.amap.location.sdkh.base.type.location.AmapLocation","locationUtcTime":1797778244212,"latitude":30.276999,"longitude":120.177111,"bearing":92,"speed":1.8}
              ]
            }
            """.trimIndent(),
        )
        val fix = AmapRootLocRouteReader.parseLocationFromQuery(locQuery)
        assertNotNull(fix)
        assertEquals(30.276999, fix!!.point.lat, 1e-6)
        assertEquals(120.177111, fix.point.lng, 1e-6)
        assertEquals(92f, fix.headingDeg, 0.1f)

        // Real Amap 17.03.0.2008 AjxRouteCarNaviPage nested lastPoint P20 GeoPoint -> (31.2397, 121.4998)
        val pageDump = JSONObject(
            """
            {
              "ok": true,
              "data": {
                "${'$'}addr": "0xb373cb8",
                "${'$'}class": "com.amap.bundle.drive.navi.drivenavi.normal.page.AjxRouteCarNaviPage",
                "a1": {
                  "currentNaviId": "1797778168698",
                  "lastPoint": {
                    "${'$'}class": "com.autonavi.common.model.GeoPoint",
                    "x": 224814545,
                    "y": 109675621
                  }
                }
              }
            }
            """.trimIndent(),
        )
        val route = AmapRootLocRouteReader.parseRouteFromNavPageDump(
            pageDumpJson = pageDump,
            pageClassHint = "com.amap.bundle.drive.navi.drivenavi.normal.page.AjxRouteCarNaviPage",
        )
        assertNotNull(route)
        assertTrue(route!!.active)
        assertEquals(NavTravelMode.DRIVE, route.travelMode)
        assertNotNull(route.destination)
        assertEquals(31.2397, route.destination!!.lat, 0.001)
        assertEquals(121.4998, route.destination!!.lng, 0.001)
    }

    @Test
    fun `SplashActivity alias is not rejected as non-nav and roots-to-PageStack finds nested stack on HyperOS`() {
        // On Xiaomi HyperOS / Amap 17.00, SplashActivity is an activity-alias for NewMapActivity!
        assertTrue(!com.rayneoorange.os.root.AmapNavCollector.isExplicitNonNavActivity("com.autonavi.map.activity.SplashActivity"))

        val roots = JSONObject(
            """
            {
              "ok": true,
              "data": {
                "activities": [
                  {"addr": "0xa24a718", "className": "com.autonavi.map.activity.NewMapActivity", "resumed": true}
                ]
              }
            }
            """.trimIndent(),
        )
        assertEquals("0xa24a718", com.rayneoorange.os.root.AmapNavCollector.extractNewMapActivityAddrFromRoots(roots))

        val ctxDump = JSONObject(
            """
            {
              "ok": true,
              "data": {
                "${'$'}addr": "0x44e0950",
                "${'$'}class": "il4",
                "d": {
                  "${'$'}addr": "0x44e09a0",
                  "${'$'}class": "com.amap.pages.framework.Pages",
                  "a": {
                    "${'$'}addr": "0x44e09b0",
                    "${'$'}class": "com.amap.pages.framework.PageStack",
                    "d": [
                      {"${'$'}addr": "0x44efcc0", "${'$'}class": "com.amap.pages.framework.PageStack${'$'}b"},
                      {"${'$'}addr": "0x44e0a30", "${'$'}class": "com.amap.pages.framework.PageStack${'$'}b"}
                    ]
                  }
                }
              }
            }
            """.trimIndent(),
        )
        assertEquals("0x44e0a30", com.rayneoorange.os.root.AmapNavCollector.extractTopPageAddrFromPageStackQuery(ctxDump))

        // Real Amap 17.00 AIExplorer.page.js CUSCTOM_BUNDLE.mMap jsData
        val ajxMapDump = JSONObject(
            """
            {
              "ok": true,
              "data": {
                "mArray": [
                  "url", "path://amap_bundle_kaleidoscope/src/kaleidoscope/page/AIExplorer.page.js",
                  "jsData", "{\"from\":\"footResult\",\"isAIExplorer\":\"1\",\"pointInfo\":\"{\\\"startPoint\\\":{\\\"lon\\\":120.18088,\\\"lat\\\":30.273954},\\\"endPoint\\\":{\\\"name\\\":\\\"毛源昌眼镜(体育场路店)\\\",\\\"lon\\\":120.1804076,\\\"lat\\\":30.2704256}}\",\"showNaviSetting\":\"true\"}"
                ]
              }
            }
            """.trimIndent(),
        )
        val parsedRoute = AmapRootLocRouteReader.parseRouteFromAjxBundleMap(
            ajxMapDump,
            pageUrlHint = "path://amap_bundle_kaleidoscope/src/kaleidoscope/page/AIExplorer.page.js",
        )
        assertNotNull(parsedRoute)
        assertTrue(parsedRoute!!.active)
        assertEquals(NavTravelMode.WALK, parsedRoute.travelMode)
        assertEquals("毛源昌眼镜(体育场路店)", parsedRoute.destinationName)
        assertEquals(30.2704256, parsedRoute.destination!!.lat, 1e-5)
        assertEquals(120.1804076, parsedRoute.destination!!.lng, 1e-5)
    }

    @Test
    fun `AmapXposedBridge decodes native double coords array and step actions accurately`() {
        val raw = doubleArrayOf(30.273954, 120.18088, 30.272500, 120.18065, 30.270426, 120.180408)
        val pts = AmapXposedBridge.parseCoordsArray(raw)
        assertEquals(3, pts.size)
        assertEquals(30.273954, pts[0].lat, 1e-6)
        assertEquals(120.180408, pts[2].lng, 1e-6)

        val steps = AmapXposedBridge.parseStepsJson(
            """[{"lat":30.2725,"lng":120.18065,"action":2,"road":"体育场路"}]""",
        )
        assertEquals(1, steps.size)
        assertEquals(OrangeProtocol.Maneuver.TURN_RIGHT, steps[0].maneuver)
        assertEquals("体育场路", steps[0].roadName)
    }

    @Test
    fun `protocol NavDisplayMode MAP_2D roundtrips cleanly`() {
        val msg = OrangeProtocol.NavMessage.Summary(
            OrangeProtocol.NavSummary(
                maneuver = OrangeProtocol.Maneuver.TURN_LEFT,
                distToTurnM = 85,
                remainingM = 950,
                remainingMin = 6,
                nearJunction = false,
                mode = OrangeProtocol.NavDisplayMode.MAP_2D,
                roadName = "淮海中路",
                etaText = "约 6 分钟",
            ),
        )
        val encoded = msg.encode()
        val decoded = OrangeProtocol.NavMessage.decode(encoded) as OrangeProtocol.NavMessage.Summary
        assertEquals(OrangeProtocol.NavDisplayMode.MAP_2D, decoded.summary.mode)
    }
}
