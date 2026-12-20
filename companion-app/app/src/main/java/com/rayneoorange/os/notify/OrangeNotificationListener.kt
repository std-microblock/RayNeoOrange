package com.rayneoorange.os.notify

import android.app.Notification
import android.content.ComponentName
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.drawable.AdaptiveIconDrawable
import android.graphics.drawable.Drawable
import android.graphics.drawable.Icon
import android.media.MediaMetadata
import android.media.session.MediaController
import android.media.session.MediaSessionManager
import android.media.session.PlaybackState
import android.os.Build
import android.provider.Settings
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import android.util.Log
import com.rayneoorange.os.OrangeApplication
import com.rayneoorange.os.protocol.OrangeProtocol
import com.rayneoorange.os.root.AmapNavCollector
import com.rayneoorange.os.state.OrangeSettingsStore
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import java.util.concurrent.ConcurrentHashMap
import kotlin.math.abs

data class CapturedNotification(
    val key: String,
    val id: Long,
    val packageName: String,
    val title: String,
    val text: String,
    val bigText: String,
    val ongoing: Boolean,
    val timestampMs: Long,
    val tickerText: String = "",
    val icon16x16: ByteArray? = null,
) {
    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is CapturedNotification) return false
        val iconsMatch = when {
            icon16x16 == null && other.icon16x16 == null -> true
            icon16x16 != null && other.icon16x16 != null -> icon16x16.contentEquals(other.icon16x16)
            else -> false
        }
        return key == other.key &&
            id == other.id &&
            packageName == other.packageName &&
            title == other.title &&
            text == other.text &&
            bigText == other.bigText &&
            ongoing == other.ongoing &&
            timestampMs == other.timestampMs &&
            tickerText == other.tickerText &&
            iconsMatch
    }

    override fun hashCode(): Int {
        var result = key.hashCode()
        result = 31 * result + id.hashCode()
        result = 31 * result + packageName.hashCode()
        result = 31 * result + title.hashCode()
        result = 31 * result + text.hashCode()
        result = 31 * result + bigText.hashCode()
        result = 31 * result + ongoing.hashCode()
        result = 31 * result + timestampMs.hashCode()
        result = 31 * result + tickerText.hashCode()
        result = 31 * result + (icon16x16?.contentHashCode() ?: 0)
        return result
    }
}

/**
 * Extracts crisp 16×16 1-bit row-major MSB-first (32-byte) app icons for the glasses notification
 * banner, preferring Android's official monochrome status-bar `smallIcon` and falling back cleanly
 * to the app launcher / AdaptiveIcon foreground with automatic border-contrast thresholding.
 */
object AppIconExtractor {
    private const val RENDER_SIZE = 32
    private const val ICON_SIZE = 16
    private const val ALPHA_THRESHOLD = 96

    private val cache = ConcurrentHashMap<String, ByteArray>()

    fun clearCache() {
        cache.clear()
    }

    fun extractForPackage(context: Context, packageName: String): ByteArray? =
        extract(context, packageName, smallIcon = null)

    fun extract(context: Context, packageName: String, smallIcon: Icon?): ByteArray? {
        cache[packageName]?.let { return it }

        // 1. Primary: Android notification smallIcon (official crisp monochrome status-bar silhouette)
        if (smallIcon != null) {
            val smallDrawable = runCatching { smallIcon.loadDrawable(context) }.getOrNull()
            if (smallDrawable != null) {
                val bits = rasterizeDrawableTo16x16(smallDrawable, useAlphaMask = true)
                if (bits != null) {
                    cache[packageName] = bits
                    return bits
                }
            }
        }

        // 2. Fallback: Application icon (AdaptiveIcon foreground first, then full icon)
        val appDrawable = runCatching {
            context.packageManager.getApplicationIcon(packageName)
        }.getOrNull() ?: return null

        val fallbackBits = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && appDrawable is AdaptiveIconDrawable) {
            val fg = appDrawable.foreground
            val fromFg = fg?.let { rasterizeDrawableTo16x16(it, useAlphaMask = false) }
            fromFg ?: rasterizeDrawableTo16x16(appDrawable, useAlphaMask = false)
        } else {
            rasterizeDrawableTo16x16(appDrawable, useAlphaMask = false)
        }

