package com.rayneoorange.os.ble

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.BatteryManager
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import com.rayneoorange.os.MainActivity
import com.rayneoorange.os.OrangeApplication
import com.rayneoorange.os.R
import com.rayneoorange.os.handoff.HandoffLifecycleController
import com.rayneoorange.os.handoff.ProjectionFloatingBallService
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

/**
 * Foreground service (`connectedDevice|dataSync`) keeping the RayNeoOrange BLE link alive,
 * pushing periodic ClockSync & PhoneState, watching phone screen ON/OFF for instant
 * `HandoffCmd.PAUSE_BY_PHONE_WAKE` interruption, and providing a 1-tap Stop Projection button
 * in the Android notification shade.
 */
class OrangeCompanionService : Service() {

    companion object {
        private const val TAG = "RayNeoOrangeOS"
        private const val CHANNEL_ID = "rayneo_orange_link"
        private const val NOTIFICATION_ID = 0x0A9E
        const val ACTION_START = "com.rayneoorange.os.ACTION_START"
        const val ACTION_REFRESH_FGS = "com.rayneoorange.os.ACTION_REFRESH_FGS"
        const val ACTION_STOP_PROJECTION = "com.rayneoorange.os.ACTION_STOP_PROJECTION"
        const val ACTION_DISCONNECT = "com.rayneoorange.os.ACTION_DISCONNECT"

        fun start(context: Context) {
            val intent = Intent(context, OrangeCompanionService::class.java).setAction(ACTION_START)
            runCatching {
                ContextCompat.startForegroundService(context, intent)
            }.onFailure { e ->
                Log.w(TAG, "startForegroundService failed: ${e.message}")
            }
        }

        fun refreshForegroundType(context: Context) {
            val intent = Intent(context, OrangeCompanionService::class.java).setAction(ACTION_REFRESH_FGS)
            runCatching {
                ContextCompat.startForegroundService(context, intent)
            }.onFailure { e ->
                Log.w(TAG, "refreshForegroundType failed: ${e.message}")
            }
        }
    }

    private val serviceScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var periodicSyncJob: Job? = null
    private var statusObserverJob: Job? = null
    private var currentFgsType: Int = 0
    @Volatile
    private var lastNotificationSignature: Pair<String, Boolean>? = null

