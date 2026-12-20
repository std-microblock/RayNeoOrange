package com.rayneoorange.os.handoff

import com.rayneoorange.os.protocol.OrangeProtocol

/**
 * Active handoff projection source tracked by [HandoffLifecycleController].
 */
enum class ProjectionKind(val isDemo: Boolean, val defaultLabel: String) {
    NONE(isDemo = false, defaultLabel = "未流转"),
    NAV_LIVE(isDemo = false, defaultLabel = "3D 导航流转中"),
    NAV_DEMO(isDemo = true, defaultLabel = "3D 导航演示流"),
    MUSIC_LIVE(isDemo = false, defaultLabel = "音乐歌词流转中"),
    MUSIC_DEMO(isDemo = true, defaultLabel = "逐字歌词演示流"),
    READER(isDemo = false, defaultLabel = "阅读器流转中"),
}

/**
 * Immutable snapshot of the current handoff projection lifecycle.
 */
data class HandoffLifecycleState(
    val kind: ProjectionKind = ProjectionKind.NONE,
    val label: String = ProjectionKind.NONE.defaultLabel,
    val pausedByPhoneWake: Boolean = false,
    val targetPackage: String? = null,
    val startedAtMs: Long = 0L,
    val consecutiveExitMisses: Int = 0,
) {
    /** True while actively streaming/projecting to the glasses (not paused). */
    val isActive: Boolean
        get() = kind != ProjectionKind.NONE && !pausedByPhoneWake

    /** True while either actively projecting or paused by phone wake (awaiting resume or stop). */
    val hasSession: Boolean
        get() = kind != ProjectionKind.NONE || pausedByPhoneWake
}

enum class HandoffStopReason {
    USER_OR_NOTIFICATION,
    TARGET_APP_EXITED,
    GLASSES_EXITED,
}

sealed class HandoffAction {
    data object None : HandoffAction()
    data class PauseByPhoneWake(val kind: ProjectionKind) : HandoffAction()
    data class ResumeProjection(val kind: ProjectionKind, val targetPackage: String?) : HandoffAction()
    data class StopProjection(
        val sendStopHandoff: Boolean,
        val reason: HandoffStopReason,
        val detail: String = "",
    ) : HandoffAction()
}

/**
 * Pure, deterministic state machine governing all 3 Handoff exit paths + resume flow:
 * - **Path 1**: Phone screen turns ON (`ACTION_SCREEN_ON` / `ACTION_USER_PRESENT`) after
 *   [screenOnGraceMs] (`1200ms`) -> auto-pause projection (`PAUSE_BY_PHONE_WAKE`) & pause polling.
 * - **Path 2a**: Phone notification shade 1-tap "结束流转" or user stop -> stop all + `STOP_PROJECTION`.
 * - **Path 2b**: Live target app (Amap / QQ Music) exited for [exitMissThreshold] (`2`) consecutive
 *   checks while phone screen is ON and Root/ArtSeek is available -> auto-stop + `STOP_PROJECTION`
 *   (graceful no-op in Demo mode or when Root/ArtSeek is unavailable).
 * - **Path 3**: Glasses long-press exit / ShakeSleep reporting `!status.handoffActive` after
 *   [glassesStatusGraceMs] (`1500ms`) -> auto-stop local collectors without echoing `STOP_PROJECTION`.
 */