        if (fallbackBits != null) {
            cache[packageName] = fallbackBits
        }
        return fallbackBits
    }

    private fun rasterizeDrawableTo16x16(drawable: Drawable, useAlphaMask: Boolean): ByteArray? {
        val bmp = Bitmap.createBitmap(RENDER_SIZE, RENDER_SIZE, Bitmap.Config.ARGB_8888)
        return try {
            val canvas = Canvas(bmp)
            val copy = drawable.constantState?.newDrawable()?.mutate() ?: drawable.mutate()
            copy.setBounds(0, 0, RENDER_SIZE, RENDER_SIZE)
            copy.draw(canvas)
            val pixels = IntArray(RENDER_SIZE * RENDER_SIZE)
            bmp.getPixels(pixels, 0, RENDER_SIZE, 0, 0, RENDER_SIZE, RENDER_SIZE)
            bitmapPixelsTo16x16Mono(pixels, RENDER_SIZE, RENDER_SIZE, useAlphaMask = useAlphaMask)
        } catch (_: Throwable) {
            null
        } finally {
            bmp.recycle()
        }
    }

    /**
     * Pure JVM-testable converter transforming an ARGB_8888 pixel buffer into a tight-cropped,
     * aspect-preserved, centered 16×16 1-bit row-major MSB-first 32-byte icon bitmap.
     *
     * Returns `null` if the source is blank or a featureless solid square.
     */
    fun bitmapPixelsTo16x16Mono(
        pixels: IntArray,
        width: Int,
        height: Int,
        useAlphaMask: Boolean = true,
    ): ByteArray? {
        if (width <= 0 || height <= 0 || pixels.size < width * height) return null
        val total = width * height

        var opaqueCount = 0
        var opMinX = width
        var opMaxX = -1
        var opMinY = height
        var opMaxY = -1

        for (y in 0 until height) {
            val rowOff = y * width
            for (x in 0 until width) {
                val alpha = (pixels[rowOff + x] ushr 24) and 0xFF
                if (alpha > ALPHA_THRESHOLD) {
                    opaqueCount++
                    if (x < opMinX) opMinX = x
                    if (x > opMaxX) opMaxX = x
                    if (y < opMinY) opMinY = y
                    if (y > opMaxY) opMaxY = y
                }
            }
        }
        if (opaqueCount == 0) return null

        val mask = BooleanArray(total)
        val useDirectAlpha = useAlphaMask && (opaqueCount * 100 <= total * 88)

        if (useDirectAlpha) {
            for (i in 0 until total) {
                mask[i] = ((pixels[i] ushr 24) and 0xFF) > ALPHA_THRESHOLD
            }
        } else {
            // Sample outer 2px ring of opaque bounding box to determine background color/luminance
            var borderSumR = 0L
            var borderSumG = 0L
            var borderSumB = 0L
            var borderSumLum = 0L
            var borderCount = 0

            for (y in opMinY..opMaxY) {
                val onYEdge = (y - opMinY <= 1) || (opMaxY - y <= 1)
                val rowOff = y * width
                for (x in opMinX..opMaxX) {
                    if (!onYEdge && (x - opMinX > 1) && (opMaxX - x > 1)) continue
                    val px = pixels[rowOff + x]
                    val a = (px ushr 24) and 0xFF
                    if (a > ALPHA_THRESHOLD) {
                        val r = (px ushr 16) and 0xFF
                        val g = (px ushr 8) and 0xFF
                        val b = px and 0xFF
                        borderSumR += r
                        borderSumG += g
                        borderSumB += b
                        borderSumLum += (299 * r + 587 * g + 114 * b) / 1000
                        borderCount++
                    }
                }
            }

            val bgR = if (borderCount > 0) (borderSumR / borderCount).toInt() else 0
            val bgG = if (borderCount > 0) (borderSumG / borderCount).toInt() else 0
            val bgB = if (borderCount > 0) (borderSumB / borderCount).toInt() else 0
            val bgLum = if (borderCount > 0) (borderSumLum / borderCount).toInt() else 0

            val scores = IntArray(total)
            var maxScore = 0
            for (i in 0 until total) {
                val px = pixels[i]
                val a = (px ushr 24) and 0xFF
                if (a > ALPHA_THRESHOLD) {
                    val r = (px ushr 16) and 0xFF
                    val g = (px ushr 8) and 0xFF
                    val b = px and 0xFF
                    val lum = (299 * r + 587 * g + 114 * b) / 1000
                    val lumDiff = abs(lum - bgLum)
                    val rgbDiff = (abs(r - bgR) + abs(g - bgG) + abs(b - bgB)) / 3
                    val score = maxOf(lumDiff, rgbDiff)
                    scores[i] = score
                    if (score > maxScore) maxScore = score
                }
            }

            val opBboxArea = (opMaxX - opMinX + 1) * (opMaxY - opMinY + 1)
            val isFilledContainer = (opaqueCount * 100 >= total * 68) ||
                (opBboxArea > 0 && opaqueCount * 100 >= opBboxArea * 74 && maxScore >= 40)

            if (!isFilledContainer) {
                // Foreground silhouette on transparent canvas (e.g., AdaptiveIcon vector foreground)
                for (i in 0 until total) {
                    mask[i] = ((pixels[i] ushr 24) and 0xFF) > ALPHA_THRESHOLD
                }
            } else {
                // Opaque square/circle icon: extract high-contrast foreground emblem against border color
                if (maxScore < 28) return null
                val threshold = maxOf(32, (maxScore * 42) / 100)
                var onCount = 0
                for (i in 0 until total) {
                    if (((pixels[i] ushr 24) and 0xFF) > ALPHA_THRESHOLD && scores[i] >= threshold) {
                        mask[i] = true
                        onCount++
                    }
                }
                if (onCount == 0 || onCount * 100 > total * 92) return null
            }
        }

        // Compute tight bounding box of active mask pixels
        var minX = width
        var maxX = -1
        var minY = height
        var maxY = -1
        for (y in 0 until height) {
            val rowOff = y * width
            for (x in 0 until width) {
                if (mask[rowOff + x]) {
                    if (x < minX) minX = x
                    if (x > maxX) maxX = x
                    if (y < minY) minY = y
                    if (y > maxY) maxY = y
                }
            }
        }
        if (maxX < minX || maxY < minY) return null

        val cropW = maxX - minX + 1
        val cropH = maxY - minY + 1
        val maxDim = maxOf(cropW, cropH)
        // Fit into a 14×14 optical safe box inside 16×16 (1px breathing margin) so icons stay crisp.
        val targetDim = ICON_SIZE - 2
        val dstW = ((cropW * targetDim + maxDim / 2) / maxDim).coerceIn(1, targetDim)
        val dstH = ((cropH * targetDim + maxDim / 2) / maxDim).coerceIn(1, targetDim)
        val offX = (ICON_SIZE - dstW) / 2
        val offY = (ICON_SIZE - dstH) / 2

        val packed = ByteArray(OrangeProtocol.NOTIFY_ICON_16X16_BYTES)
        var setBits = 0
        for (dy in 0 until dstH) {
            val sy0 = (dy * cropH) / dstH
            val sy1 = maxOf(sy0 + 1, ((dy + 1) * cropH + dstH - 1) / dstH).coerceAtMost(cropH)
            for (dx in 0 until dstW) {
                val sx0 = (dx * cropW) / dstW
                val sx1 = maxOf(sx0 + 1, ((dx + 1) * cropW + dstW - 1) / dstW).coerceAtMost(cropW)

                var on = 0
                var sampled = 0
                for (sy in sy0 until sy1) {
                    val rowOff = (minY + sy) * width + minX
                    for (sx in sx0 until sx1) {
                        sampled++
                        if (mask[rowOff + sx]) on++
                    }
                }
                if (sampled > 0 && on * 2 >= sampled) {
                    val px = offX + dx
                    val py = offY + dy
                    val byteIdx = py * 2 + (px ushr 3)
                    val bitMask = 1 shl (7 - (px and 7))
                    packed[byteIdx] = (packed[byteIdx].toInt() or bitMask).toByte()
                    setBits++
                }
            }
        }

        return if (setBits > 0) packed else null
    }
}

