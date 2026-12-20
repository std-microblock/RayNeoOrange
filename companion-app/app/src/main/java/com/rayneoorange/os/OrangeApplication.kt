package com.rayneoorange.os

import android.app.Application
import android.content.Intent
import android.os.PowerManager
import android.util.Log
import com.rayneoorange.os.ble.GlassesBleClient
import com.rayneoorange.os.ble.SafeOtaValidator
import com.rayneoorange.os.ota.GithubOtaManager
import com.rayneoorange.os.ota.GlassesOsDetector
import com.rayneoorange.os.ota.GlassesOsKind
import com.rayneoorange.os.ota.ReleaseManifest
import com.rayneoorange.os.handoff.EarTouchDetector
import com.rayneoorange.os.handoff.HandoffAction
import com.rayneoorange.os.handoff.HandoffLifecycleController
import com.rayneoorange.os.handoff.HandoffLifecycleState
import com.rayneoorange.os.handoff.HandoffStopReason
import com.rayneoorange.os.handoff.ProjectionFloatingBallService
import com.rayneoorange.os.handoff.ProjectionKind
import com.rayneoorange.os.notify.NotificationBridge
import com.rayneoorange.os.notify.toOrangeToast
import com.rayneoorange.os.protocol.DiagJsonParser
import com.rayneoorange.os.protocol.OrangeProtocol
import com.rayneoorange.os.protocol.ParsedBootStatus
import com.rayneoorange.os.protocol.ParsedLiveTelemetry
import com.rayneoorange.os.reader.BookshelfRepository
import com.rayneoorange.os.root.AmapNavCollector
import com.rayneoorange.os.root.ArtSeekClient
import com.rayneoorange.os.root.ArtSeekStatus
import com.rayneoorange.os.root.MusicCollector
import com.rayneoorange.os.root.RootPowerController
import com.rayneoorange.os.state.OrangeSettingsStore
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * Central application runtime wiring together BLE, OrangeProtocol, ArtSeek Root engine,
 * Ear-Touch Handoff, Notification Bridge, Amap Nav Collector, Music Collector, and Reader Bookshelf.
 */
class OrangeApplication : Application() {

    companion object {
        @Volatile
        var instance: OrangeApplication? = null
            private set
    }

    val appScope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    private val timeFormat = SimpleDateFormat("HH:mm:ss.SSS", Locale.US)
    private val logRing = ArrayDeque<String>(600)
    private val _logs = MutableStateFlow<List<String>>(emptyList())
    val logs: StateFlow<List<String>> = _logs.asStateFlow()

    lateinit var settingsStore: OrangeSettingsStore
        private set
    lateinit var bleClient: GlassesBleClient
        private set
    lateinit var artSeekClient: ArtSeekClient
        private set
    lateinit var powerController: RootPowerController
        private set
    lateinit var navCollector: AmapNavCollector
        private set
    lateinit var musicCollector: MusicCollector
        private set
    lateinit var bookshelf: BookshelfRepository
        private set
    lateinit var earTouchDetector: EarTouchDetector
        private set
    lateinit var githubOta: GithubOtaManager
        private set

    private val _detectedOsKind = MutableStateFlow(GlassesOsKind.UNKNOWN)
    val detectedOsKind: StateFlow<GlassesOsKind> = _detectedOsKind.asStateFlow()

    private val _detectedPreflight = MutableStateFlow<GlassesBleClient.PreflightResult?>(null)
    val detectedPreflight: StateFlow<GlassesBleClient.PreflightResult?> = _detectedPreflight.asStateFlow()

    val handoffLifecycle = HandoffLifecycleController()

    private val _handoffState = MutableStateFlow(HandoffLifecycleState())
    val handoffState: StateFlow<HandoffLifecycleState> = _handoffState.asStateFlow()

    private val _projectionActive = MutableStateFlow(false)
    val projectionActive: StateFlow<Boolean> = _projectionActive.asStateFlow()

    private val _projectionPausedByPhoneWake = MutableStateFlow(false)
    val projectionPausedByPhoneWake: StateFlow<Boolean> = _projectionPausedByPhoneWake.asStateFlow()

    private val _activeProjectionLabel = MutableStateFlow("未流转")
    val activeProjectionLabel: StateFlow<String> = _activeProjectionLabel.asStateFlow()

    private val _otaProgress = MutableStateFlow<GlassesBleClient.OtaProgress?>(null)
    val otaProgress: StateFlow<GlassesBleClient.OtaProgress?> = _otaProgress.asStateFlow()

    private val _lastDiagOutput = MutableStateFlow("")
    val lastDiagOutput: StateFlow<String> = _lastDiagOutput.asStateFlow()

    private val _parsedBootStatus = MutableStateFlow<ParsedBootStatus?>(null)
    val parsedBootStatus: StateFlow<ParsedBootStatus?> = _parsedBootStatus.asStateFlow()

