package com.rayneoorange.os

import com.rayneoorange.os.notify.CapturedNotification
import com.rayneoorange.os.protocol.OrangeProtocol
import com.rayneoorange.os.root.AmapNavCollector
import com.rayneoorange.os.root.AmapTopPageInfo
import com.rayneoorange.os.root.ArtSeekTopActivity
import com.rayneoorange.os.root.ArtSeekWire
import com.rayneoorange.os.root.MusicCollector
import com.rayneoorange.os.root.RootPowerController
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Unit tests covering live-verified ArtSeek v0.1.2 root protocol helpers, Amap/Baidu AR
 * Navigation extraction + 3D corridor synthesis, QQ Music QRC per-character syllable extraction +
 * domestic LRC parsers, and strict foreground Activity/page gating for Ear-Touch Handoff.
 */
class ArtSeekAndCollectorsTest {

    // -------------------------------------------------------------------------
    // 1. ArtSeek v0.1.2 sanitization, field query specs, and roots top-activity
    // -------------------------------------------------------------------------

    @Test
    fun artSeekWireSanitizesKernelSuAnsiOutputAndBuildsFieldSpecs() {
        val noisyLine = "\u001B[0;32mroot@marble:/ #\u001B[0m {\"ok\":true,\"data\":{\"version\":\"0.1.2\",\"layoutLoaded\":true}}\r"
        val parsed = ArtSeekWire.parseResponseLine(noisyLine)
        assertTrue(parsed.isSuccess)
        assertEquals("v0.1.2", ArtSeekWire.parsePingVersionLabel(parsed.getOrThrow()))
        assertTrue(ArtSeekWire.parsePingLayoutLoaded(parsed.getOrThrow()))

        val fieldSpec = ArtSeekWire.buildFieldQuerySpec(
            typePattern = "com.autonavi.minimap.ajx3.widget.view.Label",
            fieldName = "mText",
            limit = 25,
        )
        assertEquals("scan", fieldSpec.getJSONObject("root").getString("kind"))
        assertEquals("com.autonavi.minimap.ajx3.widget.view.Label", fieldSpec.getJSONObject("root").getString("type"))
        val fStep0 = fieldSpec.getJSONArray("steps").getJSONObject(0)
        assertEquals("field", fStep0.getString("op"))
        assertEquals("mText", fStep0.getString("name"))

        val fieldDumpSpec = ArtSeekWire.buildFieldDumpQuerySpec(
            typePattern = MusicCollector.QQ_LYRIC_DOC_CLASS,
            fieldName = "e",
            limit = 4,
            dumpDepth = 4,
        )
        assertEquals(2, fieldDumpSpec.getJSONArray("steps").length())
        assertEquals("field", fieldDumpSpec.getJSONArray("steps").getJSONObject(0).getString("op"))
        assertEquals("dump", fieldDumpSpec.getJSONArray("steps").getJSONObject(1).getString("op"))
        assertEquals(4, fieldDumpSpec.getJSONArray("steps").getJSONObject(1).getInt("depth"))
    }

    @Test
    fun artSeekWireParsesTopActivityFromLiveRootsEnvelope() {
        val liveRoots = JSONObject(
            """
            {
              "ok": true,
              "data": {
                "activities": [
                  {
                    "addr": "0xdfba858",
                    "className": "com.tencent.qqmusic.activity.AppStarterActivity",
                    "paused": true,
                    "resumed": false,
                    "stopped": true,
                    "destroyed": false
                  },
                  {
                    "addr": "0x1135b058",
                    "className": "com.tencent.qqmusic.business.playernew.view.NewPlayerActivity",
                    "paused": false,
                    "resumed": true,
                    "stopped": false,
                    "destroyed": false
                  }
                ],
                "viewRoots": [
                  {
                    "activityClass": "com.tencent.qqmusic.business.playernew.view.NewPlayerActivity",
                    "hasWindowFocus": true,
                    "windowVisibility": 0
                  }
                ]
              }
            }
            """.trimIndent(),
        )
        val top = ArtSeekWire.parseTopActivity(RootPowerController.PKG_QQ_MUSIC, liveRoots)
        assertNotNull(top)
        assertEquals("com.tencent.qqmusic.business.playernew.view.NewPlayerActivity", top!!.className)
        assertTrue(top.resumed)
        assertTrue(top.hasWindowFocus)
        assertEquals(0, top.windowVisibility)
    }

    // -------------------------------------------------------------------------
    // 2. Amap screen-off AJX3 view tree, PageStack, and 3D NavVectorFrame
    // -------------------------------------------------------------------------

