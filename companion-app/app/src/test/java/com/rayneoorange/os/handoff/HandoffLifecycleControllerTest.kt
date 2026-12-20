package com.rayneoorange.os.handoff

import com.rayneoorange.os.protocol.OrangeProtocol
import com.rayneoorange.os.root.RootPowerController
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class HandoffLifecycleControllerTest {

    @Test
    fun path1ScreenOnPausesAfter1200msGraceDeduplicatesUserPresentAndSupportsResume() {
        val ctrl = HandoffLifecycleController()
        ctrl.onProjectionStarted(
            kind = ProjectionKind.NAV_LIVE,
            nowMs = 10_000L,
            targetPackage = RootPowerController.PKG_AMAP,
        )
        assertTrue(ctrl.state.isActive)
        assertFalse(ctrl.state.pausedByPhoneWake)

        // Inside 1.2s grace window (400ms & 1199ms) -> must ignore so Root sleep command never bounces
        assertEquals(HandoffAction.None, ctrl.onPhoneWakeEvent(nowMs = 10_400L))
        assertEquals(HandoffAction.None, ctrl.onPhoneWakeEvent(nowMs = 11_199L))
        assertTrue(ctrl.state.isActive)
        assertFalse(ctrl.state.pausedByPhoneWake)

        // At 1200ms post-handoff -> pauses projection cleanly
        val pauseAction = ctrl.onPhoneWakeEvent(nowMs = 11_200L)
        assertEquals(HandoffAction.PauseByPhoneWake(ProjectionKind.NAV_LIVE), pauseAction)
        assertFalse(ctrl.state.isActive)
        assertTrue(ctrl.state.pausedByPhoneWake)
        assertTrue(ctrl.state.hasSession)
        assertEquals("流转已暂停", ctrl.state.label)

        // Follow-up ACTION_USER_PRESENT right after ACTION_SCREEN_ON -> no duplicate PAUSE_BY_PHONE_WAKE
        assertEquals(HandoffAction.None, ctrl.onPhoneWakeEvent(nowMs = 11_500L))

        // User taps [恢复流转] -> restores active state & refreshes 1.2s grace window
        val resumeAction = ctrl.onResumeRequested(nowMs = 20_000L)
        assertEquals(
            HandoffAction.ResumeProjection(ProjectionKind.NAV_LIVE, RootPowerController.PKG_AMAP),
            resumeAction,
        )
        assertTrue(ctrl.state.isActive)
        assertFalse(ctrl.state.pausedByPhoneWake)
        assertEquals(HandoffAction.None, ctrl.onPhoneWakeEvent(nowMs = 20_500L))
        assertEquals(
            HandoffAction.PauseByPhoneWake(ProjectionKind.NAV_LIVE),
            ctrl.onPhoneWakeEvent(nowMs = 21_300L),
        )
    }

    @Test
    fun path2aNotificationShadeStopClearsActiveAndPausedSessions() {
        val ctrl = HandoffLifecycleController()
        ctrl.onProjectionStarted(ProjectionKind.MUSIC_DEMO, nowMs = 1_000L)
        assertEquals(
            HandoffAction.PauseByPhoneWake(ProjectionKind.MUSIC_DEMO),
            ctrl.onPhoneWakeEvent(nowMs = 3_000L),
        )
        assertTrue(ctrl.state.pausedByPhoneWake)

        val stopAction = ctrl.onNotificationOrUserStop(sendStopHandoff = true)
        assertEquals(
            HandoffAction.StopProjection(
                sendStopHandoff = true,
                reason = HandoffStopReason.USER_OR_NOTIFICATION,
            ),
            stopAction,
        )
        assertFalse(ctrl.state.isActive)
        assertFalse(ctrl.state.pausedByPhoneWake)
        assertFalse(ctrl.state.hasSession)
        assertEquals(ProjectionKind.NONE, ctrl.state.kind)
    }

    @Test
    fun path2bTargetAppExitAutoStopsAfterTwoConsecutiveChecksWhenScreenOnAndRootReady() {
        val ctrl = HandoffLifecycleController()
        ctrl.onProjectionStarted(
            kind = ProjectionKind.NAV_LIVE,
            nowMs = 1_000L,
            targetPackage = RootPowerController.PKG_AMAP,
        )

        // Screen OFF -> must be a no-op even if foreground reports Home
        assertEquals(
            HandoffAction.None,
            ctrl.onTargetAppWatchTick(
                screenOn = false,
                rootOrArtSeekAvailable = true,
                foregroundPackage = "com.miui.home",
            ),
        )

        // Screen ON but Root/ArtSeek unavailable -> graceful no-op
        assertEquals(
            HandoffAction.None,
            ctrl.onTargetAppWatchTick(
                screenOn = true,
                rootOrArtSeekAvailable = false,
                foregroundPackage = "com.miui.home",
            ),
        )
        assertEquals(0, ctrl.state.consecutiveExitMisses)

        // 1st miss -> increments counter to 1, does not stop yet
        assertEquals(
            HandoffAction.None,
            ctrl.onTargetAppWatchTick(
                screenOn = true,
                rootOrArtSeekAvailable = true,
                foregroundPackage = "com.miui.home",
            ),
        )
        assertEquals(1, ctrl.state.consecutiveExitMisses)

        // Companion app in foreground (user opening RayNeoOrange to inspect/resume) -> resets miss counter
        assertEquals(
            HandoffAction.None,
            ctrl.onTargetAppWatchTick(
                screenOn = true,
                rootOrArtSeekAvailable = true,
                foregroundPackage = RootPowerController.PKG_ORANGE_OS,
            ),
        )
        assertEquals(0, ctrl.state.consecutiveExitMisses)

        // 2 consecutive misses switching to Home / WeChat -> auto-stops projection!
        assertEquals(
            HandoffAction.None,
            ctrl.onTargetAppWatchTick(
                screenOn = true,
                rootOrArtSeekAvailable = true,
                foregroundPackage = "com.miui.home",
            ),
        )
        val stop = ctrl.onTargetAppWatchTick(
            screenOn = true,
            rootOrArtSeekAvailable = true,
            foregroundPackage = "com.tencent.mm",
        )
        assertEquals(
            HandoffAction.StopProjection(
                sendStopHandoff = true,
                reason = HandoffStopReason.TARGET_APP_EXITED,
                detail = "com.tencent.mm",
            ),
            stop,
        )
        assertFalse(ctrl.state.hasSession)
    }

    @Test
    fun path2bIsStrictNoOpInDemoModeAndHandlesQqMusicExitWhilePaused() {
        // 1. Demo mode must NEVER auto-stop from target app watcher
        val demoCtrl = HandoffLifecycleController()
        demoCtrl.onProjectionStarted(
            kind = ProjectionKind.NAV_DEMO,
            nowMs = 1_000L,
            targetPackage = RootPowerController.PKG_AMAP,
        )
        repeat(5) {
            assertEquals(
                HandoffAction.None,
                demoCtrl.onTargetAppWatchTick(
                    screenOn = true,
                    rootOrArtSeekAvailable = true,
                    foregroundPackage = "com.miui.home",
                    targetActivityStillRunning = false,
                ),
            )
        }
        assertTrue(demoCtrl.state.isActive)

        // 2. Live QQ Music paused by phone wake -> user closes QQ Music -> stops cleanly after 2 checks
        val musicCtrl = HandoffLifecycleController()
        musicCtrl.onProjectionStarted(
            kind = ProjectionKind.MUSIC_LIVE,
            nowMs = 1_000L,
            targetPackage = RootPowerController.PKG_QQ_MUSIC,
        )
        assertEquals(
            HandoffAction.PauseByPhoneWake(ProjectionKind.MUSIC_LIVE),
            musicCtrl.onPhoneWakeEvent(nowMs = 3_000L),
        )
        assertEquals(
            HandoffAction.None,
            musicCtrl.onTargetAppWatchTick(
                screenOn = true,
                rootOrArtSeekAvailable = true,
                foregroundPackage = null,
                targetActivityStillRunning = false,
            ),
        )
        val stop = musicCtrl.onTargetAppWatchTick(
            screenOn = true,
            rootOrArtSeekAvailable = true,
            foregroundPackage = null,
            targetActivityStillRunning = false,
        )
        assertEquals(
            HandoffAction.StopProjection(
                sendStopHandoff = true,
                reason = HandoffStopReason.TARGET_APP_EXITED,
                detail = "target-activity-closed",
            ),
            stop,
        )
        assertFalse(musicCtrl.state.hasSession)
    }

    @Test
    fun path3GlassesExitAutoStopsActiveProjectionWithoutEchoAndPreservesPhoneWakePause() {
        val ctrl = HandoffLifecycleController()
        ctrl.onProjectionStarted(ProjectionKind.NAV_DEMO, nowMs = 5_000L)

        // Inside 1.5s startup grace -> ignored
        assertEquals(
            HandoffAction.None,
            ctrl.onGlassesStatus(handoffActive = false, nowMs = 6_000L, anyCollectorActive = true),
        )

        // Past 1.5s grace -> glasses long-press / ShakeSleep (!handoffActive) stops phone cleanly without echoing STOP_PROJECTION
        val stop = ctrl.onGlassesStatus(handoffActive = false, nowMs = 7_000L, anyCollectorActive = true)
        assertEquals(
            HandoffAction.StopProjection(
                sendStopHandoff = false,
                reason = HandoffStopReason.GLASSES_EXITED,
            ),
            stop,
        )
        assertFalse(ctrl.state.hasSession)

        // When paused by phone wake (Path 1), glasses reporting !handoffActive MUST NOT clear the paused banner
        ctrl.onProjectionStarted(ProjectionKind.MUSIC_DEMO, nowMs = 10_000L)
        assertEquals(
            HandoffAction.PauseByPhoneWake(ProjectionKind.MUSIC_DEMO),
            ctrl.onPhoneWakeEvent(nowMs = 12_000L),
        )
        assertEquals(
            HandoffAction.None,
            ctrl.onGlassesStatus(handoffActive = false, nowMs = 15_000L, anyCollectorActive = false),
        )
        assertTrue(ctrl.state.pausedByPhoneWake)
    }

    @Test
    fun notificationFormatterProducesClearChineseSummaryForEveryState() {
        val gsConnected = OrangeProtocol.GlassesStatus(batLeft = 88, batRight = 85, handoffActive = false)
        val navSummary = OrangeProtocol.NavSummary(
            maneuver = OrangeProtocol.Maneuver.TURN_RIGHT,
            distToTurnM = 185,
            remainingM = 1_200,
            remainingMin = 3,
            nearJunction = false,
            mode = OrangeProtocol.NavDisplayMode.IMMERSIVE_3D,
            roadName = "复兴中路",
            etaText = "约 3 分钟到达",
        )
        val musicMeta = OrangeProtocol.MusicMeta(
            playing = true,
            volumePct = 70,
            durationMs = 269_000,
            positionMs = 31_600,
            title = "晴天",
            artist = "周杰伦",
        )

        assertEquals(
            "正在流转：3D 导航 · 复兴中路",
            HandoffLifecycleController.formatNotificationText(
                connected = true,
                connecting = false,
                scanning = false,
                state = HandoffLifecycleState(kind = ProjectionKind.NAV_LIVE),
                glassesStatus = gsConnected.copy(handoffActive = true),
                navSummary = navSummary,
                musicMeta = null,
                activeBookTitle = null,
            ),
        )

        assertEquals(
            "正在流转：QQ 音乐 · 晴天",
            HandoffLifecycleController.formatNotificationText(
                connected = true,
                connecting = false,
                scanning = false,
                state = HandoffLifecycleState(kind = ProjectionKind.MUSIC_DEMO),
                glassesStatus = gsConnected.copy(handoffActive = true),
                navSummary = null,
                musicMeta = musicMeta,
                activeBookTitle = null,
            ),
        )

        assertEquals(
            "流转已暂停",
            HandoffLifecycleController.formatNotificationText(
                connected = true,
                connecting = false,
                scanning = false,
                state = HandoffLifecycleState(kind = ProjectionKind.NAV_LIVE, pausedByPhoneWake = true),
                glassesStatus = gsConnected,
                navSummary = navSummary,
                musicMeta = null,
                activeBookTitle = null,
            ),
        )

        assertEquals(
            "L 88% · R 85%  |  待机中",
            HandoffLifecycleController.formatNotificationText(
                connected = true,
                connecting = false,
                scanning = false,
                state = HandoffLifecycleState(),
                glassesStatus = gsConnected,
                navSummary = null,
                musicMeta = null,
                activeBookTitle = null,
            ),
        )
    }

    @Test
    fun userPauseFromOverlayImmediatelyPausesWithoutGraceAndSupportsResume() {
        val ctrl = HandoffLifecycleController()

        // Idle state -> no-op
        assertEquals(HandoffAction.None, ctrl.onUserPauseRequested())

        // Start projection at t=10_000ms and immediately tap Pause on floating orb (0ms elapsed!)
        ctrl.onProjectionStarted(
            kind = ProjectionKind.MUSIC_LIVE,
            nowMs = 10_000L,
            targetPackage = RootPowerController.PKG_QQ_MUSIC,
        )
        val pauseAction = ctrl.onUserPauseRequested()
        assertEquals(HandoffAction.PauseByPhoneWake(ProjectionKind.MUSIC_LIVE), pauseAction)
        assertFalse(ctrl.state.isActive)
        assertTrue(ctrl.state.pausedByPhoneWake)
        assertTrue(ctrl.state.hasSession)
        assertEquals("流转已暂停", ctrl.state.label)
        assertEquals(RootPowerController.PKG_QQ_MUSIC, ctrl.state.targetPackage)

        // Duplicate pause while already paused -> no-op
        assertEquals(HandoffAction.None, ctrl.onUserPauseRequested())

        // Resume restores MUSIC_LIVE and target package cleanly
        val resumeAction = ctrl.onResumeRequested(nowMs = 15_000L)
        assertEquals(
            HandoffAction.ResumeProjection(ProjectionKind.MUSIC_LIVE, RootPowerController.PKG_QQ_MUSIC),
            resumeAction,
        )
        assertTrue(ctrl.state.isActive)
        assertFalse(ctrl.state.pausedByPhoneWake)
    }
}