    private val screenReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            val app = OrangeApplication.instance ?: return
            when (intent.action) {
                Intent.ACTION_SCREEN_ON -> {
                    app.onPhoneScreenStateChanged(screenOn = true, source = "ACTION_SCREEN_ON")
                }
                Intent.ACTION_USER_PRESENT -> {
                    app.onPhoneScreenStateChanged(screenOn = true, source = "ACTION_USER_PRESENT")
                }
                Intent.ACTION_SCREEN_OFF -> {
                    app.onPhoneScreenStateChanged(screenOn = false, source = "ACTION_SCREEN_OFF")
                }
            }
        }
    }

    override fun onCreate() {
        super.onCreate()
        ensureChannel()
        promoteToForeground(buildNotification("已就绪，等待连接 RayNeoOrange 眼镜", false))

        val filter = IntentFilter().apply {
            addAction(Intent.ACTION_SCREEN_ON)
            addAction(Intent.ACTION_USER_PRESENT)
            addAction(Intent.ACTION_SCREEN_OFF)
        }
        ContextCompat.registerReceiver(this, screenReceiver, filter, ContextCompat.RECEIVER_NOT_EXPORTED)

        startObserversAndSync()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val app = OrangeApplication.instance
        when (intent?.action) {
            ACTION_REFRESH_FGS, ACTION_START -> {
                val desiredType = desiredForegroundServiceType()
                if (desiredType != currentFgsType) {
                    promoteToForeground(buildCurrentNotification())
                }
            }
            ACTION_STOP_PROJECTION -> {
                app?.stopAllProjections(sendStopHandoff = true)
            }
            ACTION_DISCONNECT -> {
                app?.stopAllProjections(sendStopHandoff = false)
                app?.bleClient?.disconnect()
            }
        }
        refreshNotification(force = true)
        return START_STICKY
    }

    private fun hasBleFgsPermission(): Boolean {
        val hasConnect = ContextCompat.checkSelfPermission(
            this,
            Manifest.permission.BLUETOOTH_CONNECT,
        ) == PackageManager.PERMISSION_GRANTED
        val hasScan = ContextCompat.checkSelfPermission(
            this,
            Manifest.permission.BLUETOOTH_SCAN,
        ) == PackageManager.PERMISSION_GRANTED
        return hasConnect || hasScan
    }

    private fun desiredForegroundServiceType(): Int = if (hasBleFgsPermission()) {
        ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE or ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
    } else {
        ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
    }

    private fun promoteToForeground(notification: Notification) {
        val desiredType = desiredForegroundServiceType()
        try {
            ServiceCompat.startForeground(this, NOTIFICATION_ID, notification, desiredType)
            currentFgsType = desiredType
            val modeLabel = if ((desiredType and ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE) != 0) {
                "connectedDevice|dataSync"
            } else {
                "dataSync (awaiting BLE permission)"
            }
            Log.i(TAG, "Foreground service active with type=$modeLabel")
        } catch (se: SecurityException) {
            Log.w(TAG, "startForeground($desiredType) rejected (${se.message}); falling back to dataSync")
            try {
                ServiceCompat.startForeground(
                    this,
                    NOTIFICATION_ID,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
                )
                currentFgsType = ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
            } catch (fallbackErr: Throwable) {
                Log.e(TAG, "Fallback startForeground(dataSync) also failed: ${fallbackErr.message}")
            }
        } catch (t: Throwable) {
            Log.e(TAG, "Unexpected startForeground error: ${t.message}")
        }
    }

    override fun onDestroy() {
        runCatching { unregisterReceiver(screenReceiver) }
        runCatching { ProjectionFloatingBallService.hide(this) }
        periodicSyncJob?.cancel()
        statusObserverJob?.cancel()
        serviceScope.cancel()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun startObserversAndSync() {
        val app = OrangeApplication.instance ?: return

        statusObserverJob?.cancel()
        statusObserverJob = serviceScope.launch {
            launch {
                app.bleClient.connectionState.collect { refreshNotification() }
            }
            launch {
                app.bleClient.glassesStatus.collect { refreshNotification() }
            }
            launch {
                app.projectionActive.collect { refreshNotification() }
            }
            launch {
                app.projectionPausedByPhoneWake.collect { refreshNotification() }
            }
            launch {
                app.handoffState.collect { refreshNotification() }
            }
            launch {
                app.navCollector.currentSummary.collect { refreshNotification() }
            }
            launch {
                app.musicCollector.currentMeta.collect { refreshNotification() }
            }
            launch {
                app.bookshelf.activeBookTitle.collect { refreshNotification() }
            }
            launch {
                app.bookshelf.legadoBooks.collect { refreshNotification() }
            }
        }

        periodicSyncJob?.cancel()
        periodicSyncJob = serviceScope.launch {
            var tick = 0
            while (isActive) {
                if (app.bleClient.isConnected() && !app.bleClient.isOtaRunning()) {
                    // Push PhoneState every 5s
                    val (batPct, charging) = readPhoneBattery()
                    val screenOn = isScreenInteractive()
                    app.bleClient.sendPhoneState(
                        batteryPct = batPct,
                        charging = charging,
                        screenOn = screenOn,
                        rssiDbm = app.bleClient.rssiDbm.value,
                    )
                    // Push ClockSync every 30s
                    if (tick % 6 == 0) {
                        app.bleClient.sendClockSyncNow()
                    }
                }
                tick++
                delay(5_000)
            }
        }
    }

    private fun isScreenInteractive(): Boolean {
        val pm = getSystemService(PowerManager::class.java)
        return pm?.isInteractive ?: true
    }

    private fun readPhoneBattery(): Pair<Int, Boolean> {
        val intent = registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        val level = intent?.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) ?: -1
        val scale = intent?.getIntExtra(BatteryManager.EXTRA_SCALE, 100) ?: 100
        val status = intent?.getIntExtra(BatteryManager.EXTRA_STATUS, -1) ?: -1
        val pct = if (level >= 0 && scale > 0) (level * 100) / scale else 80
        val charging = status == BatteryManager.BATTERY_STATUS_CHARGING || status == BatteryManager.BATTERY_STATUS_FULL
        return pct.coerceIn(0, 100) to charging
    }

    private fun computeNotificationSpec(): Pair<String, Boolean> {
        val app = OrangeApplication.instance
            ?: return "已就绪，等待连接 RayNeoOrange 眼镜" to false
        val conn = app.bleClient.connectionState.value
        val gs = app.bleClient.glassesStatus.value
        val state = app.handoffState.value
        val paused = app.projectionPausedByPhoneWake.value
        val projecting = app.projectionActive.value || gs.handoffActive
        val showStopProjection = projecting || paused

        val activeBookTitle = app.bookshelf.activeBookTitle.value
            ?: app.bookshelf.legadoBooks.value.firstOrNull()?.name

        val text = HandoffLifecycleController.formatNotificationText(
            connected = conn == GlassesBleClient.ConnectionState.AUTHENTICATED ||
                conn == GlassesBleClient.ConnectionState.CONNECTED,
            connecting = conn == GlassesBleClient.ConnectionState.CONNECTING,
            scanning = conn == GlassesBleClient.ConnectionState.SCANNING,
            state = state.copy(pausedByPhoneWake = paused),
            glassesStatus = gs,
            navSummary = app.navCollector.currentSummary.value,
            musicMeta = app.musicCollector.currentMeta.value,
            activeBookTitle = activeBookTitle,
        )
        return text to showStopProjection
    }

    private fun buildCurrentNotification(): Notification {
        val (text, showStopProjection) = computeNotificationSpec()
        lastNotificationSignature = text to showStopProjection
        return buildNotification(text, showStopProjection)
    }

    private fun refreshNotification(force: Boolean = false) {
        val spec = computeNotificationSpec()
        if (!force && spec == lastNotificationSignature) return
        lastNotificationSignature = spec
        val nm = getSystemService(NotificationManager::class.java)
        nm?.notify(NOTIFICATION_ID, buildNotification(spec.first, spec.second))
    }

    private fun buildNotification(contentText: String, showStopProjection: Boolean): Notification {
        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val stopProjIntent = PendingIntent.getService(
            this,
            1,
            Intent(this, OrangeCompanionService::class.java).setAction(ACTION_STOP_PROJECTION),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val disconnectIntent = PendingIntent.getService(
            this,
            2,
            Intent(this, OrangeCompanionService::class.java).setAction(ACTION_DISCONNECT),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )

        val builder = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_launcher_orange)
            .setContentTitle("RayNeo Orange OS")
            .setContentText(contentText)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setContentIntent(openIntent)
            .setPriority(NotificationCompat.PRIORITY_LOW)

        if (showStopProjection) {
            builder.addAction(0, "结束流转", stopProjIntent)
        }
        builder.addAction(0, "断开连接", disconnectIntent)
        return builder.build()
    }

    private fun ensureChannel() {
        val nm = getSystemService(NotificationManager::class.java) ?: return
        val ch = NotificationChannel(
            CHANNEL_ID,
            "RayNeo Orange 眼镜连接与流转",
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = "保持与 RayNeoOrange 眼镜的 BLE 连接、时间同步与贴耳流转控制"
            setShowBadge(false)
        }
        nm.createNotificationChannel(ch)
    }
}