    private val _parsedLiveTelemetry = MutableStateFlow<ParsedLiveTelemetry?>(null)
    val parsedLiveTelemetry: StateFlow<ParsedLiveTelemetry?> = _parsedLiveTelemetry.asStateFlow()

    private val _lastRamLog = MutableStateFlow("")
    val lastRamLog: StateFlow<String> = _lastRamLog.asStateFlow()

    private val _lastPreflightSummary = MutableStateFlow("尚未运行 Preflight 检查")
    val lastPreflightSummary: StateFlow<String> = _lastPreflightSummary.asStateFlow()

    private val _lastOtaValidation = MutableStateFlow<SafeOtaValidator.ValidationReport?>(null)
    val lastOtaValidation: StateFlow<SafeOtaValidator.ValidationReport?> = _lastOtaValidation.asStateFlow()

    override fun onCreate() {
        super.onCreate()
        instance = this

        settingsStore = OrangeSettingsStore(this)
        bleClient = GlassesBleClient(this) { line -> appendLog(line) }
        artSeekClient = ArtSeekClient(this) { line -> appendLog(line) }
        powerController = RootPowerController(artSeekClient) { line -> appendLog(line) }
        navCollector = AmapNavCollector(
            bleClient = bleClient,
            artSeekClient = artSeekClient,
            settingsStore = settingsStore,
            scope = appScope,
            context = this,
        ) { line -> appendLog(line) }
        musicCollector = MusicCollector(this, bleClient, artSeekClient, settingsStore, appScope) { line -> appendLog(line) }
        bookshelf = BookshelfRepository(
            context = this,
            bleClient = bleClient,
            scope = appScope,
            onProjectionStarted = { markProjectionStarted(ProjectionKind.READER, "阅读器流转中") },
            onLog = { line -> appendLog(line) },
        )
        earTouchDetector = EarTouchDetector(
            context = this,
            rssiFlow = bleClient.rssiDbm,
            scope = appScope,
            onHandoffTriggered = { performContextualHandoff(autoSleep = settingsStore.state.value.earTouchAutoSleepPhone) },
            onLog = { line -> appendLog(line) },
        )
        githubOta = GithubOtaManager(
            context = this,
            currentAppVersion = BuildConfig.VERSION_NAME,
            onLog = { line -> appendLog(line) },
        )

        if (settingsStore.state.value.earTouchEnabled) {
            earTouchDetector.start(settingsStore.state.value.earTouchRssiThresholdDbm)
        }

        // Auto-connect ArtSeek Root daemon on startup so KernelSU su is ready immediately
        appScope.launch(Dispatchers.IO) {
            artSeekClient.connectAndPing()
        }

        wireNotificationForwarder()
        wireSettingsReactivity()
        wireHandoffLifecycleObservers()
        appendLog("RayNeoOrange OS Companion v${BuildConfig.VERSION_NAME} initialized")
    }

    fun appendLog(line: String) {
        when {
            line.startsWith("[ERR]") -> Log.e(GlassesBleClient.LOG_TAG, line)
            line.startsWith("[WARN]") -> Log.w(GlassesBleClient.LOG_TAG, line)
            else -> Log.i(GlassesBleClient.LOG_TAG, line)
        }
        val stamped = "${timeFormat.format(Date())} $line"
        val snapshot = synchronized(logRing) {
            if (logRing.size >= 500) logRing.removeFirst()
            logRing.addLast(stamped)
            logRing.toList()
        }
        _logs.value = snapshot
    }

    fun clearLogs() {
        synchronized(logRing) { logRing.clear() }
        _logs.value = emptyList()
    }

    fun setOtaProgress(progress: GlassesBleClient.OtaProgress?) {
        _otaProgress.value = progress
    }

    fun setLastDiagOutput(text: String) {
        _lastDiagOutput.value = text
    }

    fun updateBootStatusFromJson(jsonText: String): ParsedBootStatus? {
        val parsed = DiagJsonParser.parseBootStatus(jsonText)
        if (parsed != null) {
            _parsedBootStatus.value = parsed
        }
        return parsed
    }

    fun updateLiveTelemetryFromJson(jsonText: String): ParsedLiveTelemetry? {
        val parsed = DiagJsonParser.parseLiveTelemetry(jsonText)
        if (parsed != null) {
            _parsedLiveTelemetry.value = parsed
        }
        return parsed
    }

    suspend fun queryBootRecordAndUpdate(): String {
        val json = bleClient.queryBootRecord()
        updateBootStatusFromJson(json)
        return json
    }

    suspend fun queryBoardTelemetryAndUpdate(): String {
        val json = bleClient.queryBoardTelemetry()
        updateLiveTelemetryFromJson(json)
        return json
    }

    fun setLastRamLog(text: String) {
        _lastRamLog.value = text
    }

    fun setLastPreflightSummary(text: String) {
        _lastPreflightSummary.value = text
    }

