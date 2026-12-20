package com.rayneoorange.os.state

import com.rayneoorange.os.notify.AppIconExtractor
import com.rayneoorange.os.protocol.OrangeProtocol
import com.rayneoorange.os.root.ForegroundAppInfo
import com.rayneoorange.os.root.RootPowerController
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class NotificationWhitelistPolicyTest {

    @Test
    fun defaultsIncludeAllEightPopularChineseDailyDriverApps() {
        val labels = NotificationWhitelistPolicy.DEFAULT_ENTRIES.map { it.label }
        assertEquals(
            listOf("微信", "飞书", "QQ", "钉钉", "日历", "短信", "支付宝", "美团"),
            labels,
        )
    }

    @Test
    fun filteringMatchesPrimaryAndAliasPackagesAndBlocksOngoingOrDisabledApps() {
        val defaults = NotificationWhitelistPolicy.DEFAULT_ENTRIES

        // Enabled by default: WeChat, Lark (+ global Lark alias), Calendar (+ Xiaomi alias), SMS (+ Google Messages alias)
        val wechat = NotificationWhitelistPolicy.shouldForwardNotification(defaults, "com.tencent.mm", ongoing = false)
        assertNotNull(wechat)
        assertEquals(OrangeProtocol.NotifyAppKind.WECHAT, wechat!!.kind)

        val larkAlias = NotificationWhitelistPolicy.shouldForwardNotification(defaults, "com.larksuite.suite", ongoing = false)
        assertNotNull(larkAlias)
        assertEquals("飞书", larkAlias!!.label)

        val smsAlias = NotificationWhitelistPolicy.shouldForwardNotification(defaults, "com.google.android.apps.messaging", ongoing = false)
        assertNotNull(smsAlias)
        assertEquals(OrangeProtocol.NotifyAppKind.SMS, smsAlias!!.kind)

        val calAlias = NotificationWhitelistPolicy.shouldForwardNotification(defaults, "com.xiaomi.calendar", ongoing = false)
        assertNotNull(calAlias)
        assertEquals(OrangeProtocol.NotifyAppKind.CALENDAR, calAlias!!.kind)

        // Ongoing notifications are NEVER forwarded as 0x15 toasts
        assertNull(NotificationWhitelistPolicy.shouldForwardNotification(defaults, "com.tencent.mm", ongoing = true))

        // Disabled by default: QQ, DingTalk, Alipay, Meituan, unknown apps
        assertNull(NotificationWhitelistPolicy.shouldForwardNotification(defaults, "com.tencent.mobileqq", ongoing = false))
        assertNull(NotificationWhitelistPolicy.shouldForwardNotification(defaults, "com.alibaba.android.rimet", ongoing = false))
        assertNull(NotificationWhitelistPolicy.shouldForwardNotification(defaults, "com.eg.android.AlipayGphone", ongoing = false))
        assertNull(NotificationWhitelistPolicy.shouldForwardNotification(defaults, "com.sankuai.meituan", ongoing = false))
        assertNull(NotificationWhitelistPolicy.shouldForwardNotification(defaults, "com.sankuai.meituan.takeoutnew", ongoing = false))
        assertNull(NotificationWhitelistPolicy.shouldForwardNotification(defaults, "com.example.spam", ongoing = false))
    }

    @Test
    fun persistenceRoundTripPreservesToggledAppsAcrossReloads() {
        val backingStore = LinkedHashMap<String, Boolean>()
        var current = NotificationWhitelistPolicy.load { key, def -> backingStore[key] ?: def }

        // Enable Alipay & Meituan, disable WeChat
        current = NotificationWhitelistPolicy.toggle(current, "com.eg.android.AlipayGphone", true) { k, v ->
            backingStore[k] = v
        }
        current = NotificationWhitelistPolicy.toggle(current, "com.sankuai.meituan", true) { k, v ->
            backingStore[k] = v
        }
        current = NotificationWhitelistPolicy.toggle(current, "com.tencent.mm", false) { k, v ->
            backingStore[k] = v
        }

        // Reload cleanly from persisted keys
        val reloaded = NotificationWhitelistPolicy.load { key, def -> backingStore[key] ?: def }
        assertEquals(current, reloaded)

        assertNull(NotificationWhitelistPolicy.shouldForwardNotification(reloaded, "com.tencent.mm", ongoing = false))
        assertEquals("支付宝", NotificationWhitelistPolicy.shouldForwardNotification(reloaded, "com.eg.android.AlipayGphone", ongoing = false)?.label)
        assertEquals("美团", NotificationWhitelistPolicy.shouldForwardNotification(reloaded, "com.sankuai.meituan", ongoing = false)?.label)
        assertEquals("美团", NotificationWhitelistPolicy.shouldForwardNotification(reloaded, "com.sankuai.meituan.takeoutnew", ongoing = false)?.label)
    }

    @Test
    fun arbitraryInstalledPackagesCanBeToggledSortedAndClassified() {
        var allowed = NotificationWhitelistPolicy.defaultAllowedPackages()
        assertTrue("com.tencent.mm" in allowed)
        assertTrue("com.larksuite.suite" in allowed)
        assertTrue("com.xiaomi.calendar" in allowed)
        assertTrue("com.miui.mms" in allowed)
        assertFalse("tv.danmaku.bili" in allowed)

        // Enable arbitrary app (Bilibili) & disable WeChat
        allowed = NotificationWhitelistPolicy.toggleAllowedPackage(allowed, "tv.danmaku.bili", true)
        allowed = NotificationWhitelistPolicy.toggleAllowedPackage(allowed, "com.tencent.mm", false)
        assertTrue(NotificationWhitelistPolicy.shouldForwardPackage(allowed, "tv.danmaku.bili", ongoing = false))
        assertFalse(NotificationWhitelistPolicy.shouldForwardPackage(allowed, "tv.danmaku.bili", ongoing = true))
        assertFalse(NotificationWhitelistPolicy.shouldForwardPackage(allowed, "com.tencent.mm", ongoing = false))

        // Kind resolution covers built-in, music, navigation, phone, and generic apps
        assertEquals(OrangeProtocol.NotifyAppKind.WECHAT, NotificationWhitelistPolicy.resolveNotifyAppKind("com.tencent.mm"))
        assertEquals(OrangeProtocol.NotifyAppKind.MUSIC, NotificationWhitelistPolicy.resolveNotifyAppKind("com.tencent.qqmusic"))
        assertEquals(OrangeProtocol.NotifyAppKind.NAVIGATION, NotificationWhitelistPolicy.resolveNotifyAppKind("com.autonavi.minimap"))
        assertEquals(OrangeProtocol.NotifyAppKind.PHONE_CALL, NotificationWhitelistPolicy.resolveNotifyAppKind("com.android.incallui"))
        assertEquals(OrangeProtocol.NotifyAppKind.GENERIC, NotificationWhitelistPolicy.resolveNotifyAppKind("tv.danmaku.bili"))

        // Sorting: enabled first -> popular daily apps -> alphabetical label
        val unsorted = listOf(
            InstalledNotifyApp("com.example.zeta", "Zeta", enabled = false, kind = OrangeProtocol.NotifyAppKind.GENERIC),
            InstalledNotifyApp("com.example.alpha", "Alpha", enabled = false, kind = OrangeProtocol.NotifyAppKind.GENERIC),
            InstalledNotifyApp("tv.danmaku.bili", "哔哩哔哩", enabled = false, kind = OrangeProtocol.NotifyAppKind.GENERIC),
            InstalledNotifyApp("com.tencent.mm", "微信", enabled = false, kind = OrangeProtocol.NotifyAppKind.WECHAT),
            InstalledNotifyApp("com.example.enabled", "EnabledApp", enabled = true, kind = OrangeProtocol.NotifyAppKind.GENERIC),
        )
        val sorted = NotificationWhitelistPolicy.sortInstalledNotifyApps(unsorted)
        assertEquals(
            listOf("com.example.enabled", "com.tencent.mm", "tv.danmaku.bili", "com.example.alpha", "com.example.zeta"),
            sorted.map { it.packageName },
        )
    }

    @Test
    fun appIconExtractorConvertsSmallIconAndOpaqueColorIconsTo16x16MsbFirst() {
        // 1. Monochrome smallIcon: white plus sign centered in a 32x32 transparent canvas
        val plusPixels = IntArray(32 * 32) { 0x00000000 }
        for (y in 8 until 24) {
            for (x in 14 until 18) plusPixels[y * 32 + x] = 0xFFFFFFFF.toInt()
        }
        for (y in 14 until 18) {
            for (x in 8 until 24) plusPixels[y * 32 + x] = 0xFFFFFFFF.toInt()
        }
        val plusBits = AppIconExtractor.bitmapPixelsTo16x16Mono(plusPixels, 32, 32, useAlphaMask = true)
        assertNotNull(plusBits)
        assertEquals(32, plusBits!!.size)
        // Center pixel (8, 8) must be ON; corner pixel (0, 0) must be OFF (MSB-first row-major)
        assertTrue(isBitOn(plusBits, 8, 8))
        assertFalse(isBitOn(plusBits, 0, 0))
        assertFalse(isBitOn(plusBits, 15, 15))

        // 2. Opaque colored app icon (WeChat green background + white centered emblem) -> never solid square!
        val wechatColor = 0xFF07C160.toInt()
        val white = 0xFFFFFFFF.toInt()
        val wechatPixels = IntArray(32 * 32) { wechatColor }
        for (y in 10 until 22) {
            for (x in 10 until 22) {
                wechatPixels[y * 32 + x] = white
            }
        }
        // Carve inner eye hole so it's not a solid filled box
        wechatPixels[15 * 32 + 15] = wechatColor
        wechatPixels[15 * 32 + 16] = wechatColor
        wechatPixels[16 * 32 + 15] = wechatColor
        wechatPixels[16 * 32 + 16] = wechatColor
        val wechatBits = AppIconExtractor.bitmapPixelsTo16x16Mono(wechatPixels, 32, 32, useAlphaMask = false)
        assertNotNull(wechatBits)
        assertEquals(32, wechatBits!!.size)
        val wechatOnCount = countOnBits(wechatBits)
        assertTrue("Expected emblem bits in 16..240, got $wechatOnCount", wechatOnCount in 16..240)

        // 3. Opaque bright icon with dark emblem (Meituan yellow background + dark logo)
        val meituanYellow = 0xFFFFD100.toInt()
        val darkLogo = 0xFF222222.toInt()
        val meituanPixels = IntArray(32 * 32) { meituanYellow }
        for (y in 10 until 22) {
            for (x in 14 until 18) meituanPixels[y * 32 + x] = darkLogo
        }
        val meituanBits = AppIconExtractor.bitmapPixelsTo16x16Mono(meituanPixels, 32, 32, useAlphaMask = false)
        assertNotNull(meituanBits)
        assertTrue(isBitOn(meituanBits!!, 8, 8))
        assertFalse(isBitOn(meituanBits, 0, 0))

        // 4. Empty transparent canvas and flat solid-color square return null (fallback to vector icon)
        assertNull(AppIconExtractor.bitmapPixelsTo16x16Mono(IntArray(32 * 32) { 0 }, 32, 32, useAlphaMask = true))
        assertNull(AppIconExtractor.bitmapPixelsTo16x16Mono(IntArray(32 * 32) { 0xFF1677FF.toInt() }, 32, 32, useAlphaMask = false))
    }

    @Test
    fun rootPowerControllerParsesHyperOsForegroundAndLegadoReadingPageAccurately() {
        // topResumedActivity must win over earlier background mResumedActivity and expand shorthand '.activity'
        val hyperOsDump = """
            mResumedActivity: ActivityRecord{111 u0 com.miui.home/.launcher.Launcher t1}
            topResumedActivity=ActivityRecord{222 u0 io.legato.kazusa/io.legado.app.ui.main.MainActivity t45}
        """.trimIndent()
        assertEquals(
            ForegroundAppInfo("io.legato.kazusa", "io.legado.app.ui.main.MainActivity"),
            RootPowerController.parseForegroundFromDumpsys(hyperOsDump),
        )

        val windowDump = """
            mCurrentFocus=Window{aaa u0 StatusBar}
            mFocusedApp=ActivityRecord{bbb u0 com.tencent.qqmusic/.activity.AppStarterActivity t77}
        """.trimIndent()
        assertEquals(
            ForegroundAppInfo("com.tencent.qqmusic", "com.tencent.qqmusic.activity.AppStarterActivity"),
            RootPowerController.parseForegroundFromDumpsys(windowDump),
        )

        // Classic Legado dedicated reader activity vs MD3 MainActivity
        assertTrue(RootPowerController.isLegadoReaderActivityName("io.legado.app.ui.book.read.ReadBookActivity"))
        assertFalse(RootPowerController.isLegadoReaderActivityName("io.legado.app.ui.main.MainActivity"))

        // ArtSeek MainActivity dump: active reading route vs bookshelf tab
        val activeReadDump = JSONObject(
            """{"ok":true,"data":[{"className":"io.legado.app.ui.main.MainActivity","fields":{"activeReadBookRoute":{"bookUrl":"https://x"},"hasActiveReadBookRoute":true}}]}""",
        )
        assertEquals(true, RootPowerController.parseLegadoReadingStateFromDump(activeReadDump))

        val bookshelfDump = JSONObject(
            """{"ok":true,"data":[{"className":"io.legado.app.ui.main.MainActivity","fields":{"activeReadBookRoute":null,"hasActiveReadBookRoute":false}}]}""",
        )
        assertEquals(false, RootPowerController.parseLegadoReadingStateFromDump(bookshelfDump))

        // Tree check: reader_content passes, bookshelf tabs rejected
        val readerTree = JSONObject(
            """{"ok":true,"data":{"roots":[{"tree":{"className":"DecorView","effectiveVisible":true,"children":[{"className":"AndroidComposeView","resName":"reader_content","effectiveVisible":true}]}}]}}""",
        )
        assertTrue(RootPowerController.parseLegadoReadingStateFromTree(readerTree))

        val bookshelfTree = JSONObject(
            """{"ok":true,"data":{"roots":[{"tree":{"className":"DecorView","effectiveVisible":true,"children":[{"text":"书架","effectiveVisible":true},{"text":"发现","effectiveVisible":true},{"text":"我的","effectiveVisible":true}]}}]}}""",
        )
        assertFalse(RootPowerController.parseLegadoReadingStateFromTree(bookshelfTree))
    }

    private fun isBitOn(bits: ByteArray, x: Int, y: Int): Boolean {
        val b = bits[y * 2 + (x ushr 3)].toInt() and 0xFF
        return ((b ushr (7 - (x and 7))) and 1) != 0
    }

    private fun countOnBits(bits: ByteArray): Int =
        bits.sumOf { Integer.bitCount(it.toInt() and 0xFF) }
}
