package com.rayneoorange.os.root

import com.rayneoorange.os.notify.CapturedNotification
import com.rayneoorange.os.protocol.OrangeProtocol
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ArtSeekAndCollectorsTest {

    // -------------------------------------------------------------------------
    // 1. ArtSeek 0.1.2 NDJSON wire request & response envelope tests
    // -------------------------------------------------------------------------

    @Test
    fun artSeekWireBuildsExact012RequestsWithParamsNestingAndNoCmdKey() {
        val ping = ArtSeekWire.buildPingRequest()
        assertEquals("ping", ping.getString("op"))
        assertFalse(ping.has("cmd"))
        assertFalse(ping.has("id"))
        assertFalse(ping.has("params"))

        val roots = ArtSeekWire.buildRootsRequest(AmapNavCollector.PKG_AMAP)
        assertEquals("roots", roots.getString("op"))
        assertEquals(AmapNavCollector.PKG_AMAP, roots.getString("pkg"))
        assertFalse(roots.has("cmd"))

        val tree = ArtSeekWire.buildTreeRequest(AmapNavCollector.PKG_AMAP, maxDepth = 16)
        assertEquals("tree", tree.getString("op"))
        assertEquals(AmapNavCollector.PKG_AMAP, tree.getString("pkg"))
        assertFalse(tree.has("maxDepth"))
        assertFalse(tree.has("focused"))
        assertFalse(tree.has("cmd"))
        assertEquals(16, tree.getJSONObject("params").getInt("maxDepth"))

        val inst = ArtSeekWire.buildInstancesRequest(AmapNavCollector.PKG_AMAP, "*NaviManager*", limit = 32)
        assertEquals("instances", inst.getString("op"))
        assertEquals(AmapNavCollector.PKG_AMAP, inst.getString("pkg"))
        assertFalse(inst.has("pattern"))
        assertFalse(inst.has("type"))
        val instParams = inst.getJSONObject("params")
        assertEquals("*NaviManager*", instParams.getString("type"))
        assertEquals(32, instParams.getInt("limit"))

        val dumpStr = ArtSeekWire.buildDumpObjRequest(AmapNavCollector.PKG_AMAP, "0x12c04000", depth = 2)
        assertEquals("dumpobj", dumpStr.getString("op"))
        assertEquals("0x12c04000", dumpStr.getJSONObject("params").getString("addr"))
        assertEquals(2, dumpStr.getJSONObject("params").getInt("depth"))

        val dumpLong = ArtSeekWire.buildDumpObjRequest(AmapNavCollector.PKG_AMAP, 0x12c04000L, depth = 3)
        assertEquals(0x12c04000L, dumpLong.getJSONObject("params").getLong("addr"))
        assertEquals(3, dumpLong.getJSONObject("params").getInt("depth"))

        val strSearch = ArtSeekWire.buildStrSearchRequest(AmapNavCollector.PKG_AMAP, "复兴中路", limit = 16)
        assertEquals("strsearch", strSearch.getString("op"))
        assertEquals("复兴中路", strSearch.getJSONObject("params").getString("needle"))
        assertEquals(16, strSearch.getJSONObject("params").getInt("limit"))

        val spec = ArtSeekWire.buildScanDumpQuerySpec("*NaviManager*", limit = 8, dumpDepth = 2, collection = true)
        val query = ArtSeekWire.buildQueryRequest(AmapNavCollector.PKG_AMAP, spec)
        assertEquals("query", query.getString("op"))
        assertEquals(AmapNavCollector.PKG_AMAP, query.getString("pkg"))
        assertFalse(query.has("spec"))
        val qParams = query.getJSONObject("params")
        assertEquals("scan", qParams.getJSONObject("root").getString("kind"))
        assertEquals("*NaviManager*", qParams.getJSONObject("root").getString("type"))
        assertEquals(8, qParams.getJSONObject("root").getInt("limit"))
        assertTrue(qParams.getBoolean("collection"))
        val step0 = qParams.getJSONArray("steps").getJSONObject(0)
        assertEquals("dump", step0.getString("op"))
        assertEquals(2, step0.getInt("depth"))
    }

    @Test
    fun artSeekWireParsesPingVersionAndOkFalseErrorsCleanly() {
        val okPingLine = """{"ok":true,"meta":{"elapsedMs":4},"data":{"version":"0.1.2","layoutLoaded":true},"error":null}"""
        val parsedOk = ArtSeekWire.parseResponseLine(okPingLine)
        assertTrue(parsedOk.isSuccess)
        val pingJson = parsedOk.getOrThrow()
        assertEquals("v0.1.2", ArtSeekWire.parsePingVersionLabel(pingJson))
        assertTrue(ArtSeekWire.parsePingLayoutLoaded(pingJson))

        val alreadyPrefixed = JSONObject("""{"ok":true,"data":{"version":"v0.2.0","layoutLoaded":false}}""")
        assertEquals("v0.2.0", ArtSeekWire.parsePingVersionLabel(alreadyPrefixed))
        assertFalse(ArtSeekWire.parsePingLayoutLoaded(alreadyPrefixed))

        val errLine = """{"ok":false,"meta":{},"data":null,"error":{"code":"TARGET_NOT_FOUND","message":"process com.autonavi.minimap not running"}}"""
        val parsedErr = ArtSeekWire.parseResponseLine(errLine)
        assertTrue(parsedErr.isFailure)
        val ex = parsedErr.exceptionOrNull()
        assertTrue(ex is IllegalStateException)
        assertTrue(ex is ArtSeekProtocolException)
        assertEquals("TARGET_NOT_FOUND: process com.autonavi.minimap not running", ex?.message)

        val errNoObj = ArtSeekWire.parseResponseLine("""{"ok":false,"error":null}""")
        assertTrue(errNoObj.isFailure)
        assertTrue(errNoObj.exceptionOrNull() is IllegalStateException)

        val badJson = ArtSeekWire.parseResponseLine("not-json-at-all")
        assertTrue(badJson.isFailure)
    }

    // -------------------------------------------------------------------------
    // 2. AmapNavCollector tree (text + desc + visibility), NaviManager query, & Chinese parsing
    // -------------------------------------------------------------------------

    @Test
    fun amapTreeParsingReadsTextAndDescAndSkipsHiddenOffscreenSubtrees() {
        val treeResponse = JSONObject(
            """
            {
              "ok": true,
              "meta": {"pkg": "com.autonavi.minimap"},
              "data": {
                "roots": [
                  {
                    "activity": "com.autonavi.map.activity.NewMapActivity",
                    "tree": {
                      "className": "com.android.internal.policy.DecorView",
                      "effectiveVisible": true,
                      "children": [
                        {
                          "className": "android.widget.LinearLayout",
                          "effectiveVisible": false,
                          "children": [
                            {
                              "className": "android.widget.TextView",
                              "effectiveVisible": true,
                              "text": "10米后掉头进入测试假路"
                            }
                          ]
                        },
                        {
                          "className": "android.widget.TextView",
                          "visibility": "GONE",
                          "text": "20米左转进入隐藏路"
                        },
                        {
                          "className": "android.widget.ImageView",
                          "effectiveVisible": true,
                          "text": "",
                          "desc": "前方180米右转"
                        },
                        {
                          "className": "android.widget.TextView",
                          "effectiveVisible": true,
                          "text": "进入复兴中路"
                        },
                        {
                          "className": "android.widget.TextView",
                          "effectiveVisible": true,
                          "text": "剩余 1.8公里 14分钟"
                        }
                      ]
                    }
                  }
                ]
              }
            }
            """.trimIndent(),
        )

        val texts = AmapNavCollector.extractVisibleTreeTexts(treeResponse)
        assertEquals(listOf("前方180米右转", "进入复兴中路", "剩余 1.8公里 14分钟"), texts)

        val summary = AmapNavCollector.parseAmapTree(treeResponse, OrangeProtocol.NavDisplayMode.IMMERSIVE_3D)
        assertNotNull(summary)
        assertEquals(OrangeProtocol.Maneuver.TURN_RIGHT, summary!!.maneuver)
        assertEquals(180L, summary.distToTurnM)
        assertEquals(1800L, summary.remainingM)
        assertEquals(14, summary.remainingMin)
        assertEquals("复兴中路", summary.roadName)
        assertFalse(summary.nearJunction)
    }

    @Test
    fun amapTreeIdleMapScaleBarDoesNotTriggerFalsePositiveNav() {
        val idleMapTree = JSONObject(
            """
            {
              "ok": true,
              "data": {
                "roots": [
                  {
                    "tree": {
                      "className": "com.android.internal.policy.DecorView",
                      "effectiveVisible": true,
                      "children": [
                        {"className": "android.widget.TextView", "effectiveVisible": true, "text": "搜索地点、公交、地铁"},
                        {"className": "android.widget.TextView", "effectiveVisible": true, "text": "500米"},
                        {"className": "android.widget.TextView", "effectiveVisible": true, "desc": "路线"},
                        {"className": "android.widget.TextView", "effectiveVisible": true, "text": "打车"}
                      ]
                    }
                  }
                ]
              }
            }
            """.trimIndent(),
        )

        assertNull(AmapNavCollector.parseAmapTree(idleMapTree, OrangeProtocol.NavDisplayMode.IMMERSIVE_3D))
    }

    @Test
    fun amapNaviManagerQueryResultParsesActiveAndSkipsInactiveInstances() {
        val inactiveQuery = JSONObject(
            """
            {
              "ok": true,
              "data": [
                {
                  "className": "com.amap.bundle.drive.navi.naviwrapper.NaviManager",
                  "fields": {
                    "mIsNavigating": false
                  }
                }
              ]
            }
            """.trimIndent(),
        )
        assertNull(AmapNavCollector.parseNaviManagerQueryResult(inactiveQuery, OrangeProtocol.NavDisplayMode.IMMERSIVE_3D))

        val activeFootQuery = JSONObject(
            """
            {
              "ok": true,
              "data": [
                {
                  "className": "com.autonavi.minimap.route.foot.impl.FootNaviManager",
                  "fields": {
                    "isNavigating": true,
                    "mNextRoadName": "瑞金二路",
                    "mSegmentRemainDist": 42,
                    "mRouteRemainDist": 950,
                    "mRouteRemainTime": 720,
                    "mIconType": 2
                  }
                }
              ]
            }
            """.trimIndent(),
        )
        val summary = AmapNavCollector.parseNaviManagerQueryResult(activeFootQuery, OrangeProtocol.NavDisplayMode.LITE)
        assertNotNull(summary)
        assertEquals(OrangeProtocol.Maneuver.TURN_LEFT, summary!!.maneuver)
        assertEquals(42L, summary.distToTurnM)
        assertEquals(950L, summary.remainingM)
        assertEquals(12, summary.remainingMin)
        assertTrue(summary.nearJunction)
        assertEquals("瑞金二路", summary.roadName)
        assertEquals(OrangeProtocol.NavDisplayMode.LITE, summary.mode)
    }

    @Test
    fun amapChineseNotificationParsingExtractsManeuverDistanceAndRoadAccurately() {
        // Turn + ETA containing "到达" must NOT misclassify as ARRIVE!
        val rightTurn = AmapNavCollector.parseAmapNotification(
            title = "高德地图",
            body = "前方 120 米右转进入复兴中路 剩余 1.6 公里 预计 14 分钟到达",
            mode = OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
        )
        assertEquals(OrangeProtocol.Maneuver.TURN_RIGHT, rightTurn.maneuver)
        assertEquals(120L, rightTurn.distToTurnM)
        assertEquals(1600L, rightTurn.remainingM)
        assertEquals(14, rightTurn.remainingMin)
        assertEquals("复兴中路", rightTurn.roadName)
        assertFalse(rightTurn.nearJunction)

        // Slight left + remaining in meters
        val slightLeft = AmapNavCollector.parseAmapNotification(
            title = "淮海中路",
            body = "45米向左前方行驶，剩余 1200 米 15 分钟",
            mode = OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
        )
        assertEquals(OrangeProtocol.Maneuver.SLIGHT_LEFT, slightLeft.maneuver)
        assertEquals(45L, slightLeft.distToTurnM)
        assertEquals(1200L, slightLeft.remainingM)
        assertEquals(15, slightLeft.remainingMin)
        assertTrue(slightLeft.nearJunction)
        assertEquals("淮海中路", slightLeft.roadName)

        // U-turn & Roundabout & Arrive
        assertEquals(
            OrangeProtocol.Maneuver.UTURN,
            AmapNavCollector.parseAmapNotification("", "前方 200 米掉头进入延安中路", OrangeProtocol.NavDisplayMode.LITE).maneuver,
        )
        assertEquals(
            OrangeProtocol.Maneuver.ROUNDABOUT,
            AmapNavCollector.parseAmapNotification("", "300米进入环岛", OrangeProtocol.NavDisplayMode.LITE).maneuver,
        )
        assertEquals(
            OrangeProtocol.Maneuver.ARRIVE,
            AmapNavCollector.parseAmapNotification("", "前方 25 米即将到达目的地", OrangeProtocol.NavDisplayMode.LITE).maneuver,
        )
    }

    // -------------------------------------------------------------------------
    // 3. MusicCollector multi-line demo tracks & QQ Music ArtSeek parsers
    // -------------------------------------------------------------------------

    @Test
    fun musicDemoTracksHaveThreeClassicsWithValidExpressiveSyllablesAndWireRoundTrip() {
        val tracks = MusicCollector.DEMO_TRACKS
        assertEquals(3, tracks.size)
        assertEquals(listOf("晴天", "富士山下", "兰亭序"), tracks.map { it.title })

        for (track in tracks) {
            assertTrue("${track.title} should have >= 6 lines", track.lines.size in 6..16)
            assertEquals(track.lines.first().startMs, track.initialPosMs)
            assertTrue(track.loopEndMs > track.lines.last().startMs)

            var prevStart = -1L
            for (idx in track.lines.indices) {
                val line = track.toProtocolLyricLine(idx)
                assertTrue("Timestamps must strictly increase", line.startMs > prevStart)
                prevStart = line.startMs

                assertTrue(line.text.toByteArray(Charsets.UTF_8).size <= OrangeProtocol.MAX_MUSIC_LYRIC_BYTES)
                assertTrue(line.syllables.size in 1..OrangeProtocol.MAX_LYRIC_SYLLABLES)

                // Monotonic syllables bounded within durMs
                var prevOffset = -1
                for (syl in line.syllables) {
                    assertTrue(syl.offsetMs >= prevOffset)
                    assertTrue(syl.offsetMs + syl.durMs <= line.durMs)
                    prevOffset = syl.offsetMs
                }

                // Final sung syllable should be held longer than average earlier syllable
                val firstDur = line.syllables.first().durMs
                val lastDur = line.syllables.last().durMs
                assertTrue(
                    "Expected held final syllable ($lastDur ms) > first ($firstDur ms) in '${line.text}'",
                    lastDur > firstDur,
                )

                // Wire protocol round-trip
                val msg = OrangeProtocol.MusicMessage.LyricLine(line)
                val encoded = msg.encode()
                assertTrue(encoded.size <= OrangeProtocol.MAX_PAYLOAD_BYTES)
                assertEquals(msg, OrangeProtocol.MusicMessage.decode(encoded))
            }
        }
    }

    @Test
    fun qqMusicArtSeekTreeAndQueryParsersExtractLiveLyrics() {
        val treeJson = JSONObject(
            """
            {
              "ok": true,
              "data": {
                "roots": [
                  {
                    "tree": {
                      "className": "com.android.internal.policy.DecorView",
                      "effectiveVisible": true,
                      "children": [
                        {"className": "android.widget.TextView", "effectiveVisible": true, "text": "01:24"},
                        {"className": "android.widget.Button", "effectiveVisible": true, "desc": "播放"},
                        {"className": "com.tencent.qqmusic.lyric.LyricView", "effectiveVisible": false, "text": "隐藏旧歌词"},
                        {"className": "com.tencent.qqmusic.lyric.KaraokeLyricView", "effectiveVisible": true, "desc": "兰亭临帖 行书如行云流水"}
                      ]
                    }
                  }
                ]
              }
            }
            """.trimIndent(),
        )
        assertEquals("兰亭临帖 行书如行云流水", MusicCollector.parseQqMusicLyricFromTree(treeJson))

        val queryJson = JSONObject(
            """
            {
              "ok": true,
              "data": [
                {
                  "className": "com.tencent.qqmusic.lyric.LyricController",
                  "fields": {
                    "mCurrentLine": "故事的小黄花"
                  }
                }
              ]
            }
            """.trimIndent(),
        )
        assertEquals("故事的小黄花", MusicCollector.parseQqMusicLyricFromQuery(queryJson))

        val errQuery = JSONObject("""{"ok":false,"error":{"code":"ERR","message":"not found"}}""")
        assertNull(MusicCollector.parseQqMusicLyricFromQuery(errQuery))
    }

    @Test
    fun qqMusicQrcDocSelectionPrefersOriginalUnwrappedQrcOverTranslationAndWrappedCopies() {
        val indexQuery = JSONObject(
            """
            {
              "ok": true,
              "data": [
                {"${'$'}addr": "0x1", "b": "Take Me To Your Heart (《吻别》英文版)", "a": 10, "g": 0, "j": false},
                {"${'$'}addr": "0x2", "b": "Take Me To Your Heart (《吻别》英文版)", "a": 20, "g": 78, "j": false},
                {"${'$'}addr": "0x3", "b": "Take Me To Your Heart (《吻别》英文版)", "a": 20, "g": 0, "j": true}
              ]
            }
            """.trimIndent(),
        )
        assertEquals(
            "0x3",
            MusicCollector.findMatchingQqLyricDocAddr(indexQuery, expectedTitle = "Take Me to Your Heart"),
        )

        val svcQuery = JSONObject(
            """
            {
              "ok": true,
              "data": [
                {
                  "${'$'}addr": "0x10",
                  "b": "Take Me To Your Heart (《吻别》英文版)",
                  "a": 10,
                  "g": 0,
                  "j": false,
                  "e": {
                    "array": [
                      {"a": "藏身于雨雪之中", "b": 18160, "c": 2960},
                      {"a": "努力忘记", "b": 21120, "c": 2000}
                    ]
                  }
                },
                {
                  "${'$'}addr": "0x20",
                  "b": "Take Me To Your Heart (《吻别》英文版)",
                  "a": 20,
                  "g": 0,
                  "j": true,
                  "e": {
                    "array": [
                      {
                        "a": "Hiding from the rain and snow",
                        "b": 17600,
                        "c": 2868,
                        "g": [{"a": 18162, "b": 309, "c": 0, "d": 7}]
                      }
                    ]
                  }
                }
              ]
            }
            """.trimIndent(),
        )
        val lines = MusicCollector.parseQqMusicFullQrcDoc(svcQuery, expectedTitle = "Take Me to Your Heart")
        assertEquals(1, lines.size)
        assertEquals("Hiding from the rain and snow", lines[0].text)
    }

    // -------------------------------------------------------------------------
    // 4. Online LRC parser & Notification status-bar lyric extraction
    // -------------------------------------------------------------------------

    @Test
    fun lrcParserExtractsTimestampsSortsComputesDurationsAndSkipsMetadataAndBlanks() {
        val rawLrc = """
            [ti:晴天]
            [ar:周杰伦]
            [al:叶惠美]
            [by:lrclib]
            [offset:0]
            [00:35.200]童年的荡秋千
            [00:28.50][01:45.20]故事的小黄花
            [00:31.60]   
            [00:31.80]从出生那年就飘着
            [00:40.00]
            [01:50.2]刮风这天我试过握着你手
            Not a timed line at all
        """.trimIndent()

        val lines = MusicCollector.parseLrcLyrics(rawLrc, trackDurationMs = 114_000L)
        assertEquals(5, lines.size)

        // Chronological order with sequential 0-based line indices
        assertEquals(listOf(0, 1, 2, 3, 4), lines.map { it.lineIndex })
        assertEquals(listOf(28_500L, 31_800L, 35_200L, 105_200L, 110_200L), lines.map { it.startMs })
        assertEquals(
            listOf(
                "故事的小黄花",
                "从出生那年就飘着",
                "童年的荡秋千",
                "故事的小黄花",
                "刮风这天我试过握着你手",
            ),
            lines.map { it.text },
        )

        // Blank timestamp [00:31.60] bounds line 0 (31600 - 28500 = 3100ms),
        // [00:40.00] bounds line 2 (40000 - 35200 = 4800ms),
        // [01:50.2] bounds line 3 (110200 - 105200 = 5000ms),
        // trackDurationMs (114000) bounds last line (114000 - 110200 = 3800ms).
        assertEquals(3_100, lines[0].durMs)
        assertEquals(3_400, lines[1].durMs)
        assertEquals(4_800, lines[2].durMs)
        assertEquals(5_000, lines[3].durMs)
        assertEquals(3_800, lines[4].durMs)

        // Every parsed line builds valid expressive syllables & passes binary protocol round-trip
        for (line in lines) {
            assertTrue(line.syllables.isNotEmpty())
            val msg = OrangeProtocol.MusicMessage.LyricLine(line)
            assertEquals(msg, OrangeProtocol.MusicMessage.decode(msg.encode()))
        }

        // Metadata-only or empty LRC returns empty list
        assertTrue(MusicCollector.parseLrcLyrics("[ti:Instrumental]\n[ar:Artist]\n[00:10.00]   ").isEmpty())
    }

    @Test
    fun musicNotificationLyricExtractorPrefersTickerAndSkipsTrackMetadataDuplicates() {
        val metaOnlyNotif = CapturedNotification(
            key = "qq:media",
            id = 1L,
            packageName = RootPowerController.PKG_QQ_MUSIC,
            title = "晴天",
            text = "周杰伦",
            bigText = "晴天 - 周杰伦",
            ongoing = true,
            timestampMs = 1_000L,
            tickerText = "",
        )
        assertNull(MusicCollector.extractNotificationLyric(listOf(metaOnlyNotif), title = "晴天", artist = "周杰伦"))

        val tickerLyricNotif = CapturedNotification(
            key = "qq:lyric",
            id = 2L,
            packageName = RootPowerController.PKG_QQ_MUSIC,
            title = "晴天",
            text = "周杰伦",
            bigText = "",
            ongoing = true,
            timestampMs = 2_000L,
            tickerText = "从出生那年就飘着",
        )
        assertEquals(
            "从出生那年就飘着",
            MusicCollector.extractNotificationLyric(listOf(metaOnlyNotif, tickerLyricNotif), title = "晴天", artist = "周杰伦"),
        )
    }

    // -------------------------------------------------------------------------
    // 5. Dual-map (Baidu Map + Amap) live notification parsing & promo filtering
    // -------------------------------------------------------------------------

    @Test
    fun navNotificationParsingSupportsBothBaiduMapAndAmapAndRejectsNonNavPromos() {
        // Baidu Map active turn with "距目的地" + "约12分钟"
        val baiduTurn = AmapNavCollector.parseNavNotification(
            packageName = AmapNavCollector.PKG_BAIDU_MAP,
            title = "前方350米左转进入建国路",
            body = "距目的地2.4公里 约12分钟",
            mode = OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
        )
        assertNotNull(baiduTurn)
        assertEquals(OrangeProtocol.Maneuver.TURN_LEFT, baiduTurn!!.maneuver)
        assertEquals(350L, baiduTurn.distToTurnM)
        assertEquals(2400L, baiduTurn.remainingM)
        assertEquals(12, baiduTurn.remainingMin)
        assertEquals("建国路", baiduTurn.roadName)
        assertFalse(baiduTurn.nearJunction)

        // Baidu Map straight road with "沿...直行" and hour+minute ETA
        val baiduStraight = AmapNavCollector.parseNavNotification(
            packageName = AmapNavCollector.PKG_BAIDU_MAP,
            title = "百度地图导航中",
            body = "沿深南大道直行500米，剩余 42.5 公里 1小时15分钟",
            mode = OrangeProtocol.NavDisplayMode.LITE,
        )
        assertNotNull(baiduStraight)
        assertEquals(OrangeProtocol.Maneuver.STRAIGHT, baiduStraight!!.maneuver)
        assertEquals(500L, baiduStraight.distToTurnM)
        assertEquals(42_500L, baiduStraight.remainingM)
        assertEquals(75, baiduStraight.remainingMin)
        assertEquals("深南大道", baiduStraight.roadName)
        assertEquals(OrangeProtocol.NavDisplayMode.LITE, baiduStraight.mode)

        // Baidu Map slight right near junction + fallback road label when title is generic
        val baiduNear = AmapNavCollector.parseNavNotification(
            packageName = AmapNavCollector.PKG_BAIDU_MAP,
            title = "百度地图",
            body = "前方40米靠右进入辅路 距终点800米 3分钟",
            mode = OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
        )
        assertNotNull(baiduNear)
        assertEquals(OrangeProtocol.Maneuver.SLIGHT_RIGHT, baiduNear!!.maneuver)
        assertEquals(40L, baiduNear.distToTurnM)
        assertEquals(800L, baiduNear.remainingM)
        assertEquals(3, baiduNear.remainingMin)
        assertTrue(baiduNear.nearJunction)
        assertEquals("辅路", baiduNear.roadName)

        // Amap active live notification
        val amapTurn = AmapNavCollector.parseNavNotification(
            packageName = AmapNavCollector.PKG_AMAP,
            title = "高德地图",
            body = "前方 180 米右转进入淮海中路 剩余 1.9 公里 11 分钟",
            mode = OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
        )
        assertNotNull(amapTurn)
        assertEquals(OrangeProtocol.Maneuver.TURN_RIGHT, amapTurn!!.maneuver)
        assertEquals(180L, amapTurn.distToTurnM)
        assertEquals(1900L, amapTurn.remainingM)
        assertEquals(11, amapTurn.remainingMin)
        assertEquals("淮海中路", amapTurn.roadName)

        // Non-navigation promo/idle notifications for BOTH maps MUST return null!
        assertNull(
            AmapNavCollector.parseNavNotification(
                packageName = AmapNavCollector.PKG_BAIDU_MAP,
                title = "百度地图",
                body = "签到领红包，打车立减10元",
                mode = OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
            ),
        )
        assertNull(
            AmapNavCollector.parseNavNotification(
                packageName = AmapNavCollector.PKG_AMAP,
                title = "高德地图",
                body = "周末出游推荐，周边美食低至5折",
                mode = OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
            ),
        )
    }
}