    fun setLastOtaValidation(report: SafeOtaValidator.ValidationReport?) {
        _lastOtaValidation.value = report
    }

    suspend fun detectConnectedGlassesOs(): GlassesOsKind {
        if (!bleClient.isConnected()) {
            _detectedOsKind.value = GlassesOsKind.UNKNOWN
            return GlassesOsKind.UNKNOWN
        }
        val devName = bleClient.connectedDevice.value?.name
        val boot = runCatching {
            queryBootRecordAndUpdate()
            parsedBootStatus.value
        }.getOrNull()
        if (boot != null) {
            val kind = GlassesOsDetector.classify(devName, boot, null)
            _detectedOsKind.value = kind
            appendLog("OS Detect: $kind (0xF3 os='${boot.os}', fastOta=${boot.fastOta})")
            return kind
        }
        val preflight = runCatching { bleClient.runReadOnlyPreflight(dryCheckSizeBytes = 10_895_360) }.getOrNull()
        if (preflight != null) {
            _detectedPreflight.value = preflight
        }
        val kind = GlassesOsDetector.classify(devName, null, preflight?.osVersion)
        _detectedOsKind.value = kind
        appendLog("OS Detect: $kind (name='$devName', preflightOs='${preflight?.osVersion}', bat=${preflight?.batteryLevel}%)")
        return kind
    }

    suspend fun checkGithubUpdates(): Result<ReleaseManifest> {
        val localFw = parsedBootStatus.value?.os?.takeIf { it.isNotBlank() }
        val mirror = settingsStore.state.value.otaMirrorPrefix
        return githubOta.checkForUpdates(localFirmwareVersion = localFw, mirrorPrefix = mirror)
    }

    suspend fun downloadAndFlashFastOta(manifest: ReleaseManifest): Result<String> {
        val mirror = settingsStore.state.value.otaMirrorPrefix
        val validated = githubOta.downloadFastPayload(manifest, mirror).getOrElse {
            return Result.failure(it)
        }
        return try {
            val file = java.io.File(validated.filePath)
            val result = bleClient.pushFastRustOta(file) { p -> setOtaProgress(p) }
            appendLog("GITHUB_FAST_OTA_RESULT: SUCCESS | $result")
            Result.success(result)
        } catch (e: Exception) {
            appendLog("[ERR] GitHub Fast OTA failed: ${e.message}")
            Result.failure(e)
        } finally {
            setOtaProgress(null)
        }
    }

    suspend fun downloadAndFlashDualOta(manifest: ReleaseManifest): Result<String> {
        val mirror = settingsStore.state.value.otaMirrorPrefix
        val report = githubOta.downloadDualBundle(manifest, mirror).getOrElse {
            return Result.failure(it)
        }
        setLastOtaValidation(report)
        return try {
            val dir = githubOta.otaDirectory()
            val result = bleClient.pushApOnlyTrialOta(dir, safetyUnlocked = true) { p -> setOtaProgress(p) }
            appendLog("GITHUB_DUAL_OTA_RESULT: SUCCESS | $result")
            Result.success(result)
        } catch (e: Exception) {
            appendLog("[ERR] GitHub Dual OTA failed: ${e.message}")
            Result.failure(e)
        } finally {
            setOtaProgress(null)
        }
    }

    private fun publishLifecycleState(state: HandoffLifecycleState) {
        _handoffState.value = state
        _projectionActive.value = state.isActive
        _projectionPausedByPhoneWake.value = state.pausedByPhoneWake
        _activeProjectionLabel.value = state.label
        syncFloatingBallOverlay()
    }

    fun syncFloatingBallOverlay() {
        val state = handoffState.value
        ProjectionFloatingBallService.syncState(
            context = this,
            enabled = settingsStore.state.value.floatingBallEnabled,
            hasSession = state.hasSession,
            paused = state.pausedByPhoneWake,
            label = state.label,
        )
    }

    fun markProjectionStarted(
        kind: ProjectionKind,
        label: String = kind.defaultLabel,
        targetPackage: String? = null,
    ) {
        val updated = handoffLifecycle.onProjectionStarted(
            kind = kind,
            nowMs = System.currentTimeMillis(),
            label = label,
            targetPackage = targetPackage,
        )
        publishLifecycleState(updated)
    }

