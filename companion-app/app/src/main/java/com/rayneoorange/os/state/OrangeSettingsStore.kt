package com.rayneoorange.os.state

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import com.rayneoorange.os.protocol.OrangeProtocol
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

data class NotifyWhitelistEntry(
    val packageName: String,
    val label: String,
    val kind: OrangeProtocol.NotifyAppKind,
    val enabled: Boolean,
    val aliasPackages: Set<String> = emptySet(),
) {
    fun matchesPackage(pkg: String): Boolean =
        pkg == packageName || pkg in aliasPackages
}

data class InstalledNotifyApp(
    val packageName: String,
    val label: String,
    val enabled: Boolean,
    val kind: OrangeProtocol.NotifyAppKind,
)

/**
 * Pure filtering & persistence helper for the `0x15` Notification Whitelist covering
 * popular Chinese daily-driver apps (`微信`, `飞书`, `QQ`, `钉钉`, `日历`, `短信`, `支付宝`, `美团`)
 * plus arbitrary installed phone apps via [notifyAllowedPackages].
 */
object NotificationWhitelistPolicy {
    const val KEY_PREFIX: String = "wl_"

    private val MUSIC_PACKAGES: Set<String> = setOf(
        "com.tencent.qqmusic",
        "com.netease.cloudmusic",
        "com.kugou.android",
        "cn.kuwo.player",
        "com.miui.player",
        "com.apple.android.music",
        "com.spotify.music",
        "com.luna.music",
    )

    private val NAV_PACKAGES: Set<String> = setOf(
        "com.autonavi.minimap",
        "com.baidu.BaiduMap",
        "com.tencent.map",
        "com.google.android.apps.maps",
    )

    private val PHONE_CALL_PACKAGES: Set<String> = setOf(
        "com.android.incallui",
        "com.android.dialer",
        "com.google.android.dialer",
        "com.android.server.telecom",
        "com.miui.voip",
        "com.android.contacts",
    )

    val SYSTEM_NOTIFY_FALLBACK_PACKAGES: Set<String> = setOf(
        "com.android.mms",
        "com.miui.mms",
        "com.google.android.apps.messaging",
        "com.samsung.android.messaging",
        "com.android.calendar",
        "com.xiaomi.calendar",
        "com.google.android.calendar",
        "com.coloros.calendar",
        "com.huawei.calendar",
        "com.samsung.android.calendar",
        "com.android.incallui",
        "com.android.dialer",
        "com.google.android.dialer",
        "com.android.deskclock",
        "com.google.android.deskclock",
    )

    private val POPULAR_DAILY_PACKAGES: List<String> = listOf(
        "com.tencent.mm",
        "com.ss.android.lark",
        "com.larksuite.suite",
        "com.tencent.mobileqq",
        "com.tencent.tim",
        "com.alibaba.android.rimet",
        "com.tencent.wework",
        "com.android.mms",
        "com.miui.mms",
        "com.google.android.apps.messaging",
        "com.samsung.android.messaging",
        "com.android.calendar",
        "com.xiaomi.calendar",
        "com.google.android.calendar",
        "com.eg.android.AlipayGphone",
        "com.sankuai.meituan",
        "com.sankuai.meituan.takeoutnew",
        "me.ele",
        "com.taobao.taobao",
        "com.jingdong.app.mall",
        "com.xunmeng.pinduoduo",
        "com.xingin.xhs",
        "tv.danmaku.bili",
        "com.ss.android.ugc.aweme",
        "com.sina.weibo",
        "com.zhihu.android",
        "com.autonavi.minimap",
        "com.baidu.BaiduMap",
        "com.sdu.didi.psnger",
        "com.tencent.qqmusic",
        "com.netease.cloudmusic",
        "org.telegram.messenger",
        "com.discord",
        "com.Slack",
        "com.google.android.gm",
        "com.microsoft.office.outlook",
        "com.tencent.androidqqmail",
    )

    private val POPULAR_RANK_MAP: Map<String, Int> =
        POPULAR_DAILY_PACKAGES.withIndex().associate { (idx, pkg) -> pkg to idx }