    @Test
    fun amapTreeExtractsAjx3LabelsWhenScreenOffDecorViewIsEffectivelyHidden() {
        // Mirrors live d17d3990 behavior after Ear-Touch auto-sleep: DecorView has
        // effectiveVisible=false & visibility=INVISIBLE, inactive RootLayout is GONE,
        // and active navigation RootLayout has visibility=VISIBLE with AJX3 Labels.
        val screenOffTree = JSONObject(
            """
            {
              "ok": true,
              "data": {
                "roots": [
                  {
                    "activityClass": "com.autonavi.map.activity.NewMapActivity",
                    "hasWindowFocus": false,
                    "tree": {
                      "className": "com.android.internal.policy.DecorView",
                      "visibility": "INVISIBLE",
                      "effectiveVisible": false,
                      "children": [
                        {
                          "className": "com.autonavi.map.fragmentcontainer.page.RootLayout",
                          "visibility": "GONE",
                          "effectiveVisible": false,
                          "children": [
                            {
                              "className": "com.autonavi.minimap.ajx3.widget.view.Label",
                              "visibility": "VISIBLE",
                              "effectiveVisible": false,
                              "text": "10米掉头进入旧页面假路"
                            }
                          ]
                        },
                        {
                          "className": "com.autonavi.map.fragmentcontainer.page.RootLayout",
                          "visibility": "VISIBLE",
                          "effectiveVisible": false,
                          "children": [
                            {
                              "className": "com.autonavi.minimap.ajx3.widget.view.Label",
                              "visibility": "VISIBLE",
                              "effectiveVisible": false,
                              "text": "200米"
                            },
                            {
                              "className": "com.autonavi.minimap.ajx3.widget.view.Label",
                              "visibility": "VISIBLE",
                              "effectiveVisible": false,
                              "text": "右转进入南京西路"
                            },
                            {
                              "className": "com.autonavi.minimap.ajx3.widget.view.Label",
                              "visibility": "VISIBLE",
                              "effectiveVisible": false,
                              "text": "剩余 1.5公里 12分钟"
                            }
                          ]
                        }
                      ]
                    }
                  }
                ]
              }
            }
            """.trimIndent(),
        )

        val summary = AmapNavCollector.parseAmapTree(screenOffTree, OrangeProtocol.NavDisplayMode.IMMERSIVE_3D)
        assertNotNull(summary)
        assertEquals(OrangeProtocol.Maneuver.TURN_RIGHT, summary!!.maneuver)
        assertEquals(200L, summary.distToTurnM)
        assertEquals(1500L, summary.remainingM)
        assertEquals(12, summary.remainingMin)
        assertEquals("南京西路", summary.roadName)
    }

    @Test
    fun amapRoutePreviewScreenDoesNotFalseTriggerActiveNavigation() {
        val routePreviewTexts = listOf("返回", "2.4公里", "18分钟", "高德智能推荐", "开始导航", "路线偏好")
        assertNull(AmapNavCollector.parseAmapNavTexts(routePreviewTexts, OrangeProtocol.NavDisplayMode.IMMERSIVE_3D))
    }

    @Test
    fun amapPageStackParsersIdentifyTopPageAndClassifyNaviVsHomeAndPoi() {
        // Mirrors live d17d3990 PageStack query (first 2 stale entries + 3rd live stack with 3 pages)
        val stackQuery = JSONObject(
            """
            {
              "ok": true,
              "data": [
                {"${'$'}addr": "0x5e56df8", "${'$'}class": "com.amap.pages.framework.PageStack", "d": {"${'$'}class": "java.lang.Class"}},
                {
                  "${'$'}addr": "0x779fc98",
                  "${'$'}class": "com.amap.pages.framework.PageStack",
                  "d": [
                    {"${'$'}addr": "0xa27deb0", "${'$'}class": "com.amap.pages.framework.PageStack${'$'}b"},
                    {"${'$'}addr": "0xa27eff8", "${'$'}class": "com.amap.pages.framework.PageStack${'$'}b"}
                  ]
                }
              ]
            }
            """.trimIndent(),
        )
        assertEquals("0xa27eff8", AmapNavCollector.extractTopPageAddrFromPageStackQuery(stackQuery))

        val poiTopDump = JSONObject(
            """
            {
              "ok": true,
              "data": {
                "${'$'}addr": "0xa27eff8",
                "${'$'}class": "com.amap.pages.framework.PageStack${'$'}b",
                "a": {"o": "path://amap_bundle_poi/src/poi.jsx.js"},
                "b": {"e": {"${'$'}class": "com.autonavi.minimap.ajx3.Ajx3Page"}}
              }
            }
            """.trimIndent(),
        )
        val poiInfo = AmapNavCollector.parseAmapTopPageDump(poiTopDump)
        assertNotNull(poiInfo)
        assertEquals(false, AmapNavCollector.classifyAmapTopPage(poiInfo))

        val carNaviInfo = AmapTopPageInfo(
            pageClass = "com.autonavi.minimap.ajx3.Ajx3Page",
            pageUrl = "path://amap_bundle_drive/src/car/navi_page/CarNaviPage.page.js",
        )
        assertEquals(true, AmapNavCollector.classifyAmapTopPage(carNaviInfo))

        val footNaviInfo = AmapTopPageInfo(
            pageClass = "com.autonavi.minimap.ajx3.Ajx3Page",
            pageUrl = "path://amap_bundle_footnavi/src/pages/FootNaviPage.page.js",
        )
        assertEquals(true, AmapNavCollector.classifyAmapTopPage(footNaviInfo))

        val homeInfo = AmapTopPageInfo(
            pageClass = "com.autonavi.bundle.amaphome.page.MapHomeTabPage",
            pageUrl = "",
        )
        assertEquals(false, AmapNavCollector.classifyAmapTopPage(homeInfo))

        // Additional clearly non-nav pages (search, route, plan, mine, bus, foot route result)
        assertEquals(
            false,
            AmapNavCollector.classifyAmapTopPage(
                AmapTopPageInfo("com.autonavi.minimap.ajx3.Ajx3Page", "path://amap_bundle_search/src/SearchPage.page.js"),
            ),
        )
        assertEquals(
            false,
            AmapNavCollector.classifyAmapTopPage(
                AmapTopPageInfo("com.autonavi.minimap.ajx3.Ajx3Page", "path://amap_bundle_route/src/RoutePage.page.js"),
            ),
        )
        assertEquals(
            false,
            AmapNavCollector.classifyAmapTopPage(
                AmapTopPageInfo("com.autonavi.minimap.ajx3.Ajx3Page", "path://amap_bundle_planhome/src/PlanHome.page.js"),
            ),
        )
        assertEquals(
            false,
            AmapNavCollector.classifyAmapTopPage(
                AmapTopPageInfo("com.autonavi.minimap.ajx3.Ajx3Page", "path://amap_bundle_mine/src/MinePage.page.js"),
            ),
        )
        assertEquals(
            false,
            AmapNavCollector.classifyAmapTopPage(
                AmapTopPageInfo("com.autonavi.minimap.ajx3.Ajx3Page", "path://amap_bundle_busline/src/BusLinePage.page.js"),
            ),
        )
        assertEquals(
            false,
            AmapNavCollector.classifyAmapTopPage(
                AmapTopPageInfo("com.autonavi.minimap.ajx3.Ajx3Page", "path://amap_bundle_footnavi/src/pages/FootResultPage.page.js"),
            ),
        )
        assertEquals(
            true,
            AmapNavCollector.classifyAmapTopPage(
                AmapTopPageInfo("com.autonavi.minimap.ajx3.Ajx3Page", "path://amap_bundle_busnavi/src/pages/BusNaviPage.page.js"),
            ),
        )
        assertNull(
            AmapNavCollector.classifyAmapTopPage(
                AmapTopPageInfo("com.autonavi.minimap.ajx3.Ajx3Page", ""),
            ),
        )
    }