    /**
     * Context-aware Ear-Touch Handoff execution:
     * When `strictForegroundHandoff` is enabled (default), ONLY starts projection when the user
     * is genuinely on an active navigation screen, a music lyric/player screen, or a Legado reading
     * page — never from launcher/chat/bookshelf/background playback — and only auto-sleeps the
     * phone when a real projection actually started.
     */
    suspend fun performContextualHandoff(autoSleep: Boolean) {
        val fg = powerController.queryForegroundApp()
        val pkg = fg?.packageName.orEmpty()
        val act = fg?.activityName.orEmpty()
        val strict = settingsStore.state.value.strictForegroundHandoff
        appendLog(
            "[Handoff] 检测前台上下文: pkg='${pkg.ifBlank { "(unknown)" }}' " +
                "act='${act.ifBlank { "(unknown)" }}' strict=$strict",
        )

        val navQualified = navCollector.demoActive.value || if (strict) {
            navCollector.isActivelyNavigating(fg?.packageName, fg?.activityName)
        } else {
            pkg == RootPowerController.PKG_AMAP || pkg == AmapNavCollector.PKG_BAIDU_MAP
        }

        val musicQualified = !navQualified && (
            musicCollector.demoActive.value || if (strict) {
                musicCollector.isOnLyricOrPlayerScreen(fg?.packageName, fg?.activityName)
            } else {
                pkg in RootPowerController.MUSIC_PACKAGES || musicCollector.isSystemMusicPlaying()
            }
            )

        val readerQualified = !navQualified && !musicQualified && powerController.isLegadoReadingPage(fg)

        var projectionStarted = false
        var alreadySlept = false
        when {
            navQualified -> {
                if (navCollector.demoActive.value) {
                    markProjectionStarted(ProjectionKind.NAV_DEMO, "3D 导航演示流")
                    bleClient.sendHandoff(OrangeProtocol.HandoffCmd.START_NAV)
                } else {
                    val navPkg = if (pkg == AmapNavCollector.PKG_BAIDU_MAP) {
                        AmapNavCollector.PKG_BAIDU_MAP
                    } else {
                        RootPowerController.PKG_AMAP
                    }
                    markProjectionStarted(
                        kind = ProjectionKind.NAV_LIVE,
                        label = "3D 导航流转中",
                        targetPackage = navPkg,
                    )
                    bleClient.sendHandoff(OrangeProtocol.HandoffCmd.START_NAV)
                    navCollector.startLiveCollection()
                    watchExitForPackage(navPkg)
                }
                projectionStarted = true
            }
            musicQualified -> {
                if (musicCollector.demoActive.value) {
                    markProjectionStarted(ProjectionKind.MUSIC_DEMO, "逐字歌词演示流")
                    bleClient.sendHandoff(OrangeProtocol.HandoffCmd.START_MUSIC)
                } else {
                    val trackedMusicPkg = pkg.takeIf { it in RootPowerController.MUSIC_PACKAGES }
                        ?: NotificationBridge.getActiveMediaController(this)
                            ?.packageName
                            ?.takeIf { it in RootPowerController.MUSIC_PACKAGES }
                    markProjectionStarted(
                        kind = ProjectionKind.MUSIC_LIVE,
                        label = "音乐歌词流转中",
                        targetPackage = trackedMusicPkg,
                    )
                    bleClient.sendHandoff(OrangeProtocol.HandoffCmd.START_MUSIC)
                    musicCollector.startLiveCollection()
                    if (trackedMusicPkg != null) {
                        watchExitForPackage(trackedMusicPkg)
                    }
                }
                projectionStarted = true
            }
            readerQualified -> {
                appendLog("[Handoff] 检测到阅读页前台 ($pkg / $act)，同步当前进度并接力至眼镜")
                if (autoSleep) {
                    // Sleep screen first so Legado's onPause() flushes ReadBook.saveRead() to DB
                    powerController.sleepScreen()
                    alreadySlept = true
                    delay(250L)
                }
                bookshelf.refreshLegadoBookshelf()
                val pushed = bookshelf.pushLegadoBookToGlasses()
                if (pushed) {
                    projectionStarted = true
                } else {
                    appendLog("[WARN] 阅读书籍接力失败，回退至轻主页")
                    handoffLifecycle.onNotificationOrUserStop(sendStopHandoff = false)
                    publishLifecycleState(HandoffLifecycleState(label = "已唤醒轻主页"))
                    bleClient.sendHandoff(OrangeProtocol.HandoffCmd.WAKE_HOME)
                }
            }
            else -> {
                appendLog(
                    "[Handoff] 未命中流转页面 (pkg='${pkg.ifBlank { "(unknown)" }}' " +
                        "act='${act.ifBlank { "(unknown)" }}' strict=$strict)，仅唤醒眼镜轻主页，不自动息屏",
                )
                handoffLifecycle.onNotificationOrUserStop(sendStopHandoff = false)
                publishLifecycleState(HandoffLifecycleState(label = "已唤醒轻主页"))
                bleClient.sendHandoff(OrangeProtocol.HandoffCmd.WAKE_HOME)
            }
        }

        if (autoSleep && projectionStarted && !alreadySlept) {
            powerController.sleepScreen()
        }
    }