    val DEFAULT_ENTRIES: List<NotifyWhitelistEntry> = listOf(
        NotifyWhitelistEntry(
            packageName = "com.tencent.mm",
            label = "微信",
            kind = OrangeProtocol.NotifyAppKind.WECHAT,
            enabled = true,
        ),
        NotifyWhitelistEntry(
            packageName = "com.ss.android.lark",
            label = "飞书",
            kind = OrangeProtocol.NotifyAppKind.LARK,
            enabled = true,
            aliasPackages = setOf("com.larksuite.suite"),
        ),
        NotifyWhitelistEntry(
            packageName = "com.tencent.mobileqq",
            label = "QQ",
            kind = OrangeProtocol.NotifyAppKind.GENERIC,
            enabled = false,
            aliasPackages = setOf("com.tencent.tim"),
        ),
        NotifyWhitelistEntry(
            packageName = "com.alibaba.android.rimet",
            label = "钉钉",
            kind = OrangeProtocol.NotifyAppKind.LARK,
            enabled = false,
        ),
        NotifyWhitelistEntry(
            packageName = "com.android.calendar",
            label = "日历",
            kind = OrangeProtocol.NotifyAppKind.CALENDAR,
            enabled = true,
            aliasPackages = setOf(
                "com.google.android.calendar",
                "com.xiaomi.calendar",
                "com.coloros.calendar",
                "com.huawei.calendar",
                "com.samsung.android.calendar",
            ),
        ),
        NotifyWhitelistEntry(
            packageName = "com.android.mms",
            label = "短信",
            kind = OrangeProtocol.NotifyAppKind.SMS,
            enabled = true,
            aliasPackages = setOf(
                "com.google.android.apps.messaging",
                "com.samsung.android.messaging",
                "com.miui.mms",
            ),
        ),
        NotifyWhitelistEntry(
            packageName = "com.eg.android.AlipayGphone",
            label = "支付宝",
            kind = OrangeProtocol.NotifyAppKind.GENERIC,
            enabled = false,
        ),
        NotifyWhitelistEntry(
            packageName = "com.sankuai.meituan",
            label = "美团",
            kind = OrangeProtocol.NotifyAppKind.GENERIC,
            enabled = false,
            aliasPackages = setOf("com.sankuai.meituan.takeoutnew"),
        ),
    )

    fun prefKey(packageName: String): String = "$KEY_PREFIX$packageName"

    fun load(
        defaults: List<NotifyWhitelistEntry> = DEFAULT_ENTRIES,
        readBool: (key: String, defaultValue: Boolean) -> Boolean,
    ): List<NotifyWhitelistEntry> = defaults.map { entry ->
        entry.copy(enabled = readBool(prefKey(entry.packageName), entry.enabled))
    }

    fun toggle(
        current: List<NotifyWhitelistEntry>,
        packageName: String,
        enabled: Boolean,
        writeBool: (key: String, value: Boolean) -> Unit,
    ): List<NotifyWhitelistEntry> = current.map { entry ->
        if (entry.matchesPackage(packageName)) {
            writeBool(prefKey(entry.packageName), enabled)
            entry.copy(enabled = enabled)
        } else {
            entry
        }
    }

    fun findEnabledMatch(
        whitelist: List<NotifyWhitelistEntry>,
        packageName: String,
    ): NotifyWhitelistEntry? = whitelist.firstOrNull { it.enabled && it.matchesPackage(packageName) }

    fun defaultAllowedPackages(
        defaults: List<NotifyWhitelistEntry> = DEFAULT_ENTRIES,
    ): Set<String> = buildSet {
        for (entry in defaults) {
            if (entry.enabled) {
                add(entry.packageName)
                addAll(entry.aliasPackages)
            }
        }
    }

    fun allowedPackagesFromWhitelist(whitelist: List<NotifyWhitelistEntry>): Set<String> = buildSet {
        for (entry in whitelist) {
            if (entry.enabled) {
                add(entry.packageName)
                addAll(entry.aliasPackages)
            }
        }
    }

    fun toggleAllowedPackage(
        current: Set<String>,
        packageName: String,
        enabled: Boolean,
    ): Set<String> {
        val pkg = packageName.trim()
        if (pkg.isEmpty()) return current
        val next = LinkedHashSet(current)
        if (enabled) next.add(pkg) else next.remove(pkg)
        return next
    }

