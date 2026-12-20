package com.rayneoorange.os.handoff

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class EarTouchDetectorTest {

    @Test
    fun firesOnUprightEarTouchWithStrongRisingRssiAndEnforcesCooldown() {
        val engine = EarTouchFusionEngine(cooldownMs = 2_500L)
        engine.thresholdDbm = -54

        // Phone held upright next to ear
        engine.onGravity(x = 1.5f, y = 8.4f, z = 2.1f)
        // RSSI rising as phone approaches glasses
        engine.onRssi(-64)
        engine.onRssi(-57)
        engine.onRssi(-50)

        // Proximity transitions FAR -> NEAR -> should trigger!
        assertTrue(engine.onProximity(distanceCm = 0.0f, maxRangeCm = 5.0f, nowMs = 1_000L))

        // Still held near -> must NOT re-fire
        assertFalse(engine.onProximity(distanceCm = 0.0f, maxRangeCm = 5.0f, nowMs = 1_500L))

        // Move away then immediately touch again inside 2500ms cooldown -> must NOT fire
        assertFalse(engine.onProximity(distanceCm = 5.0f, maxRangeCm = 5.0f, nowMs = 2_000L))
        assertFalse(engine.onProximity(distanceCm = 0.0f, maxRangeCm = 5.0f, nowMs = 2_600L))

        // After cooldown elapsed and re-armed via FAR -> NEAR -> fires again!
        assertFalse(engine.onProximity(distanceCm = 5.0f, maxRangeCm = 5.0f, nowMs = 3_600L))
        assertTrue(engine.onProximity(distanceCm = 0.0f, maxRangeCm = 5.0f, nowMs = 3_700L))
    }

    @Test
    fun rejectsFlatOnDeskUpsideDownPocketAndWeakRssi() {
        val engine = EarTouchFusionEngine()
        engine.thresholdDbm = -54
        engine.onRssi(-48)

        // 1. Flat on desk (|gz| >= 6.5) -> rejected
        engine.onGravity(x = 0.1f, y = 0.3f, z = 9.75f)
        assertFalse(engine.onProximity(0.0f, 5.0f, 1_000L))
        engine.onProximity(5.0f, 5.0f, 1_100L)

        // 2. Upside-down in pocket (gy < 0) -> rejected
        engine.onGravity(x = 0.4f, y = -8.6f, z = 1.2f)
        assertFalse(engine.onProximity(0.0f, 5.0f, 2_000L))
        engine.onProximity(5.0f, 5.0f, 2_100L)

        // 3. Upright posture, but RSSI too weak (-70 dBm) -> rejected
        val engineWeak = EarTouchFusionEngine()
        engineWeak.thresholdDbm = -54
        engineWeak.onGravity(x = 1.0f, y = 8.5f, z = 1.8f)
        engineWeak.onRssi(-74)
        engineWeak.onRssi(-70)
        assertFalse(engineWeak.onProximity(0.0f, 5.0f, 3_000L))
    }

    @Test
    fun calibratesEarTouchRssiThresholdWith3dBmMarginAndSafeClamp() {
        assertEquals(-51, EarTouchFusionEngine.calibrateRssiThreshold(-48))
        assertEquals(-57, EarTouchFusionEngine.calibrateRssiThreshold(-54))
        // Upper clamp at -35 dBm
        assertEquals(-35, EarTouchFusionEngine.calibrateRssiThreshold(-30))
        // Lower clamp at -80 dBm
        assertEquals(-80, EarTouchFusionEngine.calibrateRssiThreshold(-82))
    }
}
