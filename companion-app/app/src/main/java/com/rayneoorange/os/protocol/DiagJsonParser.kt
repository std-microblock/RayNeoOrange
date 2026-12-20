package com.rayneoorange.os.protocol

import org.json.JSONObject
import java.util.Locale

/**
 * Structured representation of `0xF3 kind=3` (`BootStatus`) emitted by `orange-firmware`.
 *
 * Firmware schema (`crates/orange-firmware/src/main.rs`):
 * `{"os":"...","profile":"UNLIMITED","left":0,"mpu":true,"radio_blob":true,"fast_ota":true,"analog":"OK","now":{"boot":12,"stage":9,"chip":10035,"pmu":123,"otav":0,"att":0},"last":{"reason":0}}`
 */
data class ParsedBootStatus(
    val os: String,
    val profile: String,
    val trialRemainingSec: Int = 0,
    val mpu: Boolean,
    val radioBlob: Boolean? = null,
    val fastOta: Boolean,
    val analog: String,
    val nowBoot: Int,
    val nowStage: Int,
    val nowChip: Int? = null,
    val nowPmu: Int? = null,
    val nowOtav: Int? = null,
    val nowAtt: Int? = null,
    val lastReason: Int,
    val rawJson: String = "",
) {
    val guardBadgeText: String
        get() = "MPU ${if (mpu) "ON" else "OFF"} · OTA ${if (fastOta) "OK" else "OFF"}"

    val bootMetaSummary: String
        get() = buildString {
            append(profile.ifBlank { "--" })
            if (trialRemainingSec > 0) {
                append(" (")
                append(DiagJsonParser.formatUptime(trialRemainingSec * 1000L))
                append(")")
            }
            append(" · Boot #")
            append(nowBoot)
            append(" · S")
            append(nowStage)
        }
}

/**
 * Structured representation of `0xF3 kind=5` (`LiveTelemetry`) emitted by `orange-firmware`.
 *
 * Firmware schema (`crates/orange-firmware/src/main.rs`):
 * `{"up_ms":...,"app":0,"page":0,"pwr":2,"crown":0,"bat_l":86,"bat_r":84,"mv":3980,"dist":"2.5m","disp_px":14,"temple_open":true,"lux":320,"imu_p":-4.2,"imu_r":1.3,"fps":59.8,"frame_us":14820,"gpu_hw":true,"gpu_id":613,"build_us":1120,"gpu_us":2450,"pack_us":680,"scan_us":8150,"gpu_draws":42,"font":true}`
 */
data class ParsedLiveTelemetry(
    val uptimeMs: Long,
    val app: Int,
    val powerState: Int,
    val batteryLeftPct: Int,
    val batteryRightPct: Int,
    val batteryMv: Int,
    val distance: String,
    val templeOpen: Boolean,
    val lux: Int,
    val imuPitchDeg: Double,
    val imuRollDeg: Double,
    val fps: Double,
    val gpuHw: Boolean,
    val buildUs: Long,
    val gpuUs: Long = 0L,
    val packUs: Long,
    val scanUs: Long,
    val frameUs: Long = 0L,
    val gpuDraws: Int = 0,
    val fontReady: Boolean,
    val rawJson: String = "",
) {
    val activeAppLabel: String
        get() = OrangeProtocol.GlassesStatus(activeApp = app).activeAppLabel

    val powerStateLabel: String
        get() = when (powerState) {
            0 -> "熄屏"
            1 -> "Glance"
            2 -> "亮屏"
            else -> "P$powerState"
        }

    val uptimeFormatted: String
        get() = DiagJsonParser.formatUptime(uptimeMs)

    val fpsHeadline: String
        get() = String.format(Locale.US, "%.1f fps · %s", fps, if (gpuHw) "HW GPU" else "SW")

    val gpuTimingBreakdown: String
        get() = "B ${DiagJsonParser.formatDurationUs(buildUs)} · " +
            "P ${DiagJsonParser.formatDurationUs(packUs)} · " +
            "S ${DiagJsonParser.formatDurationUs(scanUs)}"

    val fontStatusLabel: String
        get() = if (fontReady) "TTF 已就绪" else "ASCII 回退"

    val poseHeadline: String
        get() = String.format(Locale.US, "P %.1f° · R %.1f°", imuPitchDeg, imuRollDeg)

    val batteryHeadline: String
        get() = "L ${batteryLeftPct}% · R ${batteryRightPct}%"
}

/**
 * Pure JVM-testable parser for `0xF3` diagnostic JSON responses (`k=3` BootStatus & `k=5` LiveTelemetry).
 * Never throws on malformed, partial, or unrelated JSON payloads.
 */
object DiagJsonParser {