    fun resolveNotifyAppKind(packageName: String): OrangeProtocol.NotifyAppKind {
        DEFAULT_ENTRIES.firstOrNull { it.matchesPackage(packageName) }?.let { return it.kind }
        return when {
            packageName in MUSIC_PACKAGES -> OrangeProtocol.NotifyAppKind.MUSIC
            packageName in NAV_PACKAGES -> OrangeProtocol.NotifyAppKind.NAVIGATION
            packageName in PHONE_CALL_PACKAGES -> OrangeProtocol.NotifyAppKind.PHONE_CALL
            packageName == "com.tencent.wework" -> OrangeProtocol.NotifyAppKind.WECHAT
            packageName.contains("mms", ignoreCase = true) ||
                packageName.contains("messaging", ignoreCase = true) ||
                packageName.contains("sms", ignoreCase = true) -> OrangeProtocol.NotifyAppKind.SMS
            packageName.contains("calendar", ignoreCase = true) -> OrangeProtocol.NotifyAppKind.CALENDAR
            packageName.contains("dialer", ignoreCase = true) ||
                packageName.contains("incall", ignoreCase = true) -> OrangeProtocol.NotifyAppKind.PHONE_CALL
            else -> OrangeProtocol.NotifyAppKind.GENERIC
        }
    }

    fun popularAppRank(packageName: String): Int =
        POPULAR_RANK_MAP[packageName] ?: Int.MAX_VALUE

    fun sortInstalledNotifyApps(apps: List<InstalledNotifyApp>): List<InstalledNotifyApp> =
        apps.sortedWith(
            compareByDescending<InstalledNotifyApp> { it.enabled }
                .thenBy { popularAppRank(it.packageName) }
                .thenBy(String.CASE_INSENSITIVE_ORDER) { it.label }
                .thenBy { it.packageName },
        )

    fun shouldForwardNotification(
        whitelist: List<NotifyWhitelistEntry>,
        packageName: String,
        ongoing: Boolean,
    ): NotifyWhitelistEntry? {
        if (ongoing) return null
        return findEnabledMatch(whitelist, packageName)
    }

    fun shouldForwardPackage(
        allowedPackages: Set<String>,
        packageName: String,
        ongoing: Boolean,
    ): Boolean {
        if (ongoing) return false
        return packageName in allowedPackages
    }
}

data class AppPreferences(
    val settingsSync: OrangeProtocol.SettingsSync = OrangeProtocol.SettingsSync(),
    val musicStyle: OrangeProtocol.MusicStyleConfig = OrangeProtocol.MusicStyleConfig(),
    val earTouchEnabled: Boolean = true,
    val earTouchRssiThresholdDbm: Int = -54,
    val earTouchAutoSleepPhone: Boolean = true,
    val strictForegroundHandoff: Boolean = true,
    val floatingBallEnabled: Boolean = true,
    val artSeekAmapHookEnabled: Boolean = true,
    val artSeekMusicHookEnabled: Boolean = true,
    val navDisplayMode: OrangeProtocol.NavDisplayMode = OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
    val notifyWhitelist: List<NotifyWhitelistEntry> = DEFAULT_WHITELIST,
    val notifyAllowedPackages: Set<String> = DEFAULT_ALLOWED_PACKAGES,
    val oobeCompleted: Boolean = false,
    val otaMirrorPrefix: String = "",
) {
    /** Convenience mirror of [settingsSync.debugHud] (persisted under key `"debug_hud"`). */
    val debugHud: Boolean
        get() = settingsSync.debugHud

    companion object {
        val DEFAULT_WHITELIST: List<NotifyWhitelistEntry> = NotificationWhitelistPolicy.DEFAULT_ENTRIES
        val DEFAULT_ALLOWED_PACKAGES: Set<String> = NotificationWhitelistPolicy.defaultAllowedPackages()
    }
}