/**
 * In-process bridge decoupling Android's [OrangeNotificationListener] from the BLE/Collector runtime.
 */
object NotificationBridge {
    val TRACKED_MUSIC_PACKAGES: Set<String> = setOf(
        "com.tencent.qqmusic",
        "com.netease.cloudmusic",
        "com.kugou.android",
        "cn.kuwo.player",
        "com.miui.player",
        "com.apple.android.music",
        "com.spotify.music",
    )

    val TRACKED_NAV_PACKAGES: Set<String> = setOf(
        AmapNavCollector.PKG_AMAP,
        AmapNavCollector.PKG_BAIDU_MAP,
    )

    private val _listenerConnected = MutableStateFlow(false)
    val listenerConnected: StateFlow<Boolean> = _listenerConnected.asStateFlow()

    private val _postedEvents = MutableSharedFlow<CapturedNotification>(extraBufferCapacity = 64)
    val postedEvents: SharedFlow<CapturedNotification> = _postedEvents.asSharedFlow()

    private val _removedEvents = MutableSharedFlow<Pair<String, Long>>(extraBufferCapacity = 64)
    val removedEvents: SharedFlow<Pair<String, Long>> = _removedEvents.asSharedFlow()

    private val activeByPackage = ConcurrentHashMap<String, CapturedNotification>()
    private val activeByPackageAndKey = ConcurrentHashMap<String, ConcurrentHashMap<String, CapturedNotification>>()

