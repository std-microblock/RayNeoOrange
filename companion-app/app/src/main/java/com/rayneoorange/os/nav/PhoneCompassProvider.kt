package com.rayneoorange.os.nav

import android.content.Context
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import kotlin.math.PI
import kotlin.math.atan2
import kotlin.math.cos
import kotlin.math.sin

/**
 * Hardware-fused phone compass (`TYPE_ROTATION_VECTOR` -> azimuth `[0, 360)` clockwise from North)
 * so glasses 3D/2D maps always receive the wearer's real heading even when standing still.
 */
class PhoneCompassProvider(context: Context) : SensorEventListener {
    private val sensorManager = context.getSystemService(SensorManager::class.java)
    private val rotationSensor = sensorManager?.getDefaultSensor(Sensor.TYPE_ROTATION_VECTOR)

    private val rotMatrix = FloatArray(9)
    private val orientation = FloatArray(3)

    @Volatile
    private var started = false

    @Volatile
    private var hasFix = false

    @Volatile
    private var smoothedSin = 0.0

    @Volatile
    private var smoothedCos = 1.0

    @Volatile
    var currentHeadingDeg: Float = 0f
        private set

    fun hasValidHeading(): Boolean = hasFix

    fun start() {
        if (started || rotationSensor == null) return
        started = runCatching {
            sensorManager?.registerListener(this, rotationSensor, SensorManager.SENSOR_DELAY_UI) == true
        }.getOrDefault(false)
    }

    fun stop() {
        if (!started) return
        runCatching { sensorManager?.unregisterListener(this) }
        started = false
    }

    override fun onSensorChanged(event: SensorEvent) {
        if (event.sensor.type != Sensor.TYPE_ROTATION_VECTOR) return
        SensorManager.getRotationMatrixFromVector(rotMatrix, event.values)
        SensorManager.getOrientation(rotMatrix, orientation)
        val rawDeg = ((Math.toDegrees(orientation[0].toDouble()) % 360.0) + 360.0) % 360.0
        val rad = rawDeg * (PI / 180.0)
        val alpha = if (hasFix) 0.22 else 1.0
        smoothedSin = smoothedSin * (1.0 - alpha) + sin(rad) * alpha
        smoothedCos = smoothedCos * (1.0 - alpha) + cos(rad) * alpha
        val deg = ((Math.toDegrees(atan2(smoothedSin, smoothedCos)) % 360.0) + 360.0) % 360.0
        currentHeadingDeg = deg.toFloat()
        hasFix = true
    }

    override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) = Unit
}