    @Test
    fun amapLivePoiCardTextsAndPageStackGateNeverFalseTriggerNavigation() {
        // Exact real-world POI detail card captured on d17d3990 (path://amap_bundle_poi/src/poi.jsx.js)
        val livePoiTexts = listOf(
            "640米",
            "钱塘风情足道汤泉SPA(三新大厦店)",
            "约 24小时营业",
            "路线",
            "打车",
        )
        val livePoiTree = JSONObject(
            """
            {
              "ok": true,
              "data": {
                "roots": [
                  {
                    "activityClass": "com.autonavi.map.activity.NewMapActivity",
                    "tree": {
                      "className": "com.android.internal.policy.DecorView",
                      "effectiveVisible": true,
                      "children": [
                        {"className": "com.autonavi.minimap.ajx3.widget.view.Label", "effectiveVisible": true, "text": "640米"},
                        {"className": "com.autonavi.minimap.ajx3.widget.view.Label", "effectiveVisible": true, "text": "钱塘风情足道汤泉SPA(三新大厦店)"},
                        {"className": "com.autonavi.minimap.ajx3.widget.view.Label", "effectiveVisible": true, "text": "约 24小时营业"},
                        {"className": "com.autonavi.minimap.ajx3.widget.view.Label", "effectiveVisible": true, "text": "路线"},
                        {"className": "com.autonavi.minimap.ajx3.widget.view.Label", "effectiveVisible": true, "text": "打车"}
                      ]
                    }
                  }
                ]
              }
            }
            """.trimIndent(),
        )
        val poiTopPage = AmapTopPageInfo(
            pageClass = "com.autonavi.minimap.ajx3.Ajx3Page",
            pageUrl = "path://amap_bundle_poi/src/poi.jsx.js",
        )

        // Layer 2 hardening: parseAmapViewTree MUST return null even without PageStack info!
        assertNull(AmapNavCollector.parseAmapViewTree(livePoiTexts, OrangeProtocol.NavDisplayMode.IMMERSIVE_3D))
        assertNull(AmapNavCollector.parseAmapViewTree(livePoiTree, OrangeProtocol.NavDisplayMode.IMMERSIVE_3D))
        assertNull(AmapNavCollector.parseAmapViewTree(livePoiTree, OrangeProtocol.NavDisplayMode.IMMERSIVE_3D, poiTopPage))

        // Bare distance + venue name (containing "道") or travel time / POI markers MUST also return null!
        assertNull(
            AmapNavCollector.parseAmapViewTree(
                listOf("640米", "钱塘风情足道汤泉SPA(三新大厦店)"),
                OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
            ),
        )
        assertNull(
            AmapNavCollector.parseAmapViewTree(
                listOf("1.2公里", "钱塘风情足道汤泉SPA(三新大厦店)", "步行15分钟", "4.8评分", "人均¥168", "到这里", "收藏", "详情"),
                OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
            ),
        )
        assertNull(
            AmapNavCollector.parseAmapViewTree(
                listOf("640米", "三新大厦", "地铁2号线A出口", "驾车3分钟", "18:50到达", "路线", "打车"),
                OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
            ),
        )

        // isActivelyNavigating decision MUST be false both with POI PageStack AND with unknown PageStack
        assertFalse(
            AmapNavCollector.evaluateActiveNavigation(
                foregroundPackage = AmapNavCollector.PKG_AMAP,
                foregroundActivity = AmapNavCollector.AMAP_MAIN_ACTIVITY,
                amapTopPage = poiTopPage,
                artSeekTreeNavActive = AmapNavCollector.parseAmapViewTree(livePoiTree) != null,
                artSeekNaviManagerActive = false,
                hasOngoingNavNotification = false,
            ),
        )
        assertFalse(
            AmapNavCollector.evaluateActiveNavigation(
                foregroundPackage = AmapNavCollector.PKG_AMAP,
                foregroundActivity = AmapNavCollector.AMAP_MAIN_ACTIVITY,
                amapTopPage = null,
                artSeekTreeNavActive = AmapNavCollector.parseAmapViewTree(livePoiTree) != null,
                artSeekNaviManagerActive = false,
                hasOngoingNavNotification = false,
            ),
        )

        // Layer 1 PageStack gate: even if stale nav strings linger in the view tree, a non-nav
        // PageStack top page (poi.jsx.js / MapHomeTabPage) MUST immediately return null!
        val staleNavTexts = listOf("200米", "右转进入复兴中路", "剩余 1.4公里 3分钟", "18:50 到达")
        assertNull(AmapNavCollector.parseAmapViewTree(staleNavTexts, OrangeProtocol.NavDisplayMode.IMMERSIVE_3D, poiTopPage))
    }