    fun setConnected(connected: Boolean) {
        _listenerConnected.value = connected
    }

    fun recordPackageNotification(item: CapturedNotification) {
        activeByPackage[item.packageName] = item
        val perPkg = activeByPackageAndKey.computeIfAbsent(item.packageName) { ConcurrentHashMap() }
        perPkg[item.key] = item
    }

    fun onPosted(item: CapturedNotification) {
        recordPackageNotification(item)
        _postedEvents.tryEmit(item)
    }

    fun onRemoved(key: String, id: Long, packageName: String) {
        val perPkg = activeByPackageAndKey[packageName]
        perPkg?.remove(key)
        if (perPkg != null && perPkg.isEmpty()) {
            activeByPackageAndKey.remove(packageName, perPkg)
        }
        val cur = activeByPackage[packageName]
        if (cur != null && cur.key == key) {
            val replacement = perPkg?.values?.maxByOrNull { it.timestampMs }
            if (replacement != null) {
                activeByPackage[packageName] = replacement
            } else {
                activeByPackage.remove(packageName)
            }
        }
        _removedEvents.tryEmit(key to id)
    }

    fun latestForPackage(packageName: String): CapturedNotification? = activeByPackage[packageName]

    fun allForPackage(packageName: String): List<CapturedNotification> {
        val perPkg = activeByPackageAndKey[packageName]
        if (perPkg != null && perPkg.isNotEmpty()) {
            return perPkg.values.sortedByDescending { it.timestampMs }
        }
        return listOfNotNull(activeByPackage[packageName])
    }