    /**
     * Explicit user pause triggered from the floating projection control orb.
     * Immediately pauses projection without waiting for the 1.2s phone-wake grace delay.
     */
    fun pauseProjectionFromOverlay() {
        val action = handoffLifecycle.onUserPauseRequested(
            glassesHandoffActive = bleClient.glassesStatus.value.handoffActive,
        )
        if (action !is HandoffAction.PauseByPhoneWake) return
        publishLifecycleState(handoffLifecycle.state)
        navCollector.pausePolling()
        musicCollector.pausePolling()
        appendLog("[Handoff] 悬浮控制球暂停流转 -> 发送 PAUSE_BY_PHONE_WAKE 并暂停采集")
        appScope.launch(Dispatchers.IO) {
            bookshelf.flushPendingLegadoProgress()
            bleClient.sendHandoff(OrangeProtocol.HandoffCmd.PAUSE_BY_PHONE_WAKE)
        }
    }

    /**
     * **Path 1**: Called by [OrangeCompanionService] on dynamic `ACTION_SCREEN_ON` /
     * `ACTION_USER_PRESENT` / `ACTION_SCREEN_OFF` broadcasts.
     * After the 1.2s post-handoff grace window, sends `HandoffCmd.PAUSE_BY_PHONE_WAKE`,
     * pauses active `AmapNavCollector`/`MusicCollector` polling, and flips [projectionPausedByPhoneWake]
     * so `GlassesTab` displays the Resume / Stop banner.
     */
    fun onPhoneScreenStateChanged(screenOn: Boolean, source: String = "SCREEN") {
        if (!screenOn) return
        val action = handoffLifecycle.onPhoneWakeEvent(
            nowMs = System.currentTimeMillis(),
            glassesHandoffActive = bleClient.glassesStatus.value.handoffActive,
        )
        if (action is HandoffAction.PauseByPhoneWake) {
            publishLifecycleState(handoffLifecycle.state)
            navCollector.pausePolling()
            musicCollector.pausePolling()
            appendLog("[Handoff] 手机亮屏 ($source) -> 发送 PAUSE_BY_PHONE_WAKE 并暂停采集")
            appScope.launch(Dispatchers.IO) {
                bookshelf.flushPendingLegadoProgress()
                bleClient.sendHandoff(OrangeProtocol.HandoffCmd.PAUSE_BY_PHONE_WAKE)
            }
        }
    }

    /**
     * Resumes a projection previously paused by Path 1 (phone screen wake).
     */
    fun resumePausedProjection() {
        val action = handoffLifecycle.onResumeRequested(nowMs = System.currentTimeMillis())
        if (action !is HandoffAction.ResumeProjection) return
        publishLifecycleState(handoffLifecycle.state)
        appendLog("[Handoff] 恢复眼镜流转 (${action.kind.defaultLabel})")
        appScope.launch(Dispatchers.IO) {
            when (action.kind) {
                ProjectionKind.NAV_LIVE -> {
                    bleClient.sendHandoff(OrangeProtocol.HandoffCmd.START_NAV)
                    navCollector.startLiveCollection()
                    watchExitForPackage(action.targetPackage ?: RootPowerController.PKG_AMAP)
                }
                ProjectionKind.NAV_DEMO -> {
                    navCollector.startDemoStream()
                }
                ProjectionKind.MUSIC_LIVE -> {
                    bleClient.sendHandoff(OrangeProtocol.HandoffCmd.START_MUSIC)
                    musicCollector.startLiveCollection()
                    action.targetPackage?.let { watchExitForPackage(it) }
                }
                ProjectionKind.MUSIC_DEMO -> {
                    musicCollector.resumeDemoStream()
                }
                ProjectionKind.READER -> {
                    val activeLegadoUrl = bookshelf.activeLegadoBookUrl.value
                    val book = activeLegadoUrl?.let { url ->
                        bookshelf.legadoBooks.value.firstOrNull { it.bookUrl == url }
                    }
                    bookshelf.pushLegadoBookToGlasses(book)
                }
                ProjectionKind.NONE -> {
                    bleClient.sendHandoff(OrangeProtocol.HandoffCmd.WAKE_HOME)
                }
            }
        }
    }

    /**
     * **Path 2a** (and shared clean shutdown for Path 2b / Path 3):
     * Stops all phone collectors, clears active & paused handoff state, and optionally sends
     * `HandoffCmd.STOP_PROJECTION` to the glasses.
     */
    fun stopAllProjections(sendStopHandoff: Boolean = true) {
        val hadNavDemo = navCollector.demoActive.value
        val hadMusicDemo = musicCollector.demoActive.value
        handoffLifecycle.onNotificationOrUserStop(sendStopHandoff = sendStopHandoff)
        publishLifecycleState(handoffLifecycle.state)
        powerController.stopActivityWatch()
        navCollector.stopDemoStream(sendStopToGlasses = sendStopHandoff && hadNavDemo)
        musicCollector.stopDemoStream(sendClear = sendStopHandoff && hadMusicDemo)
        if (!bleClient.isConnected()) {
            navCollector.stopLiveCollection(sendStopToGlasses = false)
            musicCollector.stopLiveCollection()
        } else {
            // Keep passive background live sync alive while glasses remain connected
            if (!navCollector.liveActive.value) navCollector.startLiveCollection()
            if (!musicCollector.liveActive.value) musicCollector.startLiveCollection()
        }
        appScope.launch(Dispatchers.IO) {
            bookshelf.flushPendingLegadoProgress()
            if (sendStopHandoff) {
                bleClient.sendHandoff(OrangeProtocol.HandoffCmd.STOP_PROJECTION)
            }
        }
        appendLog("[Handoff] 已停止眼镜流转")
    }