    @Test
    fun amapActiveNavigationViewTreeParsesSummaryVectorFrameAndIsActivelyNavigating() {
        val activeNavTexts = listOf(
            "200米",
            "右转进入复兴中路",
            "剩余 1.4公里 3分钟",
            "18:50 到达",
        )
        val activeNavTree = JSONObject(
            """
            {
              "ok": true,
              "data": {
                "roots": [
                  {
                    "activityClass": "com.autonavi.map.activity.NewMapActivity",
                    "tree": {
                      "className": "com.android.internal.policy.DecorView",
                      "effectiveVisible": true,
                      "children": [
                        {"className": "com.autonavi.minimap.ajx3.widget.view.Label", "effectiveVisible": true, "text": "200米"},
                        {"className": "com.autonavi.minimap.ajx3.widget.view.Label", "effectiveVisible": true, "text": "右转进入复兴中路"},
                        {"className": "com.autonavi.minimap.ajx3.widget.view.Label", "effectiveVisible": true, "text": "剩余 1.4公里 3分钟"},
                        {"className": "com.autonavi.minimap.ajx3.widget.view.Label", "effectiveVisible": true, "text": "18:50 到达"}
                      ]
                    }
                  }
                ]
              }
            }
            """.trimIndent(),
        )
        val carNaviTopPage = AmapTopPageInfo(
            pageClass = "com.autonavi.minimap.ajx3.Ajx3Page",
            pageUrl = "path://amap_bundle_drive/src/car/navi_page/CarNaviPage.page.js",
        )

        val summary = AmapNavCollector.parseAmapViewTree(
            treeJson = activeNavTree,
            mode = OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
            topPage = carNaviTopPage,
        )
        assertNotNull(summary)
        assertEquals(OrangeProtocol.Maneuver.TURN_RIGHT, summary!!.maneuver)
        assertEquals(200L, summary.distToTurnM)
        assertEquals(1400L, summary.remainingM)
        assertEquals(3, summary.remainingMin)
        assertEquals("复兴中路", summary.roadName)
        assertFalse(summary.nearJunction)

        // Also parses cleanly when PageStack is unavailable (topPage = null)
        val summaryNoStack = AmapNavCollector.parseAmapViewTree(
            texts = activeNavTexts,
            mode = OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
        )
        assertEquals(summary, summaryNoStack)

        // Synthesizes a valid 3D NavVectorFrame matching the parsed NavSummary
        val frame = AmapNavCollector.synthesizeCorridorFrame(
            seq = 7,
            maneuver = summary.maneuver,
            distToTurnM = summary.distToTurnM,
            phase = 0.25f,
            roadName = summary.roadName,
        )
        assertTrue(frame.route.isNotEmpty())
        assertTrue(frame.buildings.isNotEmpty())
        assertEquals("复兴中路", frame.pois.first().name)
        assertEquals("前方右转", frame.pois[1].name)
        val encoded = OrangeProtocol.NavMessage.VectorFrame(frame).encode()
        assertTrue(encoded.size <= OrangeProtocol.MAX_PAYLOAD_BYTES)

        // isActivelyNavigating decision MUST return true with PageStack OR with hardened tree alone
        assertTrue(
            AmapNavCollector.evaluateActiveNavigation(
                foregroundPackage = AmapNavCollector.PKG_AMAP,
                foregroundActivity = AmapNavCollector.AMAP_MAIN_ACTIVITY,
                amapTopPage = carNaviTopPage,
                artSeekTreeNavActive = true,
                artSeekNaviManagerActive = false,
                hasOngoingNavNotification = false,
            ),
        )
        assertTrue(
            AmapNavCollector.evaluateActiveNavigation(
                foregroundPackage = AmapNavCollector.PKG_AMAP,
                foregroundActivity = AmapNavCollector.AMAP_MAIN_ACTIVITY,
                amapTopPage = null,
                artSeekTreeNavActive = (summaryNoStack != null),
                artSeekNaviManagerActive = false,
                hasOngoingNavNotification = false,
            ),
        )

        // Long-distance active nav containing "小时" still parses cleanly when active HUD cues are present
        val longRouteSummary = AmapNavCollector.parseAmapViewTree(
            texts = listOf("500米", "沿深南大道直行", "剩余 42.5公里 1小时15分钟", "退出导航"),
            mode = OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
        )
        assertNotNull(longRouteSummary)
        assertEquals(OrangeProtocol.Maneuver.STRAIGHT, longRouteSummary!!.maneuver)
        assertEquals(500L, longRouteSummary.distToTurnM)
        assertEquals(42_500L, longRouteSummary.remainingM)
        assertEquals(75, longRouteSummary.remainingMin)
        assertEquals("深南大道", longRouteSummary.roadName)
    }