    fun isListenerEnabled(context: Context): Boolean {
        val flat = Settings.Secure.getString(context.contentResolver, "enabled_notification_listeners")
            ?: return false
        val expected = ComponentName(context, OrangeNotificationListener::class.java).flattenToString()
        val shortExpected = ComponentName(context, OrangeNotificationListener::class.java).flattenToShortString()
        return flat.contains(expected) || flat.contains(shortExpected)
    }

    fun getActiveMediaController(context: Context): MediaController? {
        if (!isListenerEnabled(context)) return null
        return runCatching {
            val msm = context.getSystemService(Context.MEDIA_SESSION_SERVICE) as? MediaSessionManager
                ?: return null
            val cn = ComponentName(context, OrangeNotificationListener::class.java)
            val controllers = msm.getActiveSessions(cn)
            if (controllers.isEmpty()) return null

            fun hasTitle(c: MediaController): Boolean =
                !c.metadata?.getString(MediaMetadata.METADATA_KEY_TITLE).isNullOrBlank()

            fun isPlayingState(c: MediaController): Boolean {
                val st = c.playbackState?.state
                return st == PlaybackState.STATE_PLAYING || st == PlaybackState.STATE_BUFFERING
            }

            fun isStoppedState(c: MediaController): Boolean {
                val st = c.playbackState?.state
                return st == PlaybackState.STATE_STOPPED || st == PlaybackState.STATE_NONE
            }

            // 1. Actively playing session with valid track title
            controllers.firstOrNull { isPlayingState(it) && hasTitle(it) }
                // 2. Any actively playing session
                ?: controllers.firstOrNull { isPlayingState(it) }
                // 3. Paused session from a major music app with valid title
                ?: controllers.firstOrNull {
                    it.playbackState?.state == PlaybackState.STATE_PAUSED &&
                        it.packageName in TRACKED_MUSIC_PACKAGES &&
                        hasTitle(it)
                }
                // 4. Any paused session with valid title
                ?: controllers.firstOrNull {
                    it.playbackState?.state == PlaybackState.STATE_PAUSED && hasTitle(it)
                }
                // 5. Any non-stopped session with valid title
                ?: controllers.firstOrNull { !isStoppedState(it) && hasTitle(it) }
                // 6. Fallback to first active controller
                ?: controllers.firstOrNull()
        }.getOrNull()
    }
}

class OrangeNotificationListener : NotificationListenerService() {
    companion object {
        private const val TAG = "RayNeoOrangeOS"
    }

    override fun onListenerConnected() {
        super.onListenerConnected()
        NotificationBridge.setConnected(true)
        Log.i(TAG, "NotificationListener connected")
        // Seed already-active ongoing music & navigation notifications so live sync works immediately
        runCatching {
            activeNotifications?.forEach { sbn ->
                val captured = extractCaptured(sbn) ?: return@forEach
                recordIfTrackedLiveSource(captured)
            }
        }
    }

    override fun onListenerDisconnected() {
        super.onListenerDisconnected()
        NotificationBridge.setConnected(false)
        Log.i(TAG, "NotificationListener disconnected")
    }

    override fun onNotificationPosted(sbn: StatusBarNotification?) {
        if (sbn == null) return
        val captured = extractCaptured(sbn) ?: return
        val pkg = captured.packageName

        // Record ongoing music & navigation notifications for real live sync (even if not in toast allowlist)
        recordIfTrackedLiveSource(captured)

        // Never forward ongoing notifications as 0x15 toasts
        if (captured.ongoing) return

        // Enforce persisted all-app notification allowlist directly inside OrangeNotificationListener
        val allowed = OrangeApplication.instance?.settingsStore?.isPackageNotifyEnabled(pkg)
            ?: OrangeSettingsStore.isPackagePersistedNotifyEnabled(this, pkg)
        if (!allowed) return

        val icon16x16 = AppIconExtractor.extract(
            context = this,
            packageName = pkg,
            smallIcon = sbn.notification?.smallIcon,
        )
        val enriched = if (icon16x16 != null) captured.copy(icon16x16 = icon16x16) else captured
        Log.d(TAG, "Notification accepted: $pkg (icon16x16=${icon16x16 != null})")
        NotificationBridge.onPosted(enriched)
    }

