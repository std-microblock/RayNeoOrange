package com.rayneoorange.os.handoff

import android.content.Context
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.os.Build
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlin.math.abs

data class EarTouchTelemetry(
    val enabled: Boolean = false,
    val proximityNear: Boolean = false,
    val proximityCm: Float = 5f,
    val gravityX: Float = 0f,
    val gravityY: Float = 0f,
    val gravityZ: Float = 9.8f,
    val postureUpright: Boolean = false,
    val rawRssiDbm: Int = -100,
    val emaRssiDbm: Float = -100f,
    val rssiRisingOrClose: Boolean = false,
    val thresholdDbm: Int = -54,
    val lastTriggerMs: Long = 0L,
    val triggerCount: Int = 0,
    val lastRejectReason: String = "待机",
)

/**
 * Pure, deterministic multi-sensor fusion state machine for **Ear-Touch Handoff (贴耳流转)**.
 *
 * Trigger requires ALL four gates simultaneously:
 * 1. Proximity transitions to NEAR (`distance < maxRange && distance <= 2.0f`)
 * 2. Upright phone-to-ear gravity orientation (`gravityY > 5.5 && |gravityZ| < 6.5`),
 *    rejecting flat-on-desk (`|gz| >= 6.5`) and upside-down-in-pocket (`gy < 0`)
 * 3. BLE RSSI EMA `>= thresholdDbm` (default `-54 dBm`) with rising trend (or ultra-close margin)
 * 4. Cooldown (`2500 ms`) elapsed since last trigger and proximity returned to FAR since last fire
 */