class OrangeSettingsStore(context: Context) {
    companion object {
        const val PREFS_NAME = "orange_os_settings"
        private const val KEY_SCHEMA_VER = "settings_schema_ver"
        private const val CURRENT_SCHEMA_VER = 2
        private const val KEY_NOTIFY_ALLOWED_PKGS = "notify_allowed_pkgs"
        private const val KEY_STRICT_FOREGROUND_HANDOFF = "strict_foreground_handoff"
        private const val KEY_FLOATING_BALL_ENABLED = "floating_ball_enabled"
        private const val KEY_MUSIC_STYLE_LAYOUT = "music_style_layout"
        private const val KEY_MUSIC_STYLE_BOLD = "music_style_bold"
        private const val KEY_MUSIC_STYLE_CONTROLS = "music_style_controls"
        private const val KEY_MUSIC_STYLE_HEADER = "music_style_header"
        private const val KEY_OOBE_COMPLETED = "oobe_completed"
        private const val KEY_OTA_MIRROR_PREFIX = "ota_mirror_prefix"

        fun readPersistedWhitelist(context: Context): List<NotifyWhitelistEntry> {
            val sp = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            return NotificationWhitelistPolicy.load { key, def -> sp.getBoolean(key, def) }
        }

        fun readPersistedAllowedPackages(context: Context): Set<String> {
            val sp = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            if (sp.contains(KEY_NOTIFY_ALLOWED_PKGS)) {
                return HashSet(sp.getStringSet(KEY_NOTIFY_ALLOWED_PKGS, emptySet()).orEmpty())
            }
            val legacy = NotificationWhitelistPolicy.load { key, def -> sp.getBoolean(key, def) }
            return NotificationWhitelistPolicy.allowedPackagesFromWhitelist(legacy)
        }

        fun isPackagePersistedNotifyEnabled(context: Context, packageName: String): Boolean =
            packageName in readPersistedAllowedPackages(context)
    }

    private val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    private val _state = MutableStateFlow(load())
    val state: StateFlow<AppPreferences> = _state.asStateFlow()