    @Test
    fun synthesizeCorridorFrameProducesValidDynamic3dFramesAndWireRoundTrip() {
        val rightFrameFar = AmapNavCollector.synthesizeCorridorFrame(
            seq = 1,
            maneuver = OrangeProtocol.Maneuver.TURN_RIGHT,
            distToTurnM = 180L,
            phase = 0.25f,
            roadName = "复兴中路",
        )
        val rightFrameNear = AmapNavCollector.synthesizeCorridorFrame(
            seq = 2,
            maneuver = OrangeProtocol.Maneuver.TURN_RIGHT,
            distToTurnM = 35L,
            phase = 0.50f,
            roadName = "复兴中路",
        )
        val leftFrame = AmapNavCollector.synthesizeCorridorFrame(
            seq = 3,
            maneuver = OrangeProtocol.Maneuver.TURN_LEFT,
            distToTurnM = 40L,
            phase = 0.75f,
            roadName = "瑞金二路",
        )
        val uturnFrame = AmapNavCollector.synthesizeCorridorFrame(
            seq = 4,
            maneuver = OrangeProtocol.Maneuver.UTURN,
            distToTurnM = 45L,
            phase = 1.0f,
            roadName = "延安中路",
        )

        // Turning right bends +X at far route end; turning left bends -X
        assertTrue("Right turn near junction should curve +X", rightFrameNear.route.last().xDm > 40)
        assertTrue("Left turn near junction should curve -X", leftFrame.route.last().xDm < -40)
        // Advancing distance moves corridor buildings & POI markers
        assertTrue(rightFrameNear.pois.first().zDm < rightFrameFar.pois.first().zDm)
        assertTrue(rightFrameNear.buildings.isNotEmpty())
        assertEquals("复兴中路", rightFrameNear.pois.first().name)
        assertEquals("前方右转", rightFrameNear.pois[1].name)
        assertEquals("前方掉头", uturnFrame.pois[1].name)

        // Binary wire round-trip check across all maneuver shapes
        for (frame in listOf(rightFrameFar, rightFrameNear, leftFrame, uturnFrame)) {
            val msg = OrangeProtocol.NavMessage.VectorFrame(frame)
            val encoded = msg.encode()
            assertTrue("Frame must fit MAX_PAYLOAD_BYTES", encoded.size <= OrangeProtocol.MAX_PAYLOAD_BYTES)
            assertEquals(msg, OrangeProtocol.NavMessage.decode(encoded))
        }
    }

    // -------------------------------------------------------------------------
    // 3. Strict Ear-Touch Handoff: isActivelyNavigating positive & negative
    // -------------------------------------------------------------------------

    @Test
    fun isActivelyNavigatingAcceptsRealNavScreensAndRejectsHomeMapOrOtherApps() {
        // Positive: Baidu Map dedicated navigation activity
        assertTrue(
            AmapNavCollector.evaluateActiveNavigation(
                foregroundPackage = AmapNavCollector.PKG_BAIDU_MAP,
                foregroundActivity = "com.baidu.navisdk.ui.routeguide.BNRouteGuideActivity",
                amapTopPage = null,
                artSeekTreeNavActive = false,
                artSeekNaviManagerActive = false,
                hasOngoingNavNotification = false,
            ),
        )

        // Positive: Amap NewMapActivity on active CarNaviPage (PageStack)
        assertTrue(
            AmapNavCollector.evaluateActiveNavigation(
                foregroundPackage = AmapNavCollector.PKG_AMAP,
                foregroundActivity = AmapNavCollector.AMAP_MAIN_ACTIVITY,
                amapTopPage = AmapTopPageInfo(
                    pageClass = "com.autonavi.minimap.ajx3.Ajx3Page",
                    pageUrl = "path://amap_bundle_drive/src/car/navi_page/CarNaviPage.page.js",
                ),
                artSeekTreeNavActive = false,
                artSeekNaviManagerActive = false,
                hasOngoingNavNotification = false,
            ),
        )

        // Positive: Amap NewMapActivity with active view-tree nav HUD when PageStack unavailable
        assertTrue(
            AmapNavCollector.evaluateActiveNavigation(
                foregroundPackage = AmapNavCollector.PKG_AMAP,
                foregroundActivity = AmapNavCollector.AMAP_MAIN_ACTIVITY,
                amapTopPage = null,
                artSeekTreeNavActive = true,
                artSeekNaviManagerActive = false,
                hasOngoingNavNotification = false,
            ),
        )

        // Positive: Amap NewMapActivity with active ongoing nav notification fallback
        assertTrue(
            AmapNavCollector.evaluateActiveNavigation(
                foregroundPackage = AmapNavCollector.PKG_AMAP,
                foregroundActivity = AmapNavCollector.AMAP_MAIN_ACTIVITY,
                amapTopPage = null,
                artSeekTreeNavActive = false,
                artSeekNaviManagerActive = false,
                hasOngoingNavNotification = true,
            ),
        )

        // Negative: Amap open on home map (MapHomeTabPage) — MUST return false!
        assertFalse(
            AmapNavCollector.evaluateActiveNavigation(
                foregroundPackage = AmapNavCollector.PKG_AMAP,
                foregroundActivity = AmapNavCollector.AMAP_MAIN_ACTIVITY,
                amapTopPage = AmapTopPageInfo("com.autonavi.bundle.amaphome.page.MapHomeTabPage", ""),
                artSeekTreeNavActive = false,
                artSeekNaviManagerActive = false,
                hasOngoingNavNotification = true, // even if stale notif exists, user is on Home!
            ),
        )

        // Negative: Amap open on POI page (live d17d3990 state!) — MUST return false!
        assertFalse(
            AmapNavCollector.evaluateActiveNavigation(
                foregroundPackage = AmapNavCollector.PKG_AMAP,
                foregroundActivity = AmapNavCollector.AMAP_MAIN_ACTIVITY,
                amapTopPage = AmapTopPageInfo(
                    "com.autonavi.minimap.ajx3.Ajx3Page",
                    "path://amap_bundle_poi/src/poi.jsx.js",
                ),
                artSeekTreeNavActive = false,
                artSeekNaviManagerActive = false,
                hasOngoingNavNotification = false,
            ),
        )

        // Negative: Baidu Map home map without active nav
        assertFalse(
            AmapNavCollector.evaluateActiveNavigation(
                foregroundPackage = AmapNavCollector.PKG_BAIDU_MAP,
                foregroundActivity = "com.baidu.baidumaps.MapsActivity",
                amapTopPage = null,
                artSeekTreeNavActive = false,
                artSeekNaviManagerActive = false,
                hasOngoingNavNotification = false,
            ),
        )

        // Negative: Other foreground app (WeChat / Desktop) even with active nav in background!
        assertFalse(
            AmapNavCollector.evaluateActiveNavigation(
                foregroundPackage = "com.tencent.mm",
                foregroundActivity = "com.tencent.mm.ui.LauncherUI",
                amapTopPage = AmapTopPageInfo("CarNaviPage", "path://amap_bundle_drive/src/car/navi_page/CarNaviPage.page.js"),
                artSeekTreeNavActive = true,
                artSeekNaviManagerActive = true,
                hasOngoingNavNotification = true,
            ),
        )

        // Verify notification helper detects ongoing nav notification & rejects promo notification
        val activeNotif = CapturedNotification(
            key = "amap:1",
            id = 1L,
            packageName = AmapNavCollector.PKG_AMAP,
            title = "高德地图",
            text = "前方150米左转进入淮海中路 剩余1.2公里 8分钟",
            bigText = "",
            ongoing = true,
            timestampMs = 1_000L,
            tickerText = "",
        )
        val promoNotif = CapturedNotification(
            key = "amap:2",
            id = 2L,
            packageName = AmapNavCollector.PKG_AMAP,
            title = "高德地图",
            text = "打车立减10元优惠券",
            bigText = "",
            ongoing = false,
            timestampMs = 2_000L,
            tickerText = "",
        )
        assertTrue(AmapNavCollector.hasActiveNavNotification(AmapNavCollector.PKG_AMAP, listOf(promoNotif, activeNotif), nowMs = 3_000L))
        assertFalse(AmapNavCollector.hasActiveNavNotification(AmapNavCollector.PKG_AMAP, listOf(promoNotif), nowMs = 3_000L))
    }