    fun toggleNavDisplayMode(): OrangeProtocol.NavDisplayMode {
        val next = when (settingsStore.state.value.navDisplayMode) {
            OrangeProtocol.NavDisplayMode.IMMERSIVE_3D -> OrangeProtocol.NavDisplayMode.MAP_2D
            OrangeProtocol.NavDisplayMode.MAP_2D -> OrangeProtocol.NavDisplayMode.LITE
            OrangeProtocol.NavDisplayMode.LITE -> OrangeProtocol.NavDisplayMode.IMMERSIVE_3D
        }
        settingsStore.setNavDisplayMode(next)
        navCollector.pushDisplayModeUpdate(next)
        val label = when (next) {
            OrangeProtocol.NavDisplayMode.IMMERSIVE_3D -> "3D 无人机地图"
            OrangeProtocol.NavDisplayMode.MAP_2D -> "2D 平面地图"
            OrangeProtocol.NavDisplayMode.LITE -> "轻打扰极简箭头"
        }
        appendLog("[Nav] 切换导航显示模式 -> $label")
        return next
    }

    fun setDebugHudEnabled(enabled: Boolean) {
        settingsStore.setDebugHud(enabled)
        syncCurrentSettingsToGlasses()
    }

    fun setFloatingBallEnabled(enabled: Boolean) {
        settingsStore.setFloatingBallEnabled(enabled)
        syncFloatingBallOverlay()
        appendLog("[Handoff] 悬浮控制球 -> ${if (enabled) "已开启" else "已关闭"}")
    }

    fun setStrictForegroundHandoff(enabled: Boolean) {
        settingsStore.setStrictForegroundHandoff(enabled)
        appendLog("[Handoff] 严格前台页面校验 -> ${if (enabled) "已开启" else "已关闭"}")
    }

    fun updateMusicStyleAndSync(
        transform: (OrangeProtocol.MusicStyleConfig) -> OrangeProtocol.MusicStyleConfig,
    ): OrangeProtocol.MusicStyleConfig {
        val updated = settingsStore.updateMusicStyle(transform)
        appScope.launch(Dispatchers.IO) {
            if (bleClient.isConnected()) {
                bleClient.sendMusicStyleConfig(updated)
            }
        }
        return updated
    }

    fun updateMusicStyleAndSync(config: OrangeProtocol.MusicStyleConfig): OrangeProtocol.MusicStyleConfig =
        updateMusicStyleAndSync { config }

    fun syncCurrentSettingsToGlasses() {
        val current = settingsStore.state.value.settingsSync
        appScope.launch(Dispatchers.IO) {
            if (bleClient.isConnected()) {
                bleClient.sendSettingsSync(current)
            }
        }
    }

    fun launchMusicApp(): Boolean {
        val activeMediaPkg = NotificationBridge.getActiveMediaController(this)
            ?.packageName
            ?.takeIf { it in RootPowerController.MUSIC_PACKAGES }
        val candidates = buildList {
            if (activeMediaPkg != null) add(activeMediaPkg)
            addAll(RootPowerController.MUSIC_PACKAGES)
        }.distinct()

        for (pkg in candidates) {
            val launchIntent = packageManager.getLaunchIntentForPackage(pkg) ?: continue
            launchIntent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            val launched = runCatching {
                startActivity(launchIntent)
                appendLog("[Music] 已启动音乐应用 ($pkg)")
                true
            }.onFailure { e ->
                appendLog("[WARN] 启动音乐应用 ($pkg) 失败: ${e.message}")
            }.getOrDefault(false)
            if (launched) return true
        }
        appendLog("[WARN] 未检测到已安装的音乐应用")
        return false
    }

    fun launchAmapApp(): Boolean {
        val launchIntent = packageManager.getLaunchIntentForPackage(AmapNavCollector.PKG_AMAP)
            ?: Intent(Intent.ACTION_MAIN).apply {
                addCategory(Intent.CATEGORY_LAUNCHER)
                `package` = AmapNavCollector.PKG_AMAP
            }
        launchIntent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        return runCatching {
            startActivity(launchIntent)
            appendLog("[Nav] 已启动高德地图")
            true
        }.onFailure { e ->
            appendLog("[WARN] 启动高德地图失败: ${e.message}")
        }.getOrDefault(false)
    }

