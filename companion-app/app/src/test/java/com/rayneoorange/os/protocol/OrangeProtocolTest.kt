package com.rayneoorange.os.protocol

import com.rayneoorange.os.protocol.RnLinkProtocol.toHexString
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class OrangeProtocolTest {

    @Test
    fun goldenByteVectorsMatchRustOrangeProtocol() {
        // 1. ClockSync(2026-12-19 wd=6 20:09:19) == 01 01 EA 07 0C 13 06 14 09 13
        val clock = OrangeProtocol.SystemMessage.Clock(
            OrangeProtocol.ClockSync(
                year = 2026,
                month = 12,
                day = 19,
                weekday = 6,
                hour = 20,
                minute = 9,
                second = 19,
            ),
        )
        val clockBytes = clock.encode()
        assertEquals("0101ea070c1306140913", clockBytes.toHexString())
        assertEquals(clock, OrangeProtocol.SystemMessage.decode(clockBytes))

        // 2. NotificationDismiss(0x12345678) == 01 02 78 56 34 12
        val dismiss = OrangeProtocol.NotifyMessage.Dismiss(OrangeProtocol.NotificationDismiss(0x12345678L))
        val dismissBytes = dismiss.encode()
        assertEquals("010278563412", dismissBytes.toHexString())
        assertEquals(dismiss, OrangeProtocol.NotifyMessage.decode(dismissBytes))

        // 3. NavStop == 01 01 03
        val navStopBytes = OrangeProtocol.NavMessage.Stop.encode()
        assertEquals("010103", navStopBytes.toHexString())
        assertEquals(
            OrangeProtocol.AppPayload.Nav(OrangeProtocol.NavMessage.Stop),
            OrangeProtocol.AppPayload.decode(navStopBytes),
        )

        // 4. MusicControl.VolumeDelta(-5) == 01 02 04 04 FB
        val volDown = OrangeProtocol.MusicMessage.Control(OrangeProtocol.MusicControl.VolumeDelta(-5))
        val volBytes = volDown.encode()
        assertEquals("01020404fb", volBytes.toHexString())
        assertEquals(
            OrangeProtocol.AppPayload.Music(volDown),
            OrangeProtocol.AppPayload.decode(volBytes),
        )

        // 5. ClearLyrics == 01 02 03
        val clearBytes = OrangeProtocol.MusicMessage.ClearLyrics.encode()
        assertEquals("010203", clearBytes.toHexString())
        assertEquals(
            OrangeProtocol.AppPayload.Music(OrangeProtocol.MusicMessage.ClearLyrics),
            OrangeProtocol.AppPayload.decode(clearBytes),
        )
    }

    @Test
    fun systemAllMessagesRoundTrip() {
        val cases = listOf(
            OrangeProtocol.SystemMessage.Clock(OrangeProtocol.ClockSync(2026, 12, 19, 6, 20, 9, 19)),
            OrangeProtocol.SystemMessage.Phone(OrangeProtocol.PhoneState(87, charging = true, screenOn = false, rssiDbm = -63)),
            OrangeProtocol.SystemMessage.Settings(
                OrangeProtocol.SettingsSync(
                    wakeMode = OrangeProtocol.WakeMode.OFF,
                    distancePreset = 0,
                    brightness = 45,
                    parallaxPct = 0,
                    lightHome = false,
                    tapSensitivity = OrangeProtocol.TAP_SENSITIVITY_LOW,
                    wakeAngleDeg = 12,
                ),
            ),
            OrangeProtocol.SystemMessage.Settings(
                OrangeProtocol.SettingsSync(
                    wakeMode = OrangeProtocol.WakeMode.HEAD_UP,
                    distancePreset = 2,
                    brightness = 210,
                    parallaxPct = 100,
                    lightHome = true,
                    tapSensitivity = OrangeProtocol.TAP_SENSITIVITY_MEDIUM,
                    wakeAngleDeg = 19,
                ),
            ),
            OrangeProtocol.SystemMessage.Settings(
                OrangeProtocol.SettingsSync(
                    wakeMode = OrangeProtocol.WakeMode.HEAD_DOWN,
                    distancePreset = 1,
                    brightness = 255,
                    parallaxPct = 160,
                    lightHome = true,
                    tapSensitivity = OrangeProtocol.TAP_SENSITIVITY_HIGH,
                    wakeAngleDeg = 32,
                ),
            ),
            OrangeProtocol.SystemMessage.Handoff(OrangeProtocol.HandoffCmd.START_NAV),
            OrangeProtocol.SystemMessage.Handoff(OrangeProtocol.HandoffCmd.START_MUSIC),
            OrangeProtocol.SystemMessage.Handoff(OrangeProtocol.HandoffCmd.START_READER),
            OrangeProtocol.SystemMessage.Handoff(OrangeProtocol.HandoffCmd.WAKE_HOME),
            OrangeProtocol.SystemMessage.Handoff(OrangeProtocol.HandoffCmd.PAUSE_BY_PHONE_WAKE),
            OrangeProtocol.SystemMessage.Handoff(OrangeProtocol.HandoffCmd.STOP_PROJECTION),
            OrangeProtocol.SystemMessage.Status(
                OrangeProtocol.GlassesStatus(
                    screenOn = true,
                    activeApp = OrangeProtocol.APP_ID_NAV,
                    batLeft = 92,
                    batRight = 89,
                    worn = true,
                    handoffActive = true,
                    fpsX10 = 598,
                ),
            ),
        )

        for (msg in cases) {
            val encoded = msg.encode()
            assertTrue(encoded.size <= OrangeProtocol.MAX_PAYLOAD_BYTES)
            assertEquals(OrangeProtocol.PROTOCOL_VERSION, encoded[0].toInt() and 0xFF)
            assertEquals(msg, OrangeProtocol.SystemMessage.decode(encoded))
        }
    }

    @Test
    fun notifyChineseAndMaxCapacityMatchesRustSize() {
        val toast = OrangeProtocol.NotifyMessage.Toast(
            OrangeProtocol.NotificationToast(
                id = 1001L,
                app = OrangeProtocol.NotifyAppKind.WECHAT,
                ttlMs = 4500,
                sender = "微信 · 张三",
                preview = "在复兴中路全家便利店门口等你，到了说一声！",
            ),
        )
        val bytes = toast.encode()
        assertTrue(bytes.size <= OrangeProtocol.MAX_PAYLOAD_BYTES)
        assertEquals(toast, OrangeProtocol.NotifyMessage.decode(bytes))

        val maxToast = OrangeProtocol.NotifyMessage.Toast(
            OrangeProtocol.NotificationToast(
                id = 0xFFFFFFFFL,
                app = OrangeProtocol.NotifyAppKind.WECHAT,
                ttlMs = 0xFFFF,
                sender = "A".repeat(40),
                preview = "B".repeat(128),
            ),
        )
        val maxBytes = maxToast.encode()
        assertEquals(181, maxBytes.size)
        assertEquals(maxToast, OrangeProtocol.NotifyMessage.decode(maxBytes))
    }

    @Test
    fun navChineseAndSaturatedVectorFrameMatchesRust468Bytes() {
        val summary = OrangeProtocol.NavMessage.Summary(
            OrangeProtocol.NavSummary(
                maneuver = OrangeProtocol.Maneuver.TURN_RIGHT,
                distToTurnM = 120L,
                remainingM = 3450L,
                remainingMin = 14,
                nearJunction = true,
                mode = OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
                roadName = "复兴中路",
                etaText = "20:25 到达",
            ),
        )
        val sumBytes = summary.encode()
        assertEquals(summary, OrangeProtocol.NavMessage.decode(sumBytes))
        assertEquals(OrangeProtocol.AppPayload.Nav(summary), OrangeProtocol.AppPayload.decode(sumBytes))

        val fullFrame = OrangeProtocol.NavMessage.VectorFrame(
            OrangeProtocol.NavVectorFrame(
                seq = 0xFFFF,
                headingCdeg = -32768,
                speedCms = 0xFFFF,
                route = List(OrangeProtocol.MAX_ROUTE_POINTS) { i -> OrangeProtocol.RoutePoint(i * 10, i * 25) },
                buildings = List(OrangeProtocol.MAX_BUILDINGS) { i ->
                    OrangeProtocol.BuildingFootprint(-500 + i * 50, 100 + i * 40, 120, 90, 300, -18000)
                },
                pois = List(OrangeProtocol.MAX_POIS) {
                    OrangeProtocol.PoiLabel(100, 200, "全家便利店复兴路") // 8 CJK chars = 24 UTF-8 bytes
                },
            ),
        )
        val fullBytes = fullFrame.encode()
        assertEquals(468, fullBytes.size)
        assertTrue(fullBytes.size <= OrangeProtocol.MAX_PAYLOAD_BYTES)
        assertEquals(fullFrame, OrangeProtocol.NavMessage.decode(fullBytes))
    }

    @Test
    fun musicChineseSyllablesAndMaxLineMatchRust302Bytes() {
        val meta = OrangeProtocol.MusicMessage.Meta(
            OrangeProtocol.MusicMeta(
                playing = true,
                volumePct = 72,
                durationMs = 269_000L,
                positionMs = 48_320L,
                title = "晴天",
                artist = "周杰伦",
            ),
        )
        assertEquals(
            OrangeProtocol.AppPayload.Music(meta),
            OrangeProtocol.AppPayload.decode(meta.encode()),
        )

        val lyric = OrangeProtocol.MusicMessage.LyricLine(
            OrangeProtocol.MusicLyricLine(
                lineIndex = 3,
                startMs = 28_500L,
                durMs = 2_100,
                text = "故事的小黄花",
                syllables = List(6) { i ->
                    OrangeProtocol.LyricSyllable(charStart = i, charLen = 1, offsetMs = i * 320, durMs = 300)
                },
            ),
        )
        val lyricBytes = lyric.encode()
        assertEquals(lyric, OrangeProtocol.MusicMessage.decode(lyricBytes))

        val maxLyric = OrangeProtocol.MusicMessage.LyricLine(
            OrangeProtocol.MusicLyricLine(
                lineIndex = 99,
                startMs = 120_000L,
                durMs = 4_000,
                text = "a".repeat(96),
                syllables = List(OrangeProtocol.MAX_LYRIC_SYLLABLES) { i ->
                    OrangeProtocol.LyricSyllable(i, 1, i * 100, 100)
                },
            ),
        )
        val maxBytes = maxLyric.encode()
        assertEquals(302, maxBytes.size)
        assertEquals(maxLyric, OrangeProtocol.MusicMessage.decode(maxBytes))
    }

    @Test
    fun readerChineseOver255BytesAndControlMessagesMatchRustSizes() {
        val meta = OrangeProtocol.ReaderMessage.Meta(
            OrangeProtocol.BookMeta(
                bookId = 42L,
                totalBytes = 512_000L,
                curOffset = 12_288L,
                title = "《三体》",
                chapter = "第一章 科学边界",
            ),
        )
        assertEquals(
            OrangeProtocol.AppPayload.Reader(meta),
            OrangeProtocol.AppPayload.decode(meta.encode()),
        )

        // 66 UTF-8 bytes * 5 = 330 bytes (> 255 bytes -> verifies u16 LE length prefix!)
        val prose = "《三体》：给岁月以文明，而不是给文明以岁月。".repeat(5)
        assertTrue(prose.toByteArray(Charsets.UTF_8).size in 256..360)
        val chunk = OrangeProtocol.ReaderMessage.Chunk(
            OrangeProtocol.BookTextChunk(bookId = 42L, offset = 12_288L, text = prose),
        )
        assertEquals(chunk, OrangeProtocol.ReaderMessage.decode(chunk.encode()))

        val maxChunk = OrangeProtocol.ReaderMessage.Chunk(
            OrangeProtocol.BookTextChunk(bookId = 7L, offset = 0L, text = "X".repeat(360)),
        )
        assertEquals(373, maxChunk.encode().size)

        val progress = OrangeProtocol.ReaderMessage.Progress(
            OrangeProtocol.ReaderProgress(bookId = 42L, offset = 12_618L, progressPermille = 246),
        )
        val progBytes = progress.encode()
        assertEquals(13, progBytes.size)
        assertEquals(OrangeProtocol.AppPayload.Reader(progress), OrangeProtocol.AppPayload.decode(progBytes))

        val req = OrangeProtocol.ReaderMessage.RequestChunk(bookId = 42L, offset = 12_648L)
        val reqBytes = req.encode()
        assertEquals(11, reqBytes.size)
        assertEquals(OrangeProtocol.AppPayload.Reader(req), OrangeProtocol.AppPayload.decode(reqBytes))
    }

    @Test
    fun errorConditionsAndUtf8BoundaryTruncation() {
        // Legacy protobuf envelope starting with 0x08 -> UNSUPPORTED_VERSION
        assertProtoError(OrangeProtocol.ErrorKind.UNSUPPORTED_VERSION) {
            OrangeProtocol.SystemMessage.decode(byteArrayOf(0x08, 0x01, 0x10, 0x01))
        }
        // Invalid tag
        assertProtoError(OrangeProtocol.ErrorKind.INVALID_TAG) {
            OrangeProtocol.SystemMessage.decode(byteArrayOf(0x01, 0x7F))
        }
        // Invalid UTF-8
        assertProtoError(OrangeProtocol.ErrorKind.INVALID_UTF8) {
            OrangeProtocol.WireReader(byteArrayOf(0x02, 0x00, 0xFF.toByte(), 0xFE.toByte())).readStr(8)
        }
        // Overflowing route count (> 24)
        assertProtoError(OrangeProtocol.ErrorKind.BUFFER_TOO_SMALL) {
            OrangeProtocol.NavMessage.decode(
                byteArrayOf(0x01, 0x01, 0x02, 0, 0, 0, 0, 0, 0, 25),
            )
        }
        // UTF-8 safe truncation on Chinese characters (3 bytes each)
        assertEquals("复兴", OrangeProtocol.truncateUtf8("复兴中路", 7))
        assertArrayEquals(byteArrayOf(0x01, 0x01, 0x03), OrangeProtocol.NavMessage.Stop.encode())
    }

    @Test
    fun settingsSyncWireUnitsAndBidirectionalDecodeMatchRust() {
        // Exact Rust brightness percentage conversion parity (`orange-app-settings`)
        assertEquals(0, OrangeProtocol.brightnessWireToPct(0))
        assertEquals(18, OrangeProtocol.brightnessWireToPct(45))
        assertEquals(82, OrangeProtocol.brightnessWireToPct(210))
        assertEquals(100, OrangeProtocol.brightnessWireToPct(255))
        assertEquals(0, OrangeProtocol.brightnessPctToWire(0))
        assertEquals(128, OrangeProtocol.brightnessPctToWire(50))
        assertEquals(255, OrangeProtocol.brightnessPctToWire(100))

        // Full 10-byte SettingsSync wire layout across brightness 0..255, tapSensitivity 0..2, parallax 0..160, debugHud bool
        val vectors = listOf(
            OrangeProtocol.SettingsSync(
                wakeMode = OrangeProtocol.WakeMode.OFF,
                distancePreset = 0,
                brightness = 0,
                parallaxPct = 0,
                lightHome = false,
                tapSensitivity = 0,
                wakeAngleDeg = 12,
                debugHud = false,
            ),
            OrangeProtocol.SettingsSync(
                wakeMode = OrangeProtocol.WakeMode.HEAD_UP,
                distancePreset = 1,
                brightness = 210,
                parallaxPct = 100,
                lightHome = true,
                tapSensitivity = 1,
                wakeAngleDeg = 19,
                debugHud = true,
            ),
            OrangeProtocol.SettingsSync(
                wakeMode = OrangeProtocol.WakeMode.HEAD_DOWN,
                distancePreset = 2,
                brightness = 255,
                parallaxPct = 160,
                lightHome = false,
                tapSensitivity = 2,
                wakeAngleDeg = 32,
                debugHud = true,
            ),
        )

        for (s in vectors) {
            val encoded = OrangeProtocol.SystemMessage.Settings(s).encode()
            assertEquals(10, encoded.size)
            assertEquals(OrangeProtocol.PROTOCOL_VERSION, encoded[0].toInt() and 0xFF)
            assertEquals(OrangeProtocol.TAG_SYS_SETTINGS_SYNC, encoded[1].toInt() and 0xFF)
            assertEquals(s.brightness, encoded[4].toInt() and 0xFF)
            assertEquals(s.parallaxPct, encoded[5].toInt() and 0xFF)
            assertEquals(s.tapSensitivity, encoded[7].toInt() and 0xFF)
            assertEquals(s.wakeAngleDeg, encoded[8].toInt() and 0xFF)
            assertEquals(if (s.debugHud) 1 else 0, encoded[9].toInt() and 0xFF)
            assertEquals(s, OrangeProtocol.decodeSettingsSync(encoded))
            assertEquals(OrangeProtocol.SystemMessage.Settings(s), OrangeProtocol.SystemMessage.decode(encoded))
        }

        // Backward-compatible 9-byte legacy SettingsSync payload (no trailing debugHud byte -> defaults to false)
        val legacy9BytePayload = byteArrayOf(
            0x01, // PROTOCOL_VERSION
            0x03, // TAG_SYS_SETTINGS_SYNC
            0x01, // HEAD_UP
            0x01, // distancePreset = 1
            210.toByte(), // brightness = 210
            100.toByte(), // parallaxPct = 100
            0x01, // lightHome = true
            0x01, // tapSensitivity = MEDIUM
            19, // wakeAngleDeg = 19
        )
        assertEquals(9, legacy9BytePayload.size)
        val legacyExpected = OrangeProtocol.SettingsSync(
            wakeMode = OrangeProtocol.WakeMode.HEAD_UP,
            distancePreset = 1,
            brightness = 210,
            parallaxPct = 100,
            lightHome = true,
            tapSensitivity = 1,
            wakeAngleDeg = 19,
            debugHud = false,
        )
        assertEquals(legacyExpected, OrangeProtocol.decodeSettingsSync(legacy9BytePayload))
        assertEquals(
            OrangeProtocol.SystemMessage.Settings(legacyExpected),
            OrangeProtocol.SystemMessage.decode(legacy9BytePayload),
        )

        // Invalid boolean value in byte 10 -> rejected cleanly (INVALID_TAG / null)
        val badDebugHudPayload = legacy9BytePayload + byteArrayOf(0x02)
        assertProtoError(OrangeProtocol.ErrorKind.INVALID_TAG) {
            OrangeProtocol.SystemMessage.decode(badDebugHudPayload)
        }
        assertNull(OrangeProtocol.decodeSettingsSync(badDebugHudPayload))

        // Bidirectional decode clamps out-of-range hardware bytes safely and rejects non-Settings frames
        val overRangePayload = byteArrayOf(
            0x01,
            0x03,
            0x01, // HeadUp
            0x05, // distance > 2 -> clamp 2
            0xFF.toByte(), // brightness 255
            200.toByte(), // parallax > 160 -> clamp 160
            0x01, // lightHome
            0x09, // tap > 2 -> clamp 2
            50, // angle > 32 -> clamp 32
            0x01, // debugHud = true
        )
        assertEquals(
            OrangeProtocol.SettingsSync(
                wakeMode = OrangeProtocol.WakeMode.HEAD_UP,
                distancePreset = 2,
                brightness = 255,
                parallaxPct = 160,
                lightHome = true,
                tapSensitivity = 2,
                wakeAngleDeg = 32,
                debugHud = true,
            ),
            OrangeProtocol.decodeSettingsSync(overRangePayload),
        )
        assertNull(OrangeProtocol.decodeSettingsSync(OrangeProtocol.SystemMessage.Handoff(OrangeProtocol.HandoffCmd.WAKE_HOME).encode()))
        assertNull(OrangeProtocol.decodeSettingsSync(byteArrayOf(0x08, 0x03, 0, 0, 0, 0, 0, 0, 0)))
    }

    @Test
    fun glassesStatusActiveAppMatchesRustAppId() {
        val expected = listOf(
            0 to "主桌面 (Hub)",
            1 to "3D 导航",
            2 to "阅读",
            3 to "QQ 音乐",
            4 to "系统设置",
        )
        for ((appId, expectedLabel) in expected) {
            val status = OrangeProtocol.GlassesStatus(
                screenOn = true,
                activeApp = appId,
                batLeft = 85,
                batRight = 83,
                worn = true,
                handoffActive = appId in 1..3,
                fpsX10 = 600,
            )
            assertEquals(expectedLabel, status.activeAppLabel)
            val encoded = OrangeProtocol.SystemMessage.Status(status).encode()
            assertEquals(10, encoded.size)
            val decoded = OrangeProtocol.SystemMessage.decode(encoded) as OrangeProtocol.SystemMessage.Status
            assertEquals(status, decoded.status)
            assertEquals(expectedLabel, decoded.status.activeAppLabel)
        }
        assertEquals("应用 #9", OrangeProtocol.GlassesStatus(activeApp = 9).activeAppLabel)
    }

    @Test
    fun musicStyleConfigGoldenVectorsAndRoundTripMatchRust() {
        // Default: CENTERED(0), boldFont=false(0), showControls=true(2), showHeader=true(4) -> flags=0x06
        val defaultCfg = OrangeProtocol.MusicStyleConfig()
        val defaultBytes = OrangeProtocol.encodeMusicStyleConfig(defaultCfg)
        assertEquals(5, defaultBytes.size)
        assertEquals("0102050006", defaultBytes.toHexString())
        assertEquals(defaultCfg, OrangeProtocol.decodeMusicStyleConfig(defaultBytes))
        assertEquals(
            OrangeProtocol.AppPayload.Music(OrangeProtocol.MusicMessage.StyleConfig(defaultCfg)),
            OrangeProtocol.AppPayload.decode(defaultBytes),
        )

        // All combinations of layoutMode & boolean flags
        val cases = listOf(
            OrangeProtocol.MusicStyleConfig(OrangeProtocol.MusicLayoutMode.CENTERED, false, false, false) to "0102050000",
            OrangeProtocol.MusicStyleConfig(OrangeProtocol.MusicLayoutMode.LEFT_ALIGNED, true, true, false) to "0102050103",
            OrangeProtocol.MusicStyleConfig(OrangeProtocol.MusicLayoutMode.MINIMAL_SINGLE_LINE, true, false, true) to "0102050205",
            OrangeProtocol.MusicStyleConfig(OrangeProtocol.MusicLayoutMode.MINIMAL_SINGLE_LINE, true, true, true) to "0102050207",
        )
        for ((cfg, expectedHex) in cases) {
            val encoded = OrangeProtocol.encodeMusicStyleConfig(cfg)
            assertEquals(expectedHex, encoded.toHexString())
            assertEquals(cfg, OrangeProtocol.decodeMusicStyleConfig(encoded))
            assertEquals(OrangeProtocol.MusicMessage.StyleConfig(cfg), OrangeProtocol.MusicMessage.decode(encoded))
        }

        // MusicLayoutMode.fromWire falls back gracefully to CENTERED; wire decode rejects invalid layoutMode
        assertEquals(OrangeProtocol.MusicLayoutMode.CENTERED, OrangeProtocol.MusicLayoutMode.fromWire(99))
        assertNull(OrangeProtocol.decodeMusicStyleConfig(byteArrayOf(0x01, 0x02, 0x05, 0x09, 0x07)))
        assertProtoError(OrangeProtocol.ErrorKind.INVALID_TAG) {
            OrangeProtocol.MusicMessage.decode(byteArrayOf(0x01, 0x02, 0x05, 0x09, 0x07))
        }
        assertNull(OrangeProtocol.decodeMusicStyleConfig(byteArrayOf(0x01, 0x02, 0x03)))
    }

    @Test
    fun notifyToastWithAndWithout16x16IconMatchesRustWireFormat() {
        val icon = ByteArray(OrangeProtocol.NOTIFY_ICON_16X16_BYTES) { idx ->
            if (idx % 2 == 0) 0xAA.toByte() else 0x55.toByte()
        }
        val withIcon = OrangeProtocol.NotifyMessage.Toast(
            OrangeProtocol.NotificationToast(
                id = 0xFFFFFFFFL,
                app = OrangeProtocol.NotifyAppKind.LARK,
                ttlMs = 0xFFFF,
                sender = "A".repeat(40),
                preview = "B".repeat(128),
                icon16x16 = icon,
            ),
        )
        val iconBytes = OrangeProtocol.encodeNotify(withIcon)
        // 181 legacy max + 1 flag byte (0x01) + 32 raw icon bytes = 214 bytes
        assertEquals(214, iconBytes.size)
        assertTrue(iconBytes.size <= OrangeProtocol.MAX_PAYLOAD_BYTES)
        assertEquals(0x01, iconBytes[181].toInt() and 0xFF)
        assertArrayEquals(icon, iconBytes.copyOfRange(182, 214))

        val decodedWithIcon = OrangeProtocol.decodeNotify(iconBytes) as OrangeProtocol.NotifyMessage.Toast
        assertEquals(withIcon, decodedWithIcon)
        assertArrayEquals(icon, decodedWithIcon.toast.icon16x16)

        // Legacy packet with explicit trailing 0x00 flag decodes cleanly with icon16x16 == null
        val noIcon = OrangeProtocol.NotifyMessage.Toast(
            OrangeProtocol.NotificationToast(
                id = 42L,
                app = OrangeProtocol.NotifyAppKind.GENERIC,
                ttlMs = 5000,
                sender = "Bilibili",
                preview = "您关注的 UP 主更新了视频",
                icon16x16 = null,
            ),
        )
        val noIconBytes = OrangeProtocol.encodeNotify(noIcon)
        assertEquals(noIcon, OrangeProtocol.decodeNotify(noIconBytes))
        assertEquals(noIcon, OrangeProtocol.decodeNotify(noIconBytes + byteArrayOf(0x00)))

        // Non-32-byte icon is omitted safely on encode
        val badLenToast = OrangeProtocol.NotifyMessage.Toast(
            noIcon.toast.copy(icon16x16 = ByteArray(16) { 0xFF.toByte() }),
        )
        assertArrayEquals(noIconBytes, OrangeProtocol.encodeNotify(badLenToast))

        // Invalid icon flag byte or truncated icon fails cleanly
        assertProtoError(OrangeProtocol.ErrorKind.INVALID_TAG) {
            OrangeProtocol.decodeNotify(noIconBytes + byteArrayOf(0x02))
        }
        assertProtoError(OrangeProtocol.ErrorKind.UNEXPECTED_EOF) {
            OrangeProtocol.decodeNotify(noIconBytes + byteArrayOf(0x01, 0xAA.toByte(), 0xBB.toByte()))
        }
    }

    private fun assertProtoError(expected: OrangeProtocol.ErrorKind, block: () -> Unit) {
        try {
            block()
            fail("Expected ProtoException($expected)")
        } catch (e: OrangeProtocol.ProtoException) {
            assertEquals(expected, e.kind)
        }
    }
}