    override fun onNotificationRemoved(sbn: StatusBarNotification?) {
        if (sbn == null) return
        val stableId = (sbn.key.hashCode().toLong() and 0x7FFFFFFFL).coerceAtLeast(1L)
        NotificationBridge.onRemoved(sbn.key, stableId, sbn.packageName ?: "")
    }

    private fun extractCaptured(sbn: StatusBarNotification): CapturedNotification? {
        val pkg = sbn.packageName ?: return null
        if (pkg == packageName) return null

        val notif = sbn.notification ?: return null
        if ((notif.flags and Notification.FLAG_GROUP_SUMMARY) != 0) return null

        val extras = notif.extras
        val title = extras?.getCharSequence(Notification.EXTRA_CONVERSATION_TITLE)?.toString()
            ?: extras?.getCharSequence(Notification.EXTRA_TITLE)?.toString()
            ?: ""
        val text = extras?.getCharSequence(Notification.EXTRA_TEXT)?.toString() ?: ""
        val bigText = extras?.getCharSequence(Notification.EXTRA_BIG_TEXT)?.toString() ?: ""
        val subText = extras?.getCharSequence(Notification.EXTRA_SUB_TEXT)?.toString() ?: ""
        val tickerText = notif.tickerText?.toString()?.trim().orEmpty()
        val preview = bigText.ifBlank { text }.ifBlank { subText }.trim()
        if (title.isBlank() && preview.isBlank() && tickerText.isBlank()) return null

        val stableId = (sbn.key.hashCode().toLong() and 0x7FFFFFFFL).coerceAtLeast(1L)
        val ongoing = (notif.flags and Notification.FLAG_ONGOING_EVENT) != 0 ||
            (notif.flags and Notification.FLAG_NO_CLEAR) != 0
        return CapturedNotification(
            key = sbn.key,
            id = stableId,
            packageName = pkg,
            title = title.trim(),
            text = text.trim(),
            bigText = preview,
            ongoing = ongoing,
            timestampMs = System.currentTimeMillis(),
            tickerText = tickerText,
        )
    }

    private fun recordIfTrackedLiveSource(captured: CapturedNotification) {
        val pkg = captured.packageName
        if (pkg in NotificationBridge.TRACKED_MUSIC_PACKAGES) {
            if (captured.ongoing || captured.tickerText.isNotBlank()) {
                NotificationBridge.recordPackageNotification(captured)
            }
            return
        }
        if (pkg in NotificationBridge.TRACKED_NAV_PACKAGES) {
            val combined = "${captured.title} ${captured.bigText} ${captured.text}".trim()
            if (captured.ongoing || AmapNavCollector.looksLikeActiveNavigation(combined)) {
                NotificationBridge.recordPackageNotification(captured)
            }
        }
    }
}

/**
 * Helper to create a safe, wire-bounded [OrangeProtocol.NotificationToast].
 */
fun CapturedNotification.toOrangeToast(kind: OrangeProtocol.NotifyAppKind, ttlMs: Int = 5000): OrangeProtocol.NotificationToast {
    val senderClean = title.ifBlank { packageName.substringAfterLast('.') }
    val previewClean = bigText.ifBlank { text }
    return OrangeProtocol.NotificationToast(
        id = id,
        app = kind,
        ttlMs = ttlMs,
        sender = OrangeProtocol.truncateUtf8(senderClean, OrangeProtocol.MAX_NOTIFY_SENDER_BYTES),
        preview = OrangeProtocol.truncateUtf8(previewClean, OrangeProtocol.MAX_NOTIFY_PREVIEW_BYTES),
        icon16x16 = icon16x16?.takeIf { it.size == OrangeProtocol.NOTIFY_ICON_16X16_BYTES },
    )
}