class EarTouchFusionEngine(
    private val cooldownMs: Long = 2_500L,
    private val emaAlpha: Float = 0.35f,
) {
    companion object {
        const val CALIBRATION_MARGIN_DBM: Int = 3
        const val MIN_CALIBRATED_THRESHOLD_DBM: Int = -80
        const val MAX_CALIBRATED_THRESHOLD_DBM: Int = -35

        /**
         * Computes a safe Ear-Touch RSSI trigger threshold from a live near-ear measurement:
         * `(currentRssiDbm - 3).coerceIn(-80, -35)`.
         */
        fun calibrateRssiThreshold(currentRssiDbm: Int): Int =
            (currentRssiDbm - CALIBRATION_MARGIN_DBM).coerceIn(
                MIN_CALIBRATED_THRESHOLD_DBM,
                MAX_CALIBRATED_THRESHOLD_DBM,
            )
    }
    private var proximityNear = false
    private var proximityCm = 5f
    private var armedAfterFar = true

    private var gx = 0f
    private var gy = 0f
    private var gz = 9.8f

    private var hasRssi = false
    private var rawRssi = -100
    private var prevEmaRssi = -100f
    private var emaRssi = -100f

    private var lastTriggerMs = -10_000L
    private var triggerCount = 0
    private var lastRejectReason = "待机"

    var thresholdDbm: Int = -54

    fun onGravity(x: Float, y: Float, z: Float) {
        gx = x
        gy = y
        gz = z
    }

    fun onRssi(rssiDbm: Int) {
        rawRssi = rssiDbm
        if (!hasRssi || rssiDbm <= -99) {
            emaRssi = rssiDbm.toFloat()
            prevEmaRssi = emaRssi
            hasRssi = rssiDbm > -99
        } else {
            prevEmaRssi = emaRssi
            emaRssi = emaAlpha * rssiDbm + (1f - emaAlpha) * emaRssi
        }
    }

    /**
     * Feeds a proximity sensor reading at [nowMs] and returns `true` iff an Ear-Touch Handoff
     * should fire on this transition.
     */
    fun onProximity(distanceCm: Float, maxRangeCm: Float, nowMs: Long): Boolean {
        proximityCm = distanceCm
        val near = distanceCm < maxRangeCm && distanceCm <= 2.0f
        val becameNear = !proximityNear && near
        proximityNear = near

        if (!near) {
            armedAfterFar = true
            lastRejectReason = "远离中"
            return false
        }

        if (!becameNear && !armedAfterFar) {
            return false
        }

        return evaluateTrigger(nowMs)
    }

    /**
     * Re-evaluates trigger if proximity is already held NEAR and RSSI/posture just arrived.
     */
    fun evaluateIfNear(nowMs: Long): Boolean {
        if (!proximityNear || !armedAfterFar) return false
        return evaluateTrigger(nowMs)
    }

    private fun evaluateTrigger(nowMs: Long): Boolean {
        if (!isPostureUpright()) {
            lastRejectReason = if (gy < -2.0f) {
                "拦截: 倒置/口袋姿态 (gy=%.1f)".format(gy)
            } else {
                "拦截: 非贴耳姿态 (gy=%.1f, gz=%.1f)".format(gy, gz)
            }
            return false
        }

        val rssiOk = isRssiQualified()
        if (!rssiOk) {
            lastRejectReason = "拦截: BLE 信号不足 (EMA=%.1f < %d dBm)".format(emaRssi, thresholdDbm)
            return false
        }

        if (nowMs - lastTriggerMs < cooldownMs) {
            lastRejectReason = "拦截: 冷却中 (${cooldownMs - (nowMs - lastTriggerMs)}ms)"
            return false
        }

        lastTriggerMs = nowMs
        armedAfterFar = false
        triggerCount++
        lastRejectReason = "已触发贴耳流转 #$triggerCount"
        return true
    }

    fun isPostureUpright(): Boolean =
        gy > 5.5f && abs(gy) > 5.5f && abs(gz) < 6.5f

    fun isRssiQualified(): Boolean {
        if (!hasRssi) return false
        val meetsThreshold = emaRssi >= thresholdDbm.toFloat() || rawRssi >= thresholdDbm
        if (!meetsThreshold) return false
        // Rising trend OR already very close (>= threshold + 3 dBm)
        val rising = (emaRssi >= prevEmaRssi - 0.8f) || (rawRssi >= emaRssi - 1.5f)
        val ultraClose = emaRssi >= (thresholdDbm + 3).toFloat()
        return rising || ultraClose
    }

    fun snapshot(enabled: Boolean): EarTouchTelemetry = EarTouchTelemetry(
        enabled = enabled,
        proximityNear = proximityNear,
        proximityCm = proximityCm,
        gravityX = gx,
        gravityY = gy,
        gravityZ = gz,
        postureUpright = isPostureUpright(),
        rawRssiDbm = rawRssi,
        emaRssiDbm = emaRssi,
        rssiRisingOrClose = isRssiQualified(),
        thresholdDbm = thresholdDbm,
        lastTriggerMs = if (lastTriggerMs < 0) 0L else lastTriggerMs,
        triggerCount = triggerCount,
        lastRejectReason = lastRejectReason,
    )
}

/**
 * Android sensor manager wrapper around [EarTouchFusionEngine] that listens to Proximity,
 * Gravity (fallback Accelerometer), and BLE RSSI, providing haptic feedback on trigger.
 */