    fun launchLegadoApp(): Boolean {
        for (pkg in RootPowerController.LEGADO_PACKAGES) {
            val launchIntent = packageManager.getLaunchIntentForPackage(pkg) ?: continue
            launchIntent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            val launched = runCatching {
                startActivity(launchIntent)
                appendLog("[Reader] 已启动阅读 ($pkg)")
                true
            }.onFailure { e ->
                appendLog("[WARN] 启动阅读 ($pkg) 失败: ${e.message}")
            }.getOrDefault(false)
            if (launched) return true
        }
        appendLog("[WARN] 未检测到已安装的阅读 (Legado) 应用")
        return false
    }

    fun pushSettingsNow(transform: (OrangeProtocol.SettingsSync) -> OrangeProtocol.SettingsSync) {
        val updated = settingsStore.updateSettingsSync(transform)
        appScope.launch(Dispatchers.IO) {
            bleClient.sendSettingsSync(updated)
        }
    }

    /**
     * **Path 2b**: Periodically checks (every 2.5s, ONLY when phone screen is ON and Root/ArtSeek
     * is available) whether the live target app (Amap / QQ Music) was exited for 2 consecutive ticks.
     */
    private fun watchExitForPackage(expectedPkg: String) {
        val pm = getSystemService(PowerManager::class.java)
        powerController.watchActivityExit(
            scope = appScope,
            expectedPackage = expectedPkg,
            isPhoneScreenOn = { pm?.isInteractive ?: true },
            onCheckTick = { screenOn, rootOrArtSeekAvailable, fgPkg, targetStillRunning ->
                val action = handoffLifecycle.onTargetAppWatchTick(
                    screenOn = screenOn,
                    rootOrArtSeekAvailable = rootOrArtSeekAvailable,
                    foregroundPackage = fgPkg,
                    targetActivityStillRunning = targetStillRunning,
                )
                if (action is HandoffAction.StopProjection && action.reason == HandoffStopReason.TARGET_APP_EXITED) {
                    appendLog("[Handoff] 检测到目标导航/应用已退出，自动结束眼镜投影 (${action.detail})")
                    stopAllProjections(sendStopHandoff = true)
                    true
                } else {
                    !handoffLifecycle.state.hasSession || handoffLifecycle.state.kind.isDemo
                }
            },
        )
    }

    private fun wireNotificationForwarder() {
        val forwardedIds = LinkedHashSet<Long>()
        appScope.launch(Dispatchers.IO) {
            NotificationBridge.postedEvents.collect { captured ->
                if (captured.ongoing) return@collect
                if (!settingsStore.isPackageNotifyEnabled(captured.packageName)) return@collect
                val kind = settingsStore.resolveNotifyAppKind(captured.packageName)
                val toast = captured.toOrangeToast(kind, ttlMs = 5_000)
                if (bleClient.sendNotify(OrangeProtocol.NotifyMessage.Toast(toast))) {
                    synchronized(forwardedIds) { forwardedIds += captured.id }
                    appendLog(
                        "[Notify] 已推送通知到眼镜 [${captured.packageName}]" +
                            "(icon=${toast.icon16x16 != null}): ${toast.sender}",
                    )
                }
            }
        }
        appScope.launch(Dispatchers.IO) {
            NotificationBridge.removedEvents.collect { (_, id) ->
                val wasForwarded = synchronized(forwardedIds) { forwardedIds.remove(id) }
                if (wasForwarded) {
                    bleClient.sendNotify(
                        OrangeProtocol.NotifyMessage.Dismiss(OrangeProtocol.NotificationDismiss(id)),
                    )
                }
            }
        }
    }