    private fun load(): AppPreferences {
        val wakeMode = runCatching {
            OrangeProtocol.WakeMode.fromWire(prefs.getInt("wake_mode", OrangeProtocol.WakeMode.HEAD_UP.wireValue))
        }.getOrDefault(OrangeProtocol.WakeMode.HEAD_UP)

        val schemaVer = prefs.getInt(KEY_SCHEMA_VER, 1)
        val rawBrightness: Int
        val rawParallax: Int
        val rawTapSens: Int
        if (schemaVer < CURRENT_SCHEMA_VER) {
            // Migrate v1 values (brightness 0..100%, parallax default 45, tapSensitivity 1..5) to exact Rust wire units
            rawBrightness = if (prefs.contains("brightness")) {
                val old = prefs.getInt("brightness", 82)
                if (old in 0..100) OrangeProtocol.brightnessPctToWire(old) else old
            } else {
                OrangeProtocol.DEFAULT_BRIGHTNESS_WIRE
            }
            rawParallax = if (prefs.contains("parallax_pct")) {
                val old = prefs.getInt("parallax_pct", OrangeProtocol.DEFAULT_PARALLAX_PCT)
                if (old == 45) OrangeProtocol.DEFAULT_PARALLAX_PCT else old
            } else {
                OrangeProtocol.DEFAULT_PARALLAX_PCT
            }
            rawTapSens = if (prefs.contains("tap_sensitivity")) {
                when (prefs.getInt("tap_sensitivity", 3)) {
                    in Int.MIN_VALUE..2 -> OrangeProtocol.TAP_SENSITIVITY_LOW
                    3 -> OrangeProtocol.TAP_SENSITIVITY_MEDIUM
                    else -> OrangeProtocol.TAP_SENSITIVITY_HIGH
                }
            } else {
                OrangeProtocol.TAP_SENSITIVITY_MEDIUM
            }
        } else {
            rawBrightness = prefs.getInt("brightness", OrangeProtocol.DEFAULT_BRIGHTNESS_WIRE)
            rawParallax = prefs.getInt("parallax_pct", OrangeProtocol.DEFAULT_PARALLAX_PCT)
            rawTapSens = prefs.getInt("tap_sensitivity", OrangeProtocol.TAP_SENSITIVITY_MEDIUM)
        }

        val settings = OrangeProtocol.SettingsSync(
            wakeMode = wakeMode,
            distancePreset = prefs.getInt("distance_preset", 1).coerceIn(0, 2),
            brightness = rawBrightness.coerceIn(0, OrangeProtocol.MAX_BRIGHTNESS_WIRE),
            parallaxPct = rawParallax.coerceIn(0, OrangeProtocol.MAX_PARALLAX_PCT),
            lightHome = prefs.getBoolean("light_home", true),
            tapSensitivity = rawTapSens.coerceIn(
                OrangeProtocol.TAP_SENSITIVITY_LOW,
                OrangeProtocol.TAP_SENSITIVITY_HIGH,
            ),
            wakeAngleDeg = prefs.getInt("wake_angle_deg", OrangeProtocol.DEFAULT_WAKE_ANGLE_DEG)
                .coerceIn(OrangeProtocol.MIN_WAKE_ANGLE_DEG, OrangeProtocol.MAX_WAKE_ANGLE_DEG),
            debugHud = prefs.getBoolean("debug_hud", false),
        )

        if (schemaVer < CURRENT_SCHEMA_VER) {
            persistSettingsSync(settings)
        }

        val musicStyle = OrangeProtocol.MusicStyleConfig(
            layoutMode = OrangeProtocol.MusicLayoutMode.fromWire(
                prefs.getInt(KEY_MUSIC_STYLE_LAYOUT, OrangeProtocol.MusicLayoutMode.CENTERED.wireValue),
            ),
            boldFont = prefs.getBoolean(KEY_MUSIC_STYLE_BOLD, false),
            showControls = prefs.getBoolean(KEY_MUSIC_STYLE_CONTROLS, true),
            showHeader = prefs.getBoolean(KEY_MUSIC_STYLE_HEADER, true),
        )

        val navMode = runCatching {
            OrangeProtocol.NavDisplayMode.fromWire(prefs.getInt("nav_mode", 0))
        }.getOrDefault(OrangeProtocol.NavDisplayMode.IMMERSIVE_3D)

        val legacyWhitelist = NotificationWhitelistPolicy.load { key, def ->
            prefs.getBoolean(key, def)
        }

        val allowedPackages: Set<String>
        val syncedWhitelist: List<NotifyWhitelistEntry>
        if (prefs.contains(KEY_NOTIFY_ALLOWED_PKGS)) {
            allowedPackages = HashSet(prefs.getStringSet(KEY_NOTIFY_ALLOWED_PKGS, emptySet()).orEmpty())
            syncedWhitelist = legacyWhitelist.map { entry ->
                val isAnyEnabled = entry.packageName in allowedPackages ||
                    entry.aliasPackages.any { it in allowedPackages }
                entry.copy(enabled = isAnyEnabled)
            }
        } else {
            allowedPackages = NotificationWhitelistPolicy.allowedPackagesFromWhitelist(legacyWhitelist)
            prefs.edit().putStringSet(KEY_NOTIFY_ALLOWED_PKGS, HashSet(allowedPackages)).apply()
            syncedWhitelist = legacyWhitelist
        }

        return AppPreferences(
            settingsSync = settings,
            musicStyle = musicStyle,
            earTouchEnabled = prefs.getBoolean("ear_touch_enabled", true),
            earTouchRssiThresholdDbm = prefs.getInt("ear_touch_rssi", -54).coerceIn(-85, -35),
            earTouchAutoSleepPhone = prefs.getBoolean("ear_touch_sleep", true),
            strictForegroundHandoff = prefs.getBoolean(KEY_STRICT_FOREGROUND_HANDOFF, true),
            floatingBallEnabled = prefs.getBoolean(KEY_FLOATING_BALL_ENABLED, true),
            artSeekAmapHookEnabled = prefs.getBoolean("artseek_amap", true),
            artSeekMusicHookEnabled = prefs.getBoolean("artseek_music", true),
            navDisplayMode = navMode,
            notifyWhitelist = syncedWhitelist,
            notifyAllowedPackages = allowedPackages,
            oobeCompleted = prefs.getBoolean(KEY_OOBE_COMPLETED, false),
            otaMirrorPrefix = prefs.getString(KEY_OTA_MIRROR_PREFIX, "") ?: "",
        )
    }

