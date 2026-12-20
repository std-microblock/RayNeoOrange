package com.rayneoorange.os.protocol

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class DiagJsonParserTest {

    @Test
    fun parsesRealFirmwareBootStatusKind3UnlimitedAndTrialPayloads() {
        // Exact JSON format emitted by `orange-firmware` `write_boot_status_json` (`0xF3 k=3`)
        val realUnlimitedJson =
            """{"os":"RayNeoOrange 0.3.1","profile":"UNLIMITED","left":0,"mpu":true,"radio_blob":true,"fast_ota":true,"analog":"OK","now":{"boot":14,"stage":9,"chip":10035,"pmu":123,"otav":0,"att":0},"last":{"reason":0}}"""

        val parsed = DiagJsonParser.parseBootStatus(realUnlimitedJson)
        assertNotNull(parsed)
        parsed!!
        assertEquals("RayNeoOrange 0.3.1", parsed.os)
        assertEquals("UNLIMITED", parsed.profile)
        assertEquals(0, parsed.trialRemainingSec)
        assertTrue(parsed.mpu)
        assertEquals(true, parsed.radioBlob)
        assertTrue(parsed.fastOta)
        assertEquals("OK", parsed.analog)
        assertEquals(14, parsed.nowBoot)
        assertEquals(9, parsed.nowStage)
        assertEquals(10035, parsed.nowChip)
        assertEquals(123, parsed.nowPmu)
        assertEquals(0, parsed.nowOtav)
        assertEquals(0, parsed.nowAtt)
        assertEquals(0, parsed.lastReason)
        assertEquals("MPU ON · OTA OK", parsed.guardBadgeText)
        assertEquals("UNLIMITED · Boot #14 · S9", parsed.bootMetaSummary)

        // Timed trial payload with MPU off, FastOTA off, and non-zero last reset reason
        val timedTrialJson =
            """{"os":"RayNeoOrange 0.3.0-trial","profile":"TRIAL TIMED","left":185,"mpu":0,"radio_blob":1,"fast_ota":false,"analog":"SAFE","now":{"boot":3,"stage":5},"last":{"reason":4}}"""
        val trial = DiagJsonParser.parseBootStatus(timedTrialJson)
        assertNotNull(trial)
        trial!!
        assertEquals("RayNeoOrange 0.3.0-trial", trial.os)
        assertEquals("TRIAL TIMED", trial.profile)
        assertEquals(185, trial.trialRemainingSec)
        assertFalse(trial.mpu)
        assertEquals(true, trial.radioBlob)
        assertFalse(trial.fastOta)
        assertEquals("SAFE", trial.analog)
        assertEquals(3, trial.nowBoot)
        assertEquals(5, trial.nowStage)
        assertEquals(4, trial.lastReason)
        assertEquals("MPU OFF · OTA OFF", trial.guardBadgeText)
        assertEquals("TRIAL TIMED (3m 05s) · Boot #3 · S5", trial.bootMetaSummary)
    }

    @Test
    fun parsesRealFirmwareLiveTelemetryKind5PayloadAndDisplayHelpers() {
        // Exact JSON format emitted by `orange-firmware` `write_telemetry_json` (`0xF3 k=5`)
        val realTelemetryJson =
            """{"up_ms":184520,"app":1,"page":1,"pwr":2,"crown":7,"bat_l":86,"bat_r":84,"mv":3982,"dist":"2.5m","disp_px":14,"temple_open":true,"lux":340,"imu_p":-4.2,"imu_r":1.3,"fps":59.8,"frame_us":14820,"gpu_hw":true,"gpu_id":613,"build_us":1120,"gpu_us":2450,"pack_us":680,"scan_us":8150,"gpu_draws":42,"font":true}"""

        val parsed = DiagJsonParser.parseLiveTelemetry(realTelemetryJson)
        assertNotNull(parsed)
        parsed!!
        assertEquals(184_520L, parsed.uptimeMs)
        assertEquals(1, parsed.app)
        assertEquals("3D 导航", parsed.activeAppLabel)
        assertEquals(2, parsed.powerState)
        assertEquals("亮屏", parsed.powerStateLabel)
        assertEquals(86, parsed.batteryLeftPct)
        assertEquals(84, parsed.batteryRightPct)
        assertEquals(3982, parsed.batteryMv)
        assertEquals("2.5m", parsed.distance)
        assertTrue(parsed.templeOpen)
        assertEquals(340, parsed.lux)
        assertEquals(-4.2, parsed.imuPitchDeg, 0.001)
        assertEquals(1.3, parsed.imuRollDeg, 0.001)
        assertEquals(59.8, parsed.fps, 0.001)
        assertTrue(parsed.gpuHw)
        assertEquals(1120L, parsed.buildUs)
        assertEquals(2450L, parsed.gpuUs)
        assertEquals(680L, parsed.packUs)
        assertEquals(8150L, parsed.scanUs)
        assertEquals(14820L, parsed.frameUs)
        assertEquals(42, parsed.gpuDraws)
        assertTrue(parsed.fontReady)

        assertEquals("3m 04s", parsed.uptimeFormatted)
        assertEquals("59.8 fps · HW GPU", parsed.fpsHeadline)
        assertEquals("B 1.1ms · P 680µs · S 8.2ms", parsed.gpuTimingBreakdown)
        assertEquals("TTF 已就绪", parsed.fontStatusLabel)
        assertEquals("P -4.2° · R 1.3°", parsed.poseHeadline)
        assertEquals("L 86% · R 84%", parsed.batteryHeadline)

        // Software fallback + Glance state + folded temple + ASCII font fallback
        val fallbackJson =
            """{"up_ms":45200,"app":2,"pwr":1,"bat_l":18,"bat_r":16,"mv":3590,"dist":"1.5m","temple_open":false,"lux":12,"imu_p":12.5,"imu_r":-0.8,"fps":24.0,"gpu_hw":false,"build_us":450,"pack_us":220,"scan_us":15200,"font":false}"""
        val sw = DiagJsonParser.parseLiveTelemetry(fallbackJson)
        assertNotNull(sw)
        sw!!
        assertEquals("阅读", sw.activeAppLabel)
        assertEquals("Glance", sw.powerStateLabel)
        assertFalse(sw.templeOpen)
        assertFalse(sw.gpuHw)
        assertFalse(sw.fontReady)
        assertEquals("24.0 fps · SW", sw.fpsHeadline)
        assertEquals("ASCII 回退", sw.fontStatusLabel)
        assertEquals("45s", sw.uptimeFormatted)
    }

    @Test
    fun rejectsMalformedEmptyAndCrossKindPayloadsGracefully() {
        assertNull(DiagJsonParser.parseBootStatus(""))
        assertNull(DiagJsonParser.parseBootStatus("   "))
        assertNull(DiagJsonParser.parseBootStatus("not json"))
        assertNull(DiagJsonParser.parseBootStatus("{}"))
        assertNull(DiagJsonParser.parseBootStatus("""{"ok":0,"err":"not_mux_10813"}"""))

        assertNull(DiagJsonParser.parseLiveTelemetry(""))
        assertNull(DiagJsonParser.parseLiveTelemetry("not json"))
        assertNull(DiagJsonParser.parseLiveTelemetry("{}"))
        assertNull(DiagJsonParser.parseLiveTelemetry("""{"ok":1}"""))

        // Cross-kind safety: BootStatus payload must not parse as LiveTelemetry and vice versa
        val bootJson =
            """{"os":"RayNeoOrange 0.3.1","profile":"UNLIMITED","mpu":true,"fast_ota":true,"analog":"OK","now":{"boot":5,"stage":9},"last":{"reason":0}}"""
        val telemetryJson =
            """{"up_ms":10000,"app":0,"pwr":2,"bat_l":90,"bat_r":90,"mv":4050,"dist":"2.5m","temple_open":true,"lux":200,"imu_p":0.0,"imu_r":0.0,"fps":60.0,"gpu_hw":true,"build_us":800,"pack_us":500,"scan_us":7000,"font":true}"""

        assertNull(DiagJsonParser.parseLiveTelemetry(bootJson))
        assertNull(DiagJsonParser.parseBootStatus(telemetryJson))
    }

    @Test
    fun formattingHelpersHandleEdgeDurations() {
        assertEquals("0µs", DiagJsonParser.formatDurationUs(0))
        assertEquals("999µs", DiagJsonParser.formatDurationUs(999))
        assertEquals("1.0ms", DiagJsonParser.formatDurationUs(1_000))
        assertEquals("12.4ms", DiagJsonParser.formatDurationUs(12_380))

        assertEquals("0s", DiagJsonParser.formatUptime(0))
        assertEquals("59s", DiagJsonParser.formatUptime(59_999))
        assertEquals("1m 00s", DiagJsonParser.formatUptime(60_000))
        assertEquals("1h 05m", DiagJsonParser.formatUptime(3_905_000))
    }
}