    // -------------------------------------------------------------------------
    // 4. QQ Music live-verified ArtSeek QRC full-track extraction & domestic LRC
    // -------------------------------------------------------------------------

    @Test
    fun qqMusicFullQrcDocParserExtractsExactPerCharacterSyllablesAndRejectsStaleTracks() {
        // Exact JSON structure live-captured from com.tencent.qqmusic:QQPlayerService on d17d3990
        val qrcQuery = JSONObject(
            """
            {
              "ok": true,
              "data": [
                {
                  "${'$'}addr": "0xdfb95f8",
                  "${'$'}class": "com.lyricengine.base.k",
                  "b": "雪 Distance",
                  "c": "Capper,罗言",
                  "j": true,
                  "e": {
                    "${'$'}class": "java.util.concurrent.CopyOnWriteArrayList",
                    "array": [
                      {"${'$'}class": "com.lyricengine.base.u", "a": "旧歌歌词不应被选中", "b": 1000, "c": 3000, "g": []}
                    ]
                  }
                },
                {
                  "${'$'}addr": "0x77ab618",
                  "${'$'}class": "com.lyricengine.base.k",
                  "b": "一眼万年",
                  "c": "林俊杰",
                  "j": true,
                  "e": {
                    "${'$'}class": "java.util.concurrent.CopyOnWriteArrayList",
                    "array": [
                      {
                        "${'$'}class": "com.lyricengine.base.u",
                        "a": "一眼万年 - 林俊杰 (JJ Lin)",
                        "b": 0,
                        "c": 3380,
                        "g": [
                          {"${'$'}class": "com.lyricengine.base.a", "e": "一", "c": 0, "d": 1, "a": 0, "b": 211},
                          {"${'$'}class": "com.lyricengine.base.a", "e": "JJ", "c": 12, "d": 14, "a": 2532, "b": 211},
                          {"${'$'}class": "com.lyricengine.base.a", "e": "Lin", "c": 15, "d": 18, "a": 2954, "b": 211}
                        ]
                      },
                      {
                        "${'$'}class": "com.lyricengine.base.u",
                        "a": "你的胸膛吻着我的侧脸",
                        "b": 20018,
                        "c": 4380,
                        "g": [
                          {"${'$'}class": "com.lyricengine.base.a", "e": "你", "c": 0, "d": 1, "a": 20348, "b": 550},
                          {"${'$'}class": "com.lyricengine.base.a", "e": "的", "c": 1, "d": 2, "a": 20898, "b": 310},
                          {"${'$'}class": "com.lyricengine.base.a", "e": "脸", "c": 9, "d": 10, "a": 23381, "b": 1010}
                        ]
                      }
                    ]
                  }
                }
              ]
            }
            """.trimIndent(),
        )

        assertEquals(
            "0x77ab618",
            MusicCollector.findMatchingQqLyricDocAddr(qrcQuery, expectedTitle = "一眼万年 (电视剧主题曲)"),
        )

        val lines = MusicCollector.parseQqMusicFullQrcDoc(
            responseJson = qrcQuery,
            expectedTitle = "一眼万年",
            trackDurationMs = 256_000L,
        )
        assertEquals(2, lines.size)
        assertEquals("一眼万年 - 林俊杰 (JJ Lin)", lines[0].text)
        assertEquals(3, lines[0].syllables.size)
        // Multi-char English spans ("JJ", "Lin") preserved accurately
        assertEquals(12, lines[0].syllables[1].charStart)
        assertEquals(2, lines[0].syllables[1].charLen)
        assertEquals(15, lines[0].syllables[2].charStart)
        assertEquals(3, lines[0].syllables[2].charLen)

        assertEquals("你的胸膛吻着我的侧脸", lines[1].text)
        assertEquals(20_018L, lines[1].startMs)
        assertEquals(4_380, lines[1].durMs)
        assertEquals(330, lines[1].syllables[0].offsetMs)
        assertEquals(550, lines[1].syllables[0].durMs)
        assertEquals(3_363, lines[1].syllables[2].offsetMs)
        assertEquals(1_010, lines[1].syllables[2].durMs)

        // Protocol round-trip check
        for (line in lines) {
            val msg = OrangeProtocol.MusicMessage.LyricLine(line)
            assertEquals(msg, OrangeProtocol.MusicMessage.decode(msg.encode()))
        }

        // Requesting a completely different song title rejects stale cached docs
        assertTrue(
            MusicCollector.parseQqMusicFullQrcDoc(qrcQuery, expectedTitle = "稻香").isEmpty(),
        )
    }