    private fun wireSettingsReactivity() {
        appScope.launch {
            var lastFloatingBallEnabled: Boolean? = null
            settingsStore.state.collect { prefs ->
                if (prefs.earTouchEnabled) {
                    earTouchDetector.start(prefs.earTouchRssiThresholdDbm)
                } else {
                    earTouchDetector.stop()
                }
                if (lastFloatingBallEnabled != null && lastFloatingBallEnabled != prefs.floatingBallEnabled) {
                    syncFloatingBallOverlay()
                }
                lastFloatingBallEnabled = prefs.floatingBallEnabled
            }
        }
        // Automatically sync settings/clock/music-style, retry ArtSeek Root, and start passive real-time
        // music & nav sync on connect; cleanly stop live polling on disconnect.
        appScope.launch(Dispatchers.IO) {
            var wasConnected = false
            bleClient.connectionState.collect { st ->
                when (st) {
                    GlassesBleClient.ConnectionState.CONNECTED,
                    GlassesBleClient.ConnectionState.AUTHENTICATED,
                    -> {
                        bleClient.sendClockSyncNow()
                        bleClient.sendSettingsSync(settingsStore.state.value.settingsSync)
                        bleClient.sendMusicStyleConfig(settingsStore.state.value.musicStyle)
                        if (artSeekClient.status.value !is ArtSeekStatus.Ready &&
                            artSeekClient.status.value !is ArtSeekStatus.Connecting
                        ) {
                            appScope.launch(Dispatchers.IO) {
                                artSeekClient.connectAndPing()
                            }
                        }
                        if (!musicCollector.demoActive.value) {
                            musicCollector.startLiveCollection()
                            if (st == GlassesBleClient.ConnectionState.AUTHENTICATED) {
                                musicCollector.requestImmediateResync()
                            }
                        }
                        if (!navCollector.demoActive.value) {
                            navCollector.startLiveCollection()
                            if (st == GlassesBleClient.ConnectionState.AUTHENTICATED) {
                                navCollector.requestImmediateResync()
                            }
                        }
                        if (!wasConnected || bookshelf.legadoBooks.value.isEmpty()) {
                            appScope.launch(Dispatchers.IO) {
                                bookshelf.refreshLegadoBookshelf()
                            }
                        }
                        if (!wasConnected) {
                            appendLog("[Sync] 眼镜已连接，已自动启动实时设置/歌词样式/音乐/导航/阅读后台同步")
                        }
                        wasConnected = true
                    }
                    GlassesBleClient.ConnectionState.DISCONNECTED,
                    GlassesBleClient.ConnectionState.ERROR,
                    -> {
                        if (wasConnected) {
                            musicCollector.stopLiveCollection()
                            navCollector.stopLiveCollection(sendStopToGlasses = false)
                            appendLog("[Sync] 眼镜已断开，已停止后台实时采集")
                        }
                        wasConnected = false
                    }
                    GlassesBleClient.ConnectionState.SCANNING,
                    GlassesBleClient.ConnectionState.CONNECTING,
                    -> Unit
                }
            }
        }
        // P1-7: Apply bidirectional SettingsSync pushed from glasses WITHOUT echoing back over BLE
        appScope.launch(Dispatchers.IO) {
            bleClient.incomingSettingsSync.collect { remote ->
                val changed = settingsStore.applyRemoteSettingsSync(remote)
                if (changed) {
                    appendLog(
                        "[Settings] 收到眼镜端设置同步: bri=${OrangeProtocol.brightnessWireToPct(remote.brightness)}% " +
                            "(${remote.brightness}/255) parallax=${remote.parallaxPct}% tap=${remote.tapSensitivity} " +
                            "wake=${remote.wakeMode} angle=${remote.wakeAngleDeg}° debugHud=${remote.debugHud}",
                    )
                }
            }
        }
    }

    /**
     * Tracks explicit demo / handoff projection lifecycles and implements **Path 3**:
     * automatically stops active demo/handoff sessions when glasses report `handoffActive == false`
     * (e.g., right temple long-press exit or ShakeSleep, after the 1.5s startup grace window)
     * without killing passive background live sync while glasses remain connected.
     */
    private fun wireHandoffLifecycleObservers() {
        appScope.launch {
            var prevNavDemo = false
            navCollector.demoActive.collect { active ->
                if (active) {
                    powerController.stopActivityWatch()
                    markProjectionStarted(ProjectionKind.NAV_DEMO, "3D 导航演示流")
                } else {
                    publishLifecycleState(handoffLifecycle.onCollectorStoppedLocally(ProjectionKind.NAV_DEMO))
                    if (prevNavDemo && bleClient.isConnected() && !handoffLifecycle.state.pausedByPhoneWake) {
                        navCollector.startLiveCollection()
                    }
                }
                prevNavDemo = active
            }
        }
        appScope.launch {
            var prevMusicDemo = false
            musicCollector.demoActive.collect { active ->
                if (active) {
                    powerController.stopActivityWatch()
                    markProjectionStarted(ProjectionKind.MUSIC_DEMO, "逐字歌词演示流")
                } else {
                    publishLifecycleState(handoffLifecycle.onCollectorStoppedLocally(ProjectionKind.MUSIC_DEMO))
                    if (prevMusicDemo && bleClient.isConnected() && !handoffLifecycle.state.pausedByPhoneWake) {
                        musicCollector.startLiveCollection()
                    }
                }
                prevMusicDemo = active
            }
        }
        appScope.launch(Dispatchers.IO) {
            bleClient.glassesStatusEvents.collect { status ->
                val anyDemoActive = navCollector.demoActive.value || musicCollector.demoActive.value
                val action = handoffLifecycle.onGlassesStatus(
                    handoffActive = status.handoffActive,
                    nowMs = System.currentTimeMillis(),
                    anyCollectorActive = anyDemoActive,
                )
                if (action is HandoffAction.StopProjection && action.reason == HandoffStopReason.GLASSES_EXITED) {
                    appendLog("[Handoff] 眼镜已结束流转，自动停止演示/流转状态")
                    stopAllProjections(sendStopHandoff = false)
                }
            }
        }
    }
}