    fun setOobeCompleted(completed: Boolean) {
        _state.value = _state.value.copy(oobeCompleted = completed)
        prefs.edit().putBoolean(KEY_OOBE_COMPLETED, completed).apply()
    }

    fun setOtaMirrorPrefix(prefix: String) {
        val cleaned = prefix.trim()
        _state.value = _state.value.copy(otaMirrorPrefix = cleaned)
        prefs.edit().putString(KEY_OTA_MIRROR_PREFIX, cleaned).apply()
    }

    fun updateSettingsSync(transform: (OrangeProtocol.SettingsSync) -> OrangeProtocol.SettingsSync): OrangeProtocol.SettingsSync {
        val raw = transform(_state.value.settingsSync)
        val updated = normalize(raw)
        _state.value = _state.value.copy(settingsSync = updated)
        persistSettingsSync(updated)
        return updated
    }

    fun updateMusicStyle(
        transform: (OrangeProtocol.MusicStyleConfig) -> OrangeProtocol.MusicStyleConfig,
    ): OrangeProtocol.MusicStyleConfig {
        val updated = transform(_state.value.musicStyle)
        _state.value = _state.value.copy(musicStyle = updated)
        persistMusicStyle(updated)
        return updated
    }

    fun updateMusicStyle(config: OrangeProtocol.MusicStyleConfig): OrangeProtocol.MusicStyleConfig =
        updateMusicStyle { config }

    private fun persistMusicStyle(config: OrangeProtocol.MusicStyleConfig) {
        prefs.edit()
            .putInt(KEY_MUSIC_STYLE_LAYOUT, config.layoutMode.wireValue)
            .putBoolean(KEY_MUSIC_STYLE_BOLD, config.boldFont)
            .putBoolean(KEY_MUSIC_STYLE_CONTROLS, config.showControls)
            .putBoolean(KEY_MUSIC_STYLE_HEADER, config.showHeader)
            .apply()
    }

    /**
     * Applies an inbound [OrangeProtocol.SettingsSync] received from glasses without triggering
     * an outbound BLE write. Returns `true` if any setting value changed.
     */
    fun applyRemoteSettingsSync(remote: OrangeProtocol.SettingsSync): Boolean {
        val normalized = normalize(remote)
        if (_state.value.settingsSync == normalized) return false
        _state.value = _state.value.copy(settingsSync = normalized)
        persistSettingsSync(normalized)
        return true
    }

    private fun normalize(s: OrangeProtocol.SettingsSync): OrangeProtocol.SettingsSync = s.copy(
        distancePreset = s.distancePreset.coerceIn(0, 2),
        brightness = s.brightness.coerceIn(0, OrangeProtocol.MAX_BRIGHTNESS_WIRE),
        parallaxPct = s.parallaxPct.coerceIn(0, OrangeProtocol.MAX_PARALLAX_PCT),
        tapSensitivity = s.tapSensitivity.coerceIn(
            OrangeProtocol.TAP_SENSITIVITY_LOW,
            OrangeProtocol.TAP_SENSITIVITY_HIGH,
        ),
        wakeAngleDeg = s.wakeAngleDeg.coerceIn(
            OrangeProtocol.MIN_WAKE_ANGLE_DEG,
            OrangeProtocol.MAX_WAKE_ANGLE_DEG,
        ),
    )

    private fun persistSettingsSync(updated: OrangeProtocol.SettingsSync) {
        prefs.edit()
            .putInt(KEY_SCHEMA_VER, CURRENT_SCHEMA_VER)
            .putInt("wake_mode", updated.wakeMode.wireValue)
            .putInt("distance_preset", updated.distancePreset)
            .putInt("brightness", updated.brightness)
            .putInt("parallax_pct", updated.parallaxPct)
            .putBoolean("light_home", updated.lightHome)
            .putInt("tap_sensitivity", updated.tapSensitivity)
            .putInt("wake_angle_deg", updated.wakeAngleDeg)
            .putBoolean("debug_hud", updated.debugHud)
            .apply()
    }