    @Test
    fun qqMusicUnobfuscatedUiLyricLinesAndDomesticOnlineApiParsersWork() {
        val uiQuery = JSONObject(
            """
            {
              "ok": true,
              "data": [
                {
                  "${'$'}class": "com.lyricengine.ui.base.f",
                  "mText": "誓言就该比永远更远",
                  "mStartTime": 180160,
                  "mDuration": 3799,
                  "mCharacterUIs": [
                    {"mText": "誓", "mStart": 0, "mEnd": 1, "mStartTime": 180160, "mDuration": 488},
                    {"mText": "言", "mStart": 1, "mEnd": 2, "mStartTime": 180648, "mDuration": 186}
                  ]
                },
                {
                  "${'$'}class": "com.lyricengine.ui.base.f",
                  "mText": "誓言就该比永远更远",
                  "mStartTime": 180160,
                  "mDuration": 3799,
                  "mCharacterUIs": []
                }
              ]
            }
            """.trimIndent(),
        )
        val uiLines = MusicCollector.parseQqMusicUiLyricLines(uiQuery)
        assertEquals(1, uiLines.size) // Deduplicated
        assertEquals("誓言就该比永远更远", uiLines[0].text)
        assertEquals(2, uiLines[0].syllables.size)
        assertEquals(488, uiLines[0].syllables[0].durMs)

        // NetEase search + lyric JSON parsers
        val neSearchJson = """{"result":{"songs":[{"id":1001,"name":"晴天 (Live)","artists":[{"name":"翻唱"}]},{"id":186016,"name":"晴天","artists":[{"name":"周杰伦"}]}]}}"""
        assertEquals(186016L, MusicCollector.parseNeteaseSearchSongId(neSearchJson, "晴天", "周杰伦"))
        val neLrcJson = """{"lrc":{"lyric":"[00:28.50]故事的小黄花\n[00:31.60]从出生那年就飘着"}}"""
        val neParsed = MusicCollector.parseLrcLyrics(MusicCollector.parseNeteaseLyricJson(neLrcJson)!!)
        assertEquals(2, neParsed.size)
        assertEquals("故事的小黄花", neParsed[0].text)

        // QQ Music public search + HTML-escaped lyric JSON parsers
        val qqSearchJson = """{"data":{"song":{"list":[{"songmid":"000yg6pd41Ysc5","songname":"一眼万年","singer":[{"name":"林俊杰"}]}]}}}"""
        assertEquals("000yg6pd41Ysc5", MusicCollector.parseQqSearchSongMid(qqSearchJson, "一眼万年", "林俊杰"))
        val qqLrcJson = """{"lyric":"[00:16.47]泪有点咸有点甜&#10;[00:20.01]It&apos;s fine"}"""
        val qqParsed = MusicCollector.parseLrcLyrics(MusicCollector.parseQqOnlineLyricJson(qqLrcJson)!!)
        assertEquals(2, qqParsed.size)
        assertEquals("It's fine", qqParsed[1].text)
    }

    // -------------------------------------------------------------------------
    // 5. Strict Ear-Touch Handoff: isOnLyricOrPlayerScreen positive & negative
    // -------------------------------------------------------------------------