class HandoffLifecycleController(
    private val screenOnGraceMs: Long = DEFAULT_SCREEN_ON_GRACE_MS,
    private val glassesStatusGraceMs: Long = DEFAULT_GLASSES_STATUS_GRACE_MS,
    private val exitMissThreshold: Int = DEFAULT_EXIT_MISS_THRESHOLD,
    private val companionPackage: String = DEFAULT_COMPANION_PACKAGE,
) {
    companion object {
        const val DEFAULT_SCREEN_ON_GRACE_MS: Long = 1_200L
        const val DEFAULT_GLASSES_STATUS_GRACE_MS: Long = 1_500L
        const val DEFAULT_EXIT_MISS_THRESHOLD: Int = 2
        const val TARGET_APP_POLL_INTERVAL_MS: Long = 2_500L
        const val DEFAULT_COMPANION_PACKAGE: String = "com.rayneoorange.os"

        /**
         * Formats concise, human-centric foreground service notification text reflecting live
         * projection content, phone-wake pause state, or connection/battery status.
         */
        fun formatNotificationText(
            connected: Boolean,
            connecting: Boolean,
            scanning: Boolean,
            state: HandoffLifecycleState,
            glassesStatus: OrangeProtocol.GlassesStatus,
            navSummary: OrangeProtocol.NavSummary?,
            musicMeta: OrangeProtocol.MusicMeta?,
            activeBookTitle: String?,
        ): String {
            if (state.pausedByPhoneWake) {
                return "流转已暂停"
            }
            val projecting = state.isActive || glassesStatus.handoffActive
            if (projecting) {
                return when (state.kind) {
                    ProjectionKind.NAV_LIVE,
                    ProjectionKind.NAV_DEMO,
                    -> {
                        val road = navSummary?.roadName?.takeIf { it.isNotBlank() }
                        if (road != null) "正在流转：3D 导航 · $road" else "正在流转：3D 导航"
                    }
                    ProjectionKind.MUSIC_LIVE,
                    ProjectionKind.MUSIC_DEMO,
                    -> {
                        val title = musicMeta?.title?.takeIf { it.isNotBlank() }
                        if (title != null) "正在流转：QQ 音乐 · $title" else "正在流转：QQ 音乐"
                    }
                    ProjectionKind.READER -> {
                        val book = activeBookTitle?.takeIf { it.isNotBlank() }
                        if (book != null) "正在流转：阅读 · $book" else "正在流转：阅读"
                    }
                    ProjectionKind.NONE -> {
                        when (glassesStatus.activeApp) {
                            OrangeProtocol.APP_ID_NAV -> {
                                val road = navSummary?.roadName?.takeIf { it.isNotBlank() }
                                if (road != null) "正在流转：3D 导航 · $road" else "正在流转：3D 导航"
                            }
                            OrangeProtocol.APP_ID_MUSIC -> {
                                val title = musicMeta?.title?.takeIf { it.isNotBlank() }
                                if (title != null) "正在流转：QQ 音乐 · $title" else "正在流转：QQ 音乐"
                            }
                            OrangeProtocol.APP_ID_READER -> {
                                val book = activeBookTitle?.takeIf { it.isNotBlank() }
                                if (book != null) "正在流转：阅读 · $book" else "正在流转：阅读"
                            }
                            else -> "正在流转：${glassesStatus.activeAppLabel}"
                        }
                    }
                }
            }
            return when {
                connected -> {
                    val batPart = if (glassesStatus.batLeft > 0 || glassesStatus.batRight > 0) {
                        "L ${glassesStatus.batLeft}% · R ${glassesStatus.batRight}%"
                    } else {
                        "已连接"
                    }
                    "$batPart  |  待机中"
                }
                connecting -> "正在连接 RayNeoOrange 眼镜..."
                scanning -> "正在扫描附近眼镜..."
                else -> "未连接眼镜 · 贴耳流转待命中"
            }
        }
    }

    private var _state: HandoffLifecycleState = HandoffLifecycleState()

    val state: HandoffLifecycleState
        @Synchronized get() = _state

    @Synchronized
    fun onProjectionStarted(
        kind: ProjectionKind,
        nowMs: Long,
        label: String = kind.defaultLabel,
        targetPackage: String? = null,
    ): HandoffLifecycleState {
        val effectiveTarget = when {
            kind.isDemo || kind == ProjectionKind.NONE || kind == ProjectionKind.READER -> null
            !targetPackage.isNullOrBlank() -> targetPackage
            _state.kind == kind -> _state.targetPackage
            else -> null
        }
        val effectiveStartMs = if (_state.kind == kind && !_state.pausedByPhoneWake && _state.startedAtMs > 0L) {
            _state.startedAtMs
        } else {
            nowMs
        }
        _state = HandoffLifecycleState(
            kind = kind,
            label = label,
            pausedByPhoneWake = false,
            targetPackage = effectiveTarget,
            startedAtMs = effectiveStartMs,
            consecutiveExitMisses = 0,
        )
        return _state
    }

    /**
     * Called when a collector stops locally (e.g. user tapped "停止 3D 导航" in HubTab)
     * without going through phone-wake pause.
     */
    @Synchronized
    fun onCollectorStoppedLocally(kind: ProjectionKind): HandoffLifecycleState {
        if (_state.kind == kind && !_state.pausedByPhoneWake) {
            _state = HandoffLifecycleState()
        }
        return _state
    }

    /**
     * **Path 1**: Phone screen turned ON (`ACTION_SCREEN_ON`) or unlocked (`ACTION_USER_PRESENT`).
     * Enforces [screenOnGraceMs] post-handoff so the Root sleep command never bounces back.
     */
    @Synchronized
    fun onPhoneWakeEvent(
        nowMs: Long,
        glassesHandoffActive: Boolean = false,
    ): HandoffAction {
        if (_state.pausedByPhoneWake) return HandoffAction.None

        val isProjecting = _state.isActive || glassesHandoffActive
        if (!isProjecting) return HandoffAction.None

        val elapsed = nowMs - _state.startedAtMs
        if (_state.startedAtMs > 0L && elapsed < screenOnGraceMs) {
            return HandoffAction.None
        }

        val pausedKind = _state.kind
        _state = _state.copy(
            pausedByPhoneWake = true,
            label = "流转已暂停",
            consecutiveExitMisses = 0,
        )
        return HandoffAction.PauseByPhoneWake(pausedKind)
    }

    /**
     * Explicit user-initiated pause (e.g., from the floating projection control orb).
     * Immediately pauses an active projection without waiting for the 1.2s phone-wake grace window.
     */
    @Synchronized
    fun onUserPauseRequested(glassesHandoffActive: Boolean = false): HandoffAction {
        if (_state.pausedByPhoneWake) return HandoffAction.None
        val isProjecting = _state.isActive || glassesHandoffActive
        if (!isProjecting) return HandoffAction.None

        val pausedKind = _state.kind
        _state = _state.copy(
            pausedByPhoneWake = true,
            label = "流转已暂停",
            consecutiveExitMisses = 0,
        )
        return HandoffAction.PauseByPhoneWake(pausedKind)
    }

    /**
     * User tapped `[恢复流转]` on the phone-wake paused banner.
     */
    @Synchronized
    fun onResumeRequested(nowMs: Long): HandoffAction {
        if (!_state.pausedByPhoneWake) return HandoffAction.None
        val resumeKind = _state.kind
        val targetPkg = _state.targetPackage
        _state = _state.copy(
            pausedByPhoneWake = false,
            label = if (resumeKind != ProjectionKind.NONE) resumeKind.defaultLabel else "已恢复流转",
            startedAtMs = nowMs,
            consecutiveExitMisses = 0,
        )
        return HandoffAction.ResumeProjection(resumeKind, targetPkg)
    }

    /**
     * **Path 2a**: 1-tap Stop from Android notification shade (`ACTION_STOP_PROJECTION`)
     * or explicit UI stop button.
     */
    @Synchronized
    fun onNotificationOrUserStop(sendStopHandoff: Boolean = true): HandoffAction {
        _state = HandoffLifecycleState()
        return HandoffAction.StopProjection(
            sendStopHandoff = sendStopHandoff,
            reason = HandoffStopReason.USER_OR_NOTIFICATION,
        )
    }

    /**
     * **Path 2b**: Periodic (`2.5s`) check for live target app / activity exit.
     * Only active for non-demo live projections with a tracked [HandoffLifecycleState.targetPackage],
     * when the phone screen is ON and Root/ArtSeek is available. Stops after [exitMissThreshold]
     * consecutive misses.
     */
    @Synchronized
    fun onTargetAppWatchTick(
        screenOn: Boolean,
        rootOrArtSeekAvailable: Boolean,
        foregroundPackage: String?,
        targetActivityStillRunning: Boolean = true,
    ): HandoffAction {
        val expected = _state.targetPackage
        if (!_state.hasSession || _state.kind.isDemo || expected.isNullOrBlank()) {
            if (_state.consecutiveExitMisses != 0) {
                _state = _state.copy(consecutiveExitMisses = 0)
            }
            return HandoffAction.None
        }
        if (!screenOn || !rootOrArtSeekAvailable) {
            if (_state.consecutiveExitMisses != 0) {
                _state = _state.copy(consecutiveExitMisses = 0)
            }
            return HandoffAction.None
        }
        if (foregroundPackage.isNullOrBlank() && targetActivityStillRunning) {
            return HandoffAction.None
        }

        val isExpected = foregroundPackage == expected
        val isCompanion = foregroundPackage == companionPackage
        val exitedThisTick = (!targetActivityStillRunning) || (!foregroundPackage.isNullOrBlank() && !isExpected && !isCompanion)

        if (!exitedThisTick) {
            if (_state.consecutiveExitMisses != 0) {
                _state = _state.copy(consecutiveExitMisses = 0)
            }
            return HandoffAction.None
        }

        val nextMisses = _state.consecutiveExitMisses + 1
        if (nextMisses >= exitMissThreshold) {
            val detail = foregroundPackage?.takeIf { it.isNotBlank() } ?: "target-activity-closed"
            _state = HandoffLifecycleState()
            return HandoffAction.StopProjection(
                sendStopHandoff = true,
                reason = HandoffStopReason.TARGET_APP_EXITED,
                detail = detail,
            )
        }

        _state = _state.copy(consecutiveExitMisses = nextMisses)
        return HandoffAction.None
    }

    /**
     * **Path 3**: Glasses reported status frame (e.g. temple long-press exit or ShakeSleep).
     * When actively projecting (and NOT paused by phone wake) past [glassesStatusGraceMs],
     * `!handoffActive` auto-stops phone collectors without echoing `STOP_PROJECTION`.
     */
    @Synchronized
    fun onGlassesStatus(
        handoffActive: Boolean,
        nowMs: Long,
        anyCollectorActive: Boolean = false,
    ): HandoffAction {
        if (_state.pausedByPhoneWake) return HandoffAction.None

        val isProjecting = _state.isActive || anyCollectorActive
        if (!isProjecting || handoffActive) return HandoffAction.None

        val elapsed = nowMs - _state.startedAtMs
        if (_state.startedAtMs > 0L && elapsed < glassesStatusGraceMs) {
            return HandoffAction.None
        }

        _state = HandoffLifecycleState()
        return HandoffAction.StopProjection(
            sendStopHandoff = false,
            reason = HandoffStopReason.GLASSES_EXITED,
        )
    }
}