    fun setDebugHud(enabled: Boolean) {
        updateSettingsSync { it.copy(debugHud = enabled) }
    }

    fun setEarTouchEnabled(enabled: Boolean) {
        _state.value = _state.value.copy(earTouchEnabled = enabled)
        prefs.edit().putBoolean("ear_touch_enabled", enabled).apply()
    }

    fun setEarTouchRssiThreshold(dbm: Int) {
        val clamped = dbm.coerceIn(-85, -35)
        _state.value = _state.value.copy(earTouchRssiThresholdDbm = clamped)
        prefs.edit().putInt("ear_touch_rssi", clamped).apply()
    }

    fun setEarTouchAutoSleep(enabled: Boolean) {
        _state.value = _state.value.copy(earTouchAutoSleepPhone = enabled)
        prefs.edit().putBoolean("ear_touch_sleep", enabled).apply()
    }

    fun setStrictForegroundHandoff(enabled: Boolean) {
        _state.value = _state.value.copy(strictForegroundHandoff = enabled)
        prefs.edit().putBoolean(KEY_STRICT_FOREGROUND_HANDOFF, enabled).apply()
    }

    fun setFloatingBallEnabled(enabled: Boolean) {
        _state.value = _state.value.copy(floatingBallEnabled = enabled)
        prefs.edit().putBoolean(KEY_FLOATING_BALL_ENABLED, enabled).apply()
    }

    fun setArtSeekAmapHook(enabled: Boolean) {
        _state.value = _state.value.copy(artSeekAmapHookEnabled = enabled)
        prefs.edit().putBoolean("artseek_amap", enabled).apply()
    }

    fun setArtSeekMusicHook(enabled: Boolean) {
        _state.value = _state.value.copy(artSeekMusicHookEnabled = enabled)
        prefs.edit().putBoolean("artseek_music", enabled).apply()
    }

    fun setNavDisplayMode(mode: OrangeProtocol.NavDisplayMode) {
        _state.value = _state.value.copy(navDisplayMode = mode)
        prefs.edit().putInt("nav_mode", mode.wireValue).apply()
    }

    /**
     * Enables or disables notification forwarding for ANY installed [packageName], persisting
     * into `"notify_allowed_pkgs"` while keeping the legacy 8-app [AppPreferences.notifyWhitelist]
     * synchronized when [packageName] belongs to one of those entries.
     */
    fun setPackageNotifyEnabled(packageName: String, enabled: Boolean) {
        val pkg = packageName.trim()
        if (pkg.isEmpty()) return
        val nextAllowed = NotificationWhitelistPolicy.toggleAllowedPackage(
            current = _state.value.notifyAllowedPackages,
            packageName = pkg,
            enabled = enabled,
        )
        val editor = prefs.edit()
            .putStringSet(KEY_NOTIFY_ALLOWED_PKGS, HashSet(nextAllowed))

        val updatedWhitelist = NotificationWhitelistPolicy.toggle(
            current = _state.value.notifyWhitelist,
            packageName = pkg,
            enabled = enabled,
        ) { key, value ->
            editor.putBoolean(key, value)
        }
        editor.apply()

        _state.value = _state.value.copy(
            notifyAllowedPackages = nextAllowed,
            notifyWhitelist = updatedWhitelist,
        )
    }

    fun setWhitelistEnabled(packageName: String, enabled: Boolean) {
        val matchedEntry = _state.value.notifyWhitelist.firstOrNull { it.matchesPackage(packageName) }
        if (matchedEntry == null) {
            setPackageNotifyEnabled(packageName, enabled)
            return
        }

        val nextAllowed = LinkedHashSet(_state.value.notifyAllowedPackages)
        val allEntryPkgs = listOf(matchedEntry.packageName) + matchedEntry.aliasPackages
        if (enabled) {
            nextAllowed.addAll(allEntryPkgs)
        } else {
            nextAllowed.removeAll(allEntryPkgs.toSet())
        }

        val editor = prefs.edit()
            .putStringSet(KEY_NOTIFY_ALLOWED_PKGS, HashSet(nextAllowed))
        val updatedWhitelist = NotificationWhitelistPolicy.toggle(
            current = _state.value.notifyWhitelist,
            packageName = packageName,
            enabled = enabled,
        ) { key, value ->
            editor.putBoolean(key, value)
        }
        editor.apply()
        _state.value = _state.value.copy(
            notifyAllowedPackages = nextAllowed,
            notifyWhitelist = updatedWhitelist,
        )
    }