class EarTouchDetector(
    private val context: Context,
    private val rssiFlow: StateFlow<Int>,
    private val scope: CoroutineScope,
    private val onHandoffTriggered: suspend () -> Unit,
    private val onLog: (String) -> Unit = {},
) : SensorEventListener {

    private val sensorManager = context.getSystemService(SensorManager::class.java)
    private val proximitySensor: Sensor? = sensorManager?.getDefaultSensor(Sensor.TYPE_PROXIMITY)
    private val gravitySensor: Sensor? = sensorManager?.getDefaultSensor(Sensor.TYPE_GRAVITY)
    private val accelSensor: Sensor? = sensorManager?.getDefaultSensor(Sensor.TYPE_ACCELEROMETER)

    private val engine = EarTouchFusionEngine()
    private val _telemetry = MutableStateFlow(engine.snapshot(enabled = false))
    val telemetry: StateFlow<EarTouchTelemetry> = _telemetry.asStateFlow()

    private var running = false
    private var rssiJob: Job? = null
    private var lpGx = 0f
    private var lpGy = 0f
    private var lpGz = 9.8f

    fun setThresholdDbm(dbm: Int) {
        engine.thresholdDbm = dbm
        _telemetry.value = engine.snapshot(running)
    }

    fun start(thresholdDbm: Int) {
        engine.thresholdDbm = thresholdDbm
        if (running) {
            _telemetry.value = engine.snapshot(true)
            return
        }
        running = true
        proximitySensor?.let {
            sensorManager?.registerListener(this, it, SensorManager.SENSOR_DELAY_FASTEST)
        }
        val postureSensor = gravitySensor ?: accelSensor
        postureSensor?.let {
            sensorManager?.registerListener(this, it, SensorManager.SENSOR_DELAY_UI)
        }

        rssiJob?.cancel()
        rssiJob = scope.launch(Dispatchers.Default) {
            rssiFlow.collect { rssi ->
                engine.onRssi(rssi)
                val fired = engine.evaluateIfNear(System.currentTimeMillis())
                _telemetry.value = engine.snapshot(running)
                if (fired) {
                    fireHandoff("SensorFusion(RSSI)")
                }
            }
        }
        _telemetry.value = engine.snapshot(true)
        onLog("[Handoff] 贴耳流转检测已开启 (阈值 ${thresholdDbm} dBm, proximity=${proximitySensor != null}, gravity=${gravitySensor != null})")
    }

    fun stop() {
        if (!running) return
        running = false
        sensorManager?.unregisterListener(this)
        rssiJob?.cancel()
        rssiJob = null
        _telemetry.value = engine.snapshot(false)
        onLog("[Handoff] 贴耳流转检测已关闭")
    }

    fun vibrateConfirmation() {
        runCatching {
            val effect = VibrationEffect.createWaveform(longArrayOf(0, 35, 50, 25), intArrayOf(0, 180, 0, 120), -1)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                val vm = context.getSystemService(VibratorManager::class.java)
                vm?.defaultVibrator?.vibrate(effect)
            } else {
                @Suppress("DEPRECATION")
                val v = context.getSystemService(Vibrator::class.java)
                v?.vibrate(effect)
            }
        }
    }

    override fun onSensorChanged(event: SensorEvent) {
        if (!running) return
        when (event.sensor.type) {
            Sensor.TYPE_GRAVITY -> {
                engine.onGravity(event.values[0], event.values[1], event.values[2])
                _telemetry.value = engine.snapshot(running)
            }
            Sensor.TYPE_ACCELEROMETER -> {
                val a = 0.8f
                lpGx = a * lpGx + (1 - a) * event.values[0]
                lpGy = a * lpGy + (1 - a) * event.values[1]
                lpGz = a * lpGz + (1 - a) * event.values[2]
                engine.onGravity(lpGx, lpGy, lpGz)
                _telemetry.value = engine.snapshot(running)
            }
            Sensor.TYPE_PROXIMITY -> {
                val maxRange = event.sensor.maximumRange.coerceAtLeast(3.0f)
                val fired = engine.onProximity(event.values[0], maxRange, System.currentTimeMillis())
                _telemetry.value = engine.snapshot(running)
                if (fired) {
                    fireHandoff("SensorFusion(Proximity)")
                }
            }
        }
    }

    override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) = Unit

    private fun fireHandoff(source: String) {
        onLog("[Handoff] 触发贴耳流转! ($source, RSSI=${engine.snapshot(true).rawRssiDbm} dBm)")
        vibrateConfirmation()
        scope.launch(Dispatchers.IO) {
            onHandoffTriggered()
        }
    }
}