    fun parseBootStatus(jsonText: String): ParsedBootStatus? {
        val trimmed = jsonText.trim()
        if (trimmed.isEmpty() || !trimmed.startsWith("{")) return null
        val obj = runCatching { JSONObject(trimmed) }.getOrNull() ?: return null

        val hasBootKeys = obj.has("os") || obj.has("profile") || obj.has("now") ||
            (obj.has("mpu") && obj.has("fast_ota"))
        if (!hasBootKeys) return null

        val nowObj = obj.optJSONObject("now")
        val lastObj = obj.optJSONObject("last")

        val os = obj.optString("os", "").trim()
        val profile = obj.optString("profile", "").trim()
        val analog = obj.optString("analog", "").trim()

        return ParsedBootStatus(
            os = os,
            profile = profile,
            trialRemainingSec = obj.optInt("left", 0).coerceAtLeast(0),
            mpu = optBoolFlexible(obj, "mpu", default = false),
            radioBlob = if (obj.has("radio_blob")) optBoolFlexible(obj, "radio_blob", default = false) else null,
            fastOta = optBoolFlexible(obj, "fast_ota", default = false),
            analog = analog,
            nowBoot = nowObj?.optInt("boot", 0) ?: 0,
            nowStage = nowObj?.optInt("stage", 0) ?: 0,
            nowChip = nowObj?.takeIf { it.has("chip") }?.optInt("chip"),
            nowPmu = nowObj?.takeIf { it.has("pmu") }?.optInt("pmu"),
            nowOtav = nowObj?.takeIf { it.has("otav") }?.optInt("otav"),
            nowAtt = nowObj?.takeIf { it.has("att") }?.optInt("att"),
            lastReason = lastObj?.optInt("reason", 0) ?: 0,
            rawJson = trimmed,
        )
    }

    fun parseLiveTelemetry(jsonText: String): ParsedLiveTelemetry? {
        val trimmed = jsonText.trim()
        if (trimmed.isEmpty() || !trimmed.startsWith("{")) return null
        val obj = runCatching { JSONObject(trimmed) }.getOrNull() ?: return null

        val hasTelemetryKeys = obj.has("up_ms") || obj.has("bat_l") || obj.has("fps") ||
            obj.has("build_us") || obj.has("mv") || obj.has("gpu_hw")
        if (!hasTelemetryKeys) return null

        return ParsedLiveTelemetry(
            uptimeMs = obj.optLong("up_ms", 0L).coerceAtLeast(0L),
            app = obj.optInt("app", 0),
            powerState = obj.optInt("pwr", 0),
            batteryLeftPct = obj.optInt("bat_l", obj.optInt("bat_left", 0)).coerceIn(0, 100),
            batteryRightPct = obj.optInt("bat_r", obj.optInt("bat_right", 0)).coerceIn(0, 100),
            batteryMv = obj.optInt("mv", 0).coerceAtLeast(0),
            distance = obj.optString("dist", "").trim(),
            templeOpen = optBoolFlexible(obj, "temple_open", default = true),
            lux = obj.optInt("lux", 0).coerceAtLeast(0),
            imuPitchDeg = optFiniteDouble(obj, "imu_p", 0.0),
            imuRollDeg = optFiniteDouble(obj, "imu_r", 0.0),
            fps = optFiniteDouble(obj, "fps", 0.0).coerceAtLeast(0.0),
            gpuHw = optBoolFlexible(obj, "gpu_hw", default = false),
            buildUs = obj.optLong("build_us", 0L).coerceAtLeast(0L),
            gpuUs = obj.optLong("gpu_us", 0L).coerceAtLeast(0L),
            packUs = obj.optLong("pack_us", 0L).coerceAtLeast(0L),
            scanUs = obj.optLong("scan_us", 0L).coerceAtLeast(0L),
            frameUs = obj.optLong("frame_us", 0L).coerceAtLeast(0L),
            gpuDraws = obj.optInt("gpu_draws", 0).coerceAtLeast(0),
            fontReady = optBoolFlexible(obj, "font", default = false),
            rawJson = trimmed,
        )
    }

    fun formatDurationUs(us: Long): String {
        val safe = us.coerceAtLeast(0L)
        return if (safe >= 1_000L) {
            String.format(Locale.US, "%.1fms", safe / 1000.0)
        } else {
            "${safe}µs"
        }
    }

    fun formatUptime(upMs: Long): String {
        val totalSec = (upMs.coerceAtLeast(0L)) / 1000L
        val hours = totalSec / 3600L
        val minutes = (totalSec % 3600L) / 60L
        val seconds = totalSec % 60L
        return when {
            hours > 0L -> String.format(Locale.US, "%dh %02dm", hours, minutes)
            minutes > 0L -> String.format(Locale.US, "%dm %02ds", minutes, seconds)
            else -> "${seconds}s"
        }
    }

    private fun optBoolFlexible(obj: JSONObject, key: String, default: Boolean): Boolean {
        if (!obj.has(key) || obj.isNull(key)) return default
        return when (val v = obj.opt(key)) {
            is Boolean -> v
            is Number -> v.toInt() != 0
            is String -> when (v.trim().lowercase(Locale.US)) {
                "1", "true", "yes", "on", "ok" -> true
                "0", "false", "no", "off" -> false
                else -> default
            }
            else -> default
        }
    }

    private fun optFiniteDouble(obj: JSONObject, key: String, default: Double): Double {
        if (!obj.has(key) || obj.isNull(key)) return default
        val value = obj.optDouble(key, default)
        return if (value.isNaN() || value.isInfinite()) default else value
    }
}