    fun isPackageNotifyEnabled(packageName: String): Boolean =
        packageName in _state.value.notifyAllowedPackages

    fun resolveNotifyAppKind(packageName: String): OrangeProtocol.NotifyAppKind =
        NotificationWhitelistPolicy.resolveNotifyAppKind(packageName)

    fun isPackageWhitelisted(packageName: String): NotifyWhitelistEntry? =
        NotificationWhitelistPolicy.findEnabledMatch(_state.value.notifyWhitelist, packageName)

    /**
     * Loads all installed launchable apps plus common system messaging/SMS/calendar apps
     * (excluding `com.rayneoorange.os`), deduplicated by package name and sorted with
     * enabled apps first, then popular daily-driver apps, then alphabetical label.
     */
    fun loadInstalledNotifyApps(context: Context): List<InstalledNotifyApp> {
        val pm = context.packageManager
        val selfPkg = context.packageName
        val labelByPkg = LinkedHashMap<String, String>()

        // 1. All launchable apps (MAIN + LAUNCHER)
        val launcherIntent = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
        val resolvedActivities = runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                pm.queryIntentActivities(launcherIntent, PackageManager.ResolveInfoFlags.of(0L))
            } else {
                @Suppress("DEPRECATION")
                pm.queryIntentActivities(launcherIntent, 0)
            }
        }.getOrDefault(emptyList())

        for (ri in resolvedActivities) {
            val pkg = ri.activityInfo?.packageName?.trim().orEmpty()
            if (pkg.isEmpty() || pkg == selfPkg) continue
            val label = runCatching { ri.loadLabel(pm)?.toString()?.trim() }.getOrNull()
                ?.takeIf { it.isNotEmpty() }
                ?: runCatching {
                    val ai = pm.getApplicationInfo(pkg, 0)
                    pm.getApplicationLabel(ai)?.toString()?.trim()
                }.getOrNull()?.takeIf { it.isNotEmpty() }
                ?: pkg.substringAfterLast('.')
            labelByPkg.putIfAbsent(pkg, label)
        }

        // 2. Fallback via getInstalledApplications for system SMS/calendar/messaging/dialer apps
        //    and any currently allowed packages that may lack a launcher icon
        val fallbackWanted = buildSet {
            addAll(NotificationWhitelistPolicy.SYSTEM_NOTIFY_FALLBACK_PACKAGES)
            for (entry in NotificationWhitelistPolicy.DEFAULT_ENTRIES) {
                add(entry.packageName)
                addAll(entry.aliasPackages)
            }
            addAll(_state.value.notifyAllowedPackages)
        }
        val installedApps = runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                pm.getInstalledApplications(PackageManager.ApplicationInfoFlags.of(0L))
            } else {
                @Suppress("DEPRECATION")
                pm.getInstalledApplications(0)
            }
        }.getOrDefault(emptyList())

        for (ai in installedApps) {
            val pkg = ai.packageName?.trim().orEmpty()
            if (pkg.isEmpty() || pkg == selfPkg || pkg in labelByPkg) continue
            if (pkg !in fallbackWanted) continue
            val label = runCatching { pm.getApplicationLabel(ai)?.toString()?.trim() }.getOrNull()
                ?.takeIf { it.isNotEmpty() }
                ?: NotificationWhitelistPolicy.DEFAULT_ENTRIES
                    .firstOrNull { it.matchesPackage(pkg) }
                    ?.label
                ?: pkg.substringAfterLast('.')
            labelByPkg[pkg] = label
        }

        val allowed = _state.value.notifyAllowedPackages
        val items = labelByPkg.entries.map { (pkg, label) ->
            InstalledNotifyApp(
                packageName = pkg,
                label = label,
                enabled = pkg in allowed,
                kind = resolveNotifyAppKind(pkg),
            )
        }
        return NotificationWhitelistPolicy.sortInstalledNotifyApps(items)
    }
}