    @Test
    fun isOnLyricOrPlayerScreenAcceptsPlayerPagesAndRejectsHomeMiniBarOrBackgroundMusic() {
        // Positive: QQ Music NewPlayerActivity (live-verified on d17d3990!)
        assertTrue(
            MusicCollector.evaluateOnLyricOrPlayerScreen(
                foregroundPackage = RootPowerController.PKG_QQ_MUSIC,
                foregroundActivity = "com.tencent.qqmusic.business.playernew.view.NewPlayerActivity",
                artSeekTopActivity = null,
                artSeekTreeHasPlayerOrLyric = false,
            ),
        )

        // Positive: NetEase Cloud Music PlayerActivity
        assertTrue(
            MusicCollector.evaluateOnLyricOrPlayerScreen(
                foregroundPackage = RootPowerController.PKG_NETEASE_MUSIC,
                foregroundActivity = "com.netease.cloudmusic.activity.PlayerActivity",
                artSeekTopActivity = null,
                artSeekTreeHasPlayerOrLyric = false,
            ),
        )

        // Positive: ArtSeek roots confirms resumed NewPlayerActivity even if dumpsys reported shell
        assertTrue(
            MusicCollector.evaluateOnLyricOrPlayerScreen(
                foregroundPackage = RootPowerController.PKG_QQ_MUSIC,
                foregroundActivity = "com.tencent.qqmusic.activity.AppStarterActivity",
                artSeekTopActivity = ArtSeekTopActivity(
                    packageName = RootPowerController.PKG_QQ_MUSIC,
                    className = "com.tencent.qqmusic.business.playernew.view.NewPlayerActivity",
                    resumed = true,
                    hasWindowFocus = true,
                    windowVisibility = 0,
                ),
                artSeekTreeHasPlayerOrLyric = false,
            ),
        )

        // Negative: WeChat foreground while QQ Music plays in background -> MUST be false!
        assertFalse(
            MusicCollector.evaluateOnLyricOrPlayerScreen(
                foregroundPackage = "com.tencent.mm",
                foregroundActivity = "com.tencent.mm.ui.LauncherUI",
                artSeekTopActivity = null,
                artSeekTreeHasPlayerOrLyric = true,
            ),
        )

        // Negative: QQ Music AppStarterActivity browsing Home/Search (exact live d17d3990 tree
        // containing 39px MiniBar SingleLyricView + MainDeskNavigateContainer + search box) -> MUST be false!
        val qqHomeWithMiniBarTree = JSONObject(
            """
            {
              "ok": true,
              "data": {
                "roots": [
                  {
                    "activityClass": "com.tencent.qqmusic.activity.AppStarterActivity",
                    "tree": {
                      "className": "com.android.internal.policy.DecorView",
                      "effectiveVisible": true,
                      "children": [
                        {
                          "className": "android.widget.EditText",
                          "effectiveVisible": true,
                          "desc": "搜索音乐、视频、歌单、歌手、用户"
                        },
                        {
                          "className": "com.tencent.qqmusic.ui.minibar.music.view.MinibarRootLayout",
                          "effectiveVisible": true,
                          "children": [
                            {
                              "className": "com.lyricengine.ui.SingleLyricView",
                              "effectiveVisible": true,
                              "localBounds": {"left": 0, "top": 0, "right": 600, "bottom": 39}
                            },
                            {
                              "className": "com.tencent.qqmusic.business.playercommon.normalplayer.ui.SeekBarCoverView",
                              "effectiveVisible": true
                            }
                          ]
                        },
                        {
                          "className": "com.tencent.qqmusic.ui.minibar.navigation.MainDeskNavigateContainer",
                          "effectiveVisible": true
                        }
                      ]
                    }
                  }
                ]
              }
            }
            """.trimIndent(),
        )
        assertFalse(MusicCollector.isPlayerOrLyricViewTree(qqHomeWithMiniBarTree))
        assertFalse(
            MusicCollector.evaluateOnLyricOrPlayerScreen(
                foregroundPackage = RootPowerController.PKG_QQ_MUSIC,
                foregroundActivity = "com.tencent.qqmusic.activity.AppStarterActivity",
                artSeekTopActivity = null,
                artSeekTreeHasPlayerOrLyric = MusicCollector.isPlayerOrLyricViewTree(qqHomeWithMiniBarTree),
            ),
        )

        // Positive: Single-activity music app (e.g. Spotify MainActivity) showing full-screen lyric view
        val fullscreenLyricTree = JSONObject(
            """
            {
              "ok": true,
              "data": {
                "roots": [
                  {
                    "activityClass": "com.spotify.music.MainActivity",
                    "tree": {
                      "className": "com.android.internal.policy.DecorView",
                      "effectiveVisible": true,
                      "children": [
                        {
                          "className": "com.lyricengine.ui.MultiAnimationLyricView",
                          "effectiveVisible": true,
                          "localBounds": {"left": 0, "top": 200, "right": 1080, "bottom": 1600}
                        }
                      ]
                    }
                  }
                ]
              }
            }
            """.trimIndent(),
        )
        assertTrue(MusicCollector.isPlayerOrLyricViewTree(fullscreenLyricTree))
        assertTrue(
            MusicCollector.evaluateOnLyricOrPlayerScreen(
                foregroundPackage = RootPowerController.PKG_SPOTIFY,
                foregroundActivity = "com.spotify.music.MainActivity",
                artSeekTopActivity = null,
                artSeekTreeHasPlayerOrLyric = MusicCollector.isPlayerOrLyricViewTree(fullscreenLyricTree),
            ),
        )

        // Negative: MV video player or lyric download screen is NOT the music lyric screen
        assertFalse(
            MusicCollector.isPlayerOrLyricActivityName(
                RootPowerController.PKG_QQ_MUSIC,
                "com.tencent.qqmusic.activity.PortMVPlayerActivity",
            ),
        )
        assertFalse(
            MusicCollector.isPlayerOrLyricActivityName(
                RootPowerController.PKG_QQ_MUSIC,
                "com.tencent.qqmusic.activity.DownloadLyricAndAlbumActivity",
            ),
        )
    }
}
