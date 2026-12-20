package com.rayneoorange.os.handoff

import android.animation.ValueAnimator
import android.annotation.SuppressLint
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Outline
import android.graphics.Paint
import android.graphics.Path
import android.graphics.PixelFormat
import android.graphics.RectF
import android.graphics.Typeface
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.net.Uri
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.SystemClock
import android.provider.Settings
import android.text.TextUtils
import android.util.Log
import android.util.TypedValue
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.ViewOutlineProvider
import android.view.WindowInsets
import android.view.WindowManager
import android.view.animation.DecelerateInterpolator
import android.view.animation.LinearInterpolator
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import com.rayneoorange.os.OrangeApplication
import kotlin.math.PI
import kotlin.math.min
import kotlin.math.roundToInt
import kotlin.math.sin

/**
 * Floating projection control orb overlay (`TYPE_APPLICATION_OVERLAY`) styled in
 * RayNeo Monochrome x Atmospheric Emerald.
 *
 * - Collapsed: 48dp obsidian circle with emerald active ring (or silver paused ring),
 *   draggable anywhere on screen with smooth edge-snapping and remembered Y position.
 * - Expanded: compact dark monochrome capsule with live status indicator, Pause/Resume,
 *   Stop, and manual/auto collapse (4.5s inactivity or outside tap).
 */
class ProjectionFloatingBallService : Service() {

    companion object {
        private const val TAG = "RayNeoFloatingOrb"
        private const val PREFS_NAME = "rayneo_floating_orb_prefs"
        private const val KEY_DOCKED_RIGHT = "docked_right"
        private const val KEY_Y_FRACTION = "y_fraction"

        const val ACTION_SYNC_STATE = "com.rayneoorange.os.floating.SYNC_STATE"
        const val ACTION_HIDE = "com.rayneoorange.os.floating.HIDE"
        const val EXTRA_ACTIVE = "active"
        const val EXTRA_PAUSED = "paused"
        const val EXTRA_LABEL = "label"

        private const val DEFAULT_Y_FRACTION = 0.38f
        private const val TAP_SLOP_DP = 10f
        private const val TAP_MAX_DURATION_MS = 280L
        private const val AUTO_COLLAPSE_DELAY_MS = 4_500L
        private const val EDGE_SNAP_DURATION_MS = 240L
        private const val PULSE_PERIOD_MS = 2_400L

        // RayNeo Monochrome x Atmospheric Emerald palette
        private const val COLOR_ORB_FILL = 0xE6141416.toInt()
        private const val COLOR_PILL_FILL = 0xF2141416.toInt()
        private const val COLOR_PILL_BORDER = 0x26FFFFFF
        private const val COLOR_EMERALD = 0xFF5CE0B0.toInt()
        private const val COLOR_PAUSED_RING = 0x78FFFFFF
        private const val COLOR_PAUSED_DOT = 0x99FFFFFF.toInt()
        private const val COLOR_ICON_WHITE = 0xFFF2F5F4.toInt()
        private const val COLOR_TEXT_PRIMARY = 0xFFF3F5F4.toInt()
        private const val COLOR_TEXT_PAUSED = 0xCCFFFFFF.toInt()
        private const val COLOR_ACTION_FILL = 0x24FFFFFF
        private const val COLOR_ACTION_RIPPLE = 0x3DFFFFFF
        private const val COLOR_EMERALD_RIPPLE = 0x405CE0B0
        private const val COLOR_STOP_FILL = 0x33FF5A5F
        private const val COLOR_STOP_RIPPLE = 0x52FF5A5F
        private const val COLOR_STOP_TEXT = 0xFFFF6B6B.toInt()
        private const val COLOR_SHADOW_SPOT = 0xCC000000.toInt()
        private const val COLOR_SHADOW_AMBIENT = 0x80000000.toInt()

        fun canDrawOverlays(context: Context): Boolean = runCatching {
            Settings.canDrawOverlays(context)
        }.getOrDefault(false)

        fun openOverlayPermissionSettings(context: Context) {
            val primaryIntent = Intent(
                Settings.ACTION_MANAGE_OVERLAY_PERMISSION,
                Uri.parse("package:${context.packageName}"),
            ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)

            runCatching {
                context.startActivity(primaryIntent)
            }.onFailure {
                runCatching {
                    val fallbackIntent = Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION)
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                    context.startActivity(fallbackIntent)
                }.onFailure { fallbackErr ->
                    Log.w(TAG, "openOverlayPermissionSettings failed: ${fallbackErr.message}")
                }
            }
        }

        fun syncState(
            context: Context,
            enabled: Boolean,
            hasSession: Boolean,
            paused: Boolean,
            label: String,
        ) {
            if (!enabled || !hasSession || !canDrawOverlays(context)) {
                hide(context)
                return
            }
            val intent = Intent(context, ProjectionFloatingBallService::class.java).apply {
                action = ACTION_SYNC_STATE
                putExtra(EXTRA_ACTIVE, !paused)
                putExtra(EXTRA_PAUSED, paused)
                putExtra(EXTRA_LABEL, label)
            }
            runCatching {
                context.startService(intent)
            }.onFailure { e ->
                Log.w(TAG, "syncState startService failed: ${e.message}")
            }
        }

        fun hide(context: Context) {
            runCatching {
                context.stopService(Intent(context, ProjectionFloatingBallService::class.java))
            }.onFailure { e ->
                Log.w(TAG, "hide stopService failed: ${e.message}")
            }
        }
    }

    private lateinit var windowManager: WindowManager
    private val mainHandler = Handler(Looper.getMainLooper())

    private var rootContainer: OverlayRootLayout? = null
    private var orbView: OrbCanvasView? = null
    private var pillContainer: LinearLayout? = null
    private var statusDotView: StatusDotView? = null
    private var labelView: TextView? = null
    private var pauseResumeButton: TextView? = null
    private var stopButton: TextView? = null
    private var collapseIconView: CollapseIconView? = null
    private var layoutParams: WindowManager.LayoutParams? = null

    private var isOverlayAttached = false
    private var isExpanded = false
    private var isPaused = false
    private var rawLabel: String = ""
    private var lastRenderedPaused: Boolean? = null
    private var lastRenderedShortLabel: String? = null
    private var lastRenderedDockedRight: Boolean? = null

    private var dockedRight = true
    private var savedYFraction = DEFAULT_Y_FRACTION

    private var orbSizePx = 0
    private var shadowPadPx = 0
    private var orbWindowSizePx = 0
    private var edgeMarginPx = 0
    private var tapSlopPx = 0f

    private var snapAnimator: ValueAnimator? = null
    private var pulseAnimator: ValueAnimator? = null

    private val autoCollapseRunnable = Runnable {
        if (isExpanded) {
            collapseToOrb(animate = true)
        }
    }

    override fun onCreate() {
        super.onCreate()
        windowManager = getSystemService(WindowManager::class.java)
        initMetrics()
        loadPositionPrefs()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent == null) {
            removeOverlay()
            stopSelf()
            return START_NOT_STICKY
        }

        when (intent.action) {
            ACTION_HIDE -> {
                removeOverlay()
                stopSelf()
                return START_NOT_STICKY
            }
            ACTION_SYNC_STATE -> {
                if (!canDrawOverlays(this)) {
                    removeOverlay()
                    stopSelf()
                    return START_NOT_STICKY
                }
                val paused = intent.getBooleanExtra(EXTRA_PAUSED, false)
                val active = intent.getBooleanExtra(EXTRA_ACTIVE, !paused)
                if (!active && !paused) {
                    removeOverlay()
                    stopSelf()
                    return START_NOT_STICKY
                }
                val label = intent.getStringExtra(EXTRA_LABEL).orEmpty()
                val changed = !isOverlayAttached || isPaused != paused || rawLabel != label
                isPaused = paused
                rawLabel = label

                if (!isOverlayAttached) {
                    if (!attachOverlay()) {
                        stopSelf()
                        return START_NOT_STICKY
                    }
                }
                if (changed) {
                    updateVisualState(force = false)
                    updatePulseAnimation()
                }
            }
            else -> {
                if (!isOverlayAttached) {
                    stopSelf()
                }
            }
        }
        return START_NOT_STICKY
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        initMetrics()
        if (!isOverlayAttached) return
        val params = layoutParams ?: return
        snapAnimator?.cancel()
        params.y = yFromFraction(savedYFraction, orbWindowSizePx)
        if (isExpanded) {
            positionExpandedWindow(params)
        } else {
            params.width = orbWindowSizePx
            params.height = orbWindowSizePx
            params.x = if (dockedRight) rightEdgeX(orbWindowSizePx) else leftEdgeX()
            safeUpdateViewLayout(params)
        }
    }

    override fun onDestroy() {
        mainHandler.removeCallbacksAndMessages(null)
        snapAnimator?.cancel()
        snapAnimator = null
        pulseAnimator?.cancel()
        pulseAnimator = null
        orbView?.animate()?.cancel()
        pillContainer?.animate()?.cancel()
        removeOverlay()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun initMetrics() {
        orbSizePx = dp(48f)
        shadowPadPx = dp(6f)
        orbWindowSizePx = orbSizePx + shadowPadPx * 2
        edgeMarginPx = dp(8f)
        tapSlopPx = dpF(TAP_SLOP_DP)
    }

    private fun loadPositionPrefs() {
        val prefs = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        dockedRight = prefs.getBoolean(KEY_DOCKED_RIGHT, true)
        savedYFraction = prefs.getFloat(KEY_Y_FRACTION, DEFAULT_Y_FRACTION).coerceIn(0f, 1f)
    }

    private fun savePositionPrefs() {
        getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putBoolean(KEY_DOCKED_RIGHT, dockedRight)
            .putFloat(KEY_Y_FRACTION, savedYFraction)
            .apply()
    }

    @SuppressLint("ClickableViewAccessibility", "RtlHardcoded")
    private fun attachOverlay(): Boolean {
        if (isOverlayAttached) return true
        if (!canDrawOverlays(this)) return false

        val root = OverlayRootLayout(this).apply {
            clipChildren = false
            clipToPadding = false
            setPadding(shadowPadPx, shadowPadPx, shadowPadPx, shadowPadPx)
        }

        val orb = OrbCanvasView(this).apply {
            contentDescription = "投影悬浮控制球"
            elevation = dpF(6f)
            outlineSpotShadowColor = COLOR_SHADOW_SPOT
            outlineAmbientShadowColor = COLOR_SHADOW_AMBIENT
            outlineProvider = object : ViewOutlineProvider() {
                override fun getOutline(view: View, outline: Outline) {
                    outline.setOval(0, 0, view.width, view.height)
                }
            }
            layoutParams = FrameLayout.LayoutParams(orbSizePx, orbSizePx, Gravity.CENTER)
        }

        val pill = buildExpandedPill()
        pill.visibility = View.GONE

        root.addView(orb)
        root.addView(pill)

        root.addOnLayoutChangeListener { view, _, _, _, _, _, _, _, _ ->
            if (!isOverlayAttached || !isExpanded || !dockedRight) return@addOnLayoutChangeListener
            val lp = layoutParams ?: return@addOnLayoutChangeListener
            val desiredX = rightEdgeX(view.width).coerceAtLeast(leftEdgeX())
            if (lp.x != desiredX) {
                view.post {
                    if (isOverlayAttached && isExpanded && dockedRight) {
                        lp.x = desiredX
                        safeUpdateViewLayout(lp)
                    }
                }
            }
        }

        attachOrbTouchListener(orb)

        val params = WindowManager.LayoutParams(
            orbWindowSizePx,
            orbWindowSizePx,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN or
                WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH,
            PixelFormat.TRANSLUCENT,
        ).apply {
            gravity = Gravity.TOP or Gravity.LEFT
            layoutInDisplayCutoutMode =
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            x = if (dockedRight) rightEdgeX(orbWindowSizePx) else leftEdgeX()
            y = yFromFraction(savedYFraction, orbWindowSizePx)
        }

        val added = runCatching {
            windowManager.addView(root, params)
            true
        }.onFailure { e ->
            Log.e(TAG, "Failed to add floating orb overlay: ${e.message}")
        }.getOrDefault(false)

        if (!added) return false

        rootContainer = root
        orbView = orb
        pillContainer = pill
        layoutParams = params
        isOverlayAttached = true
        isExpanded = false
        return true
    }

    private fun buildExpandedPill(): LinearLayout {
        val pill = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(12f), 0, dp(6f), 0)
            background = GradientDrawable().apply {
                shape = GradientDrawable.RECTANGLE
                cornerRadius = dpF(24f)
                setColor(COLOR_PILL_FILL)
                setStroke(dp(1f).coerceAtLeast(1), COLOR_PILL_BORDER)
            }
            elevation = dpF(8f)
            outlineSpotShadowColor = COLOR_SHADOW_SPOT
            outlineAmbientShadowColor = COLOR_SHADOW_AMBIENT
            outlineProvider = object : ViewOutlineProvider() {
                override fun getOutline(view: View, outline: Outline) {
                    outline.setRoundRect(0, 0, view.width, view.height, dpF(24f))
                }
            }
            layoutParams = FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                orbSizePx,
                Gravity.CENTER_VERTICAL or Gravity.START,
            )
        }

        // 1. Status dot + short label (tapping also collapses cleanly)
        val statusGroup = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            isClickable = true
            isFocusable = false
            setOnClickListener { view ->
                view.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
                collapseToOrb(animate = true)
            }
        }

        val dot = StatusDotView(this).apply {
            layoutParams = LinearLayout.LayoutParams(dp(10f), dp(10f)).apply {
                marginEnd = dp(5f)
            }
        }

        val label = TextView(this).apply {
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
            setTextColor(COLOR_TEXT_PRIMARY)
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            includeFontPadding = false
            isSingleLine = true
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            maxWidth = dp(76f)
        }

        statusGroup.addView(dot)
        statusGroup.addView(label)
        pill.addView(
            statusGroup,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply {
                marginEnd = dp(10f)
            },
        )

        // 2. Pause / Resume pill action button
        val pauseResume = TextView(this).apply {
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            includeFontPadding = false
            gravity = Gravity.CENTER
            setPadding(dp(11f), 0, dp(11f), 0)
            isSingleLine = true
            isClickable = true
            isFocusable = false
            setOnClickListener { view ->
                view.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
                val app = OrangeApplication.instance
                if (isPaused) {
                    app?.resumePausedProjection()
                } else {
                    app?.pauseProjectionFromOverlay()
                }
                scheduleAutoCollapse()
            }
        }
        pill.addView(
            pauseResume,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                dp(30f),
            ).apply {
                marginEnd = dp(6f)
            },
        )

        // 3. Stop pill action button
        val stop = TextView(this).apply {
            text = "停止"
            contentDescription = "停止投影"
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
            setTextColor(COLOR_STOP_TEXT)
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            includeFontPadding = false
            gravity = Gravity.CENTER
            setPadding(dp(11f), 0, dp(11f), 0)
            isSingleLine = true
            isClickable = true
            isFocusable = false
            background = createPillButtonBackground(COLOR_STOP_FILL, COLOR_STOP_RIPPLE)
            setOnClickListener { view ->
                view.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
                OrangeApplication.instance?.stopAllProjections(sendStopHandoff = true)
                removeOverlay()
                stopSelf()
            }
        }
        pill.addView(
            stop,
            LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                dp(30f),
            ).apply {
                marginEnd = dp(4f)
            },
        )

        // 4. Collapse button
        val collapse = CollapseIconView(this).apply {
            contentDescription = "收起悬浮球"
            isClickable = true
            isFocusable = false
            background = createCircleRippleBackground(0x24FFFFFF)
            setOnClickListener { view ->
                view.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
                collapseToOrb(animate = true)
            }
        }
        pill.addView(
            collapse,
            LinearLayout.LayoutParams(dp(28f), dp(28f)),
        )

        statusDotView = dot
        labelView = label
        pauseResumeButton = pauseResume
        stopButton = stop
        collapseIconView = collapse
        return pill
    }

    @SuppressLint("ClickableViewAccessibility")
    private fun attachOrbTouchListener(orb: OrbCanvasView) {
        var downRawX = 0f
        var downRawY = 0f
        var downParamX = 0
        var downParamY = 0
        var downTimeMs = 0L
        var isDragging = false

        orb.setOnTouchListener { view, event ->
            val params = layoutParams ?: return@setOnTouchListener false
            if (isExpanded) return@setOnTouchListener false

            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    snapAnimator?.cancel()
                    downRawX = event.rawX
                    downRawY = event.rawY
                    downParamX = params.x
                    downParamY = params.y
                    downTimeMs = SystemClock.uptimeMillis()
                    isDragging = false
                    view.animate()
                        .scaleX(0.93f)
                        .scaleY(0.93f)
                        .setDuration(90L)
                        .start()
                    true
                }
                MotionEvent.ACTION_MOVE -> {
                    val dx = event.rawX - downRawX
                    val dy = event.rawY - downRawY
                    if (!isDragging && (dx * dx + dy * dy) >= (tapSlopPx * tapSlopPx)) {
                        isDragging = true
                    }
                    if (isDragging) {
                        val screenW = getScreenWidth()
                        val minX = -shadowPadPx
                        val maxX = (screenW - orbWindowSizePx + shadowPadPx).coerceAtLeast(minX)
                        val yRange = getSafeVerticalRange(orbWindowSizePx)
                        params.x = (downParamX + dx).roundToInt().coerceIn(minX, maxX)
                        params.y = (downParamY + dy).roundToInt().coerceIn(yRange.first, yRange.last)
                        safeUpdateViewLayout(params)
                    }
                    true
                }
                MotionEvent.ACTION_UP -> {
                    view.animate()
                        .scaleX(1f)
                        .scaleY(1f)
                        .setDuration(120L)
                        .start()
                    val dx = event.rawX - downRawX
                    val dy = event.rawY - downRawY
                    val elapsed = SystemClock.uptimeMillis() - downTimeMs
                    val withinTapSlop = (dx * dx + dy * dy) < (tapSlopPx * tapSlopPx)

                    if (!isDragging && withinTapSlop && elapsed < TAP_MAX_DURATION_MS) {
                        view.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
                        view.performClick()
                        expandPill()
                    } else {
                        snapOrbToNearestEdge(params)
                    }
                    true
                }
                MotionEvent.ACTION_CANCEL -> {
                    view.animate()
                        .scaleX(1f)
                        .scaleY(1f)
                        .setDuration(120L)
                        .start()
                    if (isDragging) {
                        snapOrbToNearestEdge(params)
                    }
                    true
                }
                else -> false
            }
        }
    }

    private fun snapOrbToNearestEdge(params: WindowManager.LayoutParams) {
        val screenW = getScreenWidth()
        val orbCenterX = params.x + orbWindowSizePx / 2
        dockedRight = orbCenterX >= screenW / 2

        val yRange = getSafeVerticalRange(orbWindowSizePx)
        params.y = params.y.coerceIn(yRange.first, yRange.last)
        savedYFraction = fractionFromY(params.y, orbWindowSizePx)
        savePositionPrefs()

        val startX = params.x
        val endX = if (dockedRight) rightEdgeX(orbWindowSizePx) else leftEdgeX()
        if (startX == endX) {
            safeUpdateViewLayout(params)
            return
        }

        snapAnimator?.cancel()
        snapAnimator = ValueAnimator.ofInt(startX, endX).apply {
            duration = EDGE_SNAP_DURATION_MS
            interpolator = DecelerateInterpolator(1.8f)
            addUpdateListener { anim ->
                if (!isOverlayAttached || isExpanded) {
                    anim.cancel()
                    return@addUpdateListener
                }
                params.x = anim.animatedValue as Int
                safeUpdateViewLayout(params)
            }
            start()
        }
    }

    private fun expandPill() {
        if (!isOverlayAttached || isExpanded) return
        val params = layoutParams ?: return
        val orb = orbView ?: return
        val pill = pillContainer ?: return

        snapAnimator?.cancel()
        isExpanded = true
        updatePulseAnimation()

        orb.visibility = View.GONE
        pill.visibility = View.VISIBLE
        collapseIconView?.dockedRight = dockedRight
        updateVisualState(force = true)

        val measuredPillWidth = positionExpandedWindow(params)

        pill.animate().cancel()
        pill.pivotX = if (dockedRight) measuredPillWidth.toFloat() else 0f
        pill.pivotY = orbSizePx / 2f
        pill.scaleX = 0.72f
        pill.scaleY = 0.92f
        pill.alpha = 0f
        pill.animate()
            .scaleX(1f)
            .scaleY(1f)
            .alpha(1f)
            .setDuration(180L)
            .setInterpolator(DecelerateInterpolator(1.6f))
            .start()

        scheduleAutoCollapse()
    }

    private fun collapseToOrb(animate: Boolean) {
        mainHandler.removeCallbacks(autoCollapseRunnable)
        if (!isOverlayAttached || !isExpanded) return
        val params = layoutParams ?: return
        val orb = orbView ?: return
        val pill = pillContainer ?: return

        isExpanded = false
        pill.animate().cancel()
        pill.visibility = View.GONE
        orb.visibility = View.VISIBLE

        val yRange = getSafeVerticalRange(orbWindowSizePx)
        params.width = orbWindowSizePx
        params.height = orbWindowSizePx
        params.x = if (dockedRight) rightEdgeX(orbWindowSizePx) else leftEdgeX()
        params.y = params.y.coerceIn(yRange.first, yRange.last)
        safeUpdateViewLayout(params)

        if (animate) {
            orb.animate().cancel()
            orb.scaleX = 0.86f
            orb.scaleY = 0.86f
            orb.alpha = 0.65f
            orb.animate()
                .scaleX(1f)
                .scaleY(1f)
                .alpha(1f)
                .setDuration(140L)
                .setInterpolator(DecelerateInterpolator())
                .start()
        }

        updatePulseAnimation()
    }

    /**
     * Measures the expanded capsule and places its window so it never clips off the
     * right (or left) screen edge regardless of docked side or dynamic label changes.
     */
    private fun positionExpandedWindow(params: WindowManager.LayoutParams): Int {
        val pill = pillContainer ?: return orbSizePx
        val screenW = getScreenWidth()
        val maxContentW = (screenW - edgeMarginPx * 2).coerceAtLeast(orbSizePx)
        pill.measure(
            View.MeasureSpec.makeMeasureSpec(maxContentW, View.MeasureSpec.AT_MOST),
            View.MeasureSpec.makeMeasureSpec(orbSizePx, View.MeasureSpec.EXACTLY),
        )
        val measuredContentW = pill.measuredWidth.coerceIn(orbSizePx, maxContentW)
        val windowW = measuredContentW + shadowPadPx * 2
        val yRange = getSafeVerticalRange(orbWindowSizePx)

        params.width = WindowManager.LayoutParams.WRAP_CONTENT
        params.height = orbWindowSizePx
        params.x = if (dockedRight) {
            rightEdgeX(windowW).coerceAtLeast(leftEdgeX())
        } else {
            leftEdgeX()
        }
        params.y = params.y.coerceIn(yRange.first, yRange.last)
        safeUpdateViewLayout(params)
        return measuredContentW
    }

    private fun updateVisualState(force: Boolean = false) {
        val shortLabel = formatShortLabel(rawLabel, isPaused)
        val pausedChanged = force || lastRenderedPaused != isPaused
        val labelChanged = force || lastRenderedShortLabel != shortLabel
        val sideChanged = force || lastRenderedDockedRight != dockedRight

        if (!pausedChanged && !labelChanged && !sideChanged) return

        lastRenderedPaused = isPaused
        lastRenderedShortLabel = shortLabel
        lastRenderedDockedRight = dockedRight

        if (pausedChanged || labelChanged) {
            orbView?.let { orb ->
                orb.isPaused = isPaused
                orb.contentDescription = if (isPaused) "投影已暂停，点击展开控制" else "投影进行中：$shortLabel，点击展开控制"
                orb.invalidate()
            }

            statusDotView?.let { dot ->
                dot.isPaused = isPaused
                dot.invalidate()
            }

            labelView?.let { tv ->
                tv.text = shortLabel
                tv.setTextColor(if (isPaused) COLOR_TEXT_PAUSED else COLOR_TEXT_PRIMARY)
            }
        }

        if (pausedChanged) {
            pauseResumeButton?.let { btn ->
                if (isPaused) {
                    btn.text = "继续"
                    btn.contentDescription = "继续投影"
                    btn.setTextColor(COLOR_EMERALD)
                    btn.background = createPillButtonBackground(COLOR_ACTION_FILL, COLOR_EMERALD_RIPPLE)
                } else {
                    btn.text = "暂停"
                    btn.contentDescription = "暂停投影"
                    btn.setTextColor(COLOR_TEXT_PRIMARY)
                    btn.background = createPillButtonBackground(COLOR_ACTION_FILL, COLOR_ACTION_RIPPLE)
                }
            }
        }

        if (sideChanged) {
            collapseIconView?.let { collapse ->
                collapse.dockedRight = dockedRight
                collapse.invalidate()
            }
        }

        if (isExpanded && !force && (pausedChanged || labelChanged || sideChanged)) {
            layoutParams?.let { positionExpandedWindow(it) }
        }
    }

    private fun updatePulseAnimation() {
        val shouldPulse = isOverlayAttached && !isExpanded && !isPaused
        if (shouldPulse) {
            if (pulseAnimator?.isRunning == true) return
            pulseAnimator?.cancel()
            pulseAnimator = ValueAnimator.ofFloat(0f, 1f).apply {
                duration = PULSE_PERIOD_MS
                repeatCount = ValueAnimator.INFINITE
                repeatMode = ValueAnimator.RESTART
                interpolator = LinearInterpolator()
                addUpdateListener { anim ->
                    val orb = orbView
                    if (orb == null || !isOverlayAttached || isExpanded || isPaused) {
                        anim.cancel()
                        return@addUpdateListener
                    }
                    orb.pulsePhase = anim.animatedValue as Float
                    orb.invalidate()
                }
                start()
            }
        } else {
            pulseAnimator?.cancel()
            pulseAnimator = null
            orbView?.let {
                it.pulsePhase = 0f
                it.invalidate()
            }
        }
    }

    private fun scheduleAutoCollapse() {
        mainHandler.removeCallbacks(autoCollapseRunnable)
        mainHandler.postDelayed(autoCollapseRunnable, AUTO_COLLAPSE_DELAY_MS)
    }

    private fun safeUpdateViewLayout(params: WindowManager.LayoutParams) {
        val root = rootContainer ?: return
        if (!isOverlayAttached) return
        runCatching {
            windowManager.updateViewLayout(root, params)
        }.onFailure { e ->
            Log.w(TAG, "updateViewLayout failed: ${e.message}")
        }
    }

    private fun removeOverlay() {
        mainHandler.removeCallbacks(autoCollapseRunnable)
        snapAnimator?.cancel()
        snapAnimator = null
        pulseAnimator?.cancel()
        pulseAnimator = null

        val root = rootContainer
        rootContainer = null
        orbView = null
        pillContainer = null
        statusDotView = null
        labelView = null
        pauseResumeButton = null
        stopButton = null
        collapseIconView = null
        layoutParams = null

        val wasAttached = isOverlayAttached
        isOverlayAttached = false
        isExpanded = false
        lastRenderedPaused = null
        lastRenderedShortLabel = null
        lastRenderedDockedRight = null

        if (wasAttached && root != null) {
            runCatching {
                windowManager.removeViewImmediate(root)
            }.onFailure {
                runCatching { windowManager.removeView(root) }
            }
        }
    }

    private fun formatShortLabel(raw: String, paused: Boolean): String {
        if (paused) return "已暂停"
        val trimmed = raw.trim()
        return when {
            trimmed.isEmpty() -> "投影中"
            trimmed.contains("导航") -> "导航"
            trimmed.contains("歌词") -> "歌词"
            trimmed.contains("音乐") -> "音乐"
            trimmed.contains("阅读") -> "阅读"
            trimmed.length <= 6 -> trimmed
            else -> trimmed.take(5) + "…"
        }
    }

    private fun getScreenWidth(): Int = windowManager.currentWindowMetrics.bounds.width()

    private fun getSafeVerticalRange(windowHeight: Int): IntRange {
        val metrics = windowManager.currentWindowMetrics
        val screenH = metrics.bounds.height()
        val insets = metrics.windowInsets.getInsetsIgnoringVisibility(
            WindowInsets.Type.statusBars() or
                WindowInsets.Type.navigationBars() or
                WindowInsets.Type.displayCutout(),
        )
        val minY = (insets.top + dp(12f) - shadowPadPx).coerceAtLeast(0)
        val maxY = (screenH - insets.bottom - dp(12f) - windowHeight + shadowPadPx)
            .coerceAtLeast(minY)
        return minY..maxY
    }

    private fun leftEdgeX(): Int = edgeMarginPx - shadowPadPx

    private fun rightEdgeX(windowWidth: Int): Int =
        getScreenWidth() - edgeMarginPx + shadowPadPx - windowWidth

    private fun yFromFraction(fraction: Float, windowHeight: Int): Int {
        val range = getSafeVerticalRange(windowHeight)
        val span = (range.last - range.first).coerceAtLeast(0)
        return (range.first + span * fraction.coerceIn(0f, 1f)).roundToInt()
    }

    private fun fractionFromY(y: Int, windowHeight: Int): Float {
        val range = getSafeVerticalRange(windowHeight)
        val span = range.last - range.first
        if (span <= 0) return DEFAULT_Y_FRACTION
        return ((y - range.first).toFloat() / span.toFloat()).coerceIn(0f, 1f)
    }

    private fun createPillButtonBackground(fillColor: Int, rippleColor: Int): Drawable {
        val content = GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = dpF(15f)
            setColor(fillColor)
        }
        val mask = GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = dpF(15f)
            setColor(Color.WHITE)
        }
        return RippleDrawable(ColorStateList.valueOf(rippleColor), content, mask)
    }

    private fun createCircleRippleBackground(rippleColor: Int): Drawable {
        val mask = GradientDrawable().apply {
            shape = GradientDrawable.OVAL
            setColor(Color.WHITE)
        }
        return RippleDrawable(ColorStateList.valueOf(rippleColor), null, mask)
    }

    private fun dpF(value: Float): Float = value * resources.displayMetrics.density

    private fun dp(value: Float): Int = dpF(value).roundToInt()

    /**
     * Root container that auto-collapses the expanded pill on outside screen touches
     * without intercepting touches destined for underlying apps.
     */
    private inner class OverlayRootLayout(context: Context) : FrameLayout(context) {
        override fun dispatchTouchEvent(ev: MotionEvent): Boolean {
            if (ev.actionMasked == MotionEvent.ACTION_OUTSIDE && isExpanded) {
                collapseToOrb(animate = true)
                return true
            }
            return super.dispatchTouchEvent(ev)
        }
    }

    /**
     * Custom-drawn 48dp obsidian orb with Atmospheric Emerald active ring + AR glasses
     * waveguide glyph, or muted silver ring + minimal pause bars when paused.
     */
    private inner class OrbCanvasView(context: Context) : View(context) {
        var isPaused: Boolean = false
        var pulsePhase: Float = 0f

        private val bgPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.FILL
            color = COLOR_ORB_FILL
        }
        private val innerRimPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            color = 0x12FFFFFF
            strokeWidth = dpF(0.75f)
        }
        private val ringPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeWidth = dpF(1.5f)
        }
        private val glassesPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            color = COLOR_ICON_WHITE
            strokeWidth = dpF(1.65f)
            strokeCap = Paint.Cap.ROUND
            strokeJoin = Paint.Join.ROUND
        }
        private val emeraldHaloPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.FILL
            color = COLOR_EMERALD
        }
        private val emeraldCorePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.FILL
            color = COLOR_EMERALD
        }
        private val pauseBarPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.FILL
            color = 0xE6F2F5F4.toInt()
        }

        private val leftRect = RectF()
        private val rightRect = RectF()
        private val bridgePath = Path()

        override fun performClick(): Boolean {
            super.performClick()
            return true
        }

        override fun onDraw(canvas: Canvas) {
            val w = width.toFloat()
            val h = height.toFloat()
            val cx = w / 2f
            val cy = h / 2f
            val radius = min(w, h) / 2f

            // Obsidian circular body + ultra-subtle inner rim
            canvas.drawCircle(cx, cy, radius, bgPaint)
            canvas.drawCircle(cx, cy, radius - dpF(2.2f), innerRimPaint)

            val ringRadius = radius - ringPaint.strokeWidth / 2f - 0.5f

            if (!isPaused) {
                val breath = 0.5f + 0.5f * sin(pulsePhase * 2.0 * PI).toFloat()

                // Atmospheric Emerald ring with subtle breathing luminance
                ringPaint.color = COLOR_EMERALD
                ringPaint.alpha = (205 + (50 * breath)).roundToInt().coerceIn(0, 255)
                canvas.drawCircle(cx, cy, ringRadius, ringPaint)

                // Minimal custom-drawn AR glasses glyph
                val lensW = dpF(8.6f)
                val lensH = dpF(8.4f)
                val gapHalf = dpF(1.7f)
                val corner = dpF(2.5f)

                leftRect.set(
                    cx - gapHalf - lensW,
                    cy - lensH / 2f,
                    cx - gapHalf,
                    cy + lensH / 2f,
                )
                rightRect.set(
                    cx + gapHalf,
                    cy - lensH / 2f,
                    cx + gapHalf + lensW,
                    cy + lensH / 2f,
                )
                canvas.drawRoundRect(leftRect, corner, corner, glassesPaint)
                canvas.drawRoundRect(rightRect, corner, corner, glassesPaint)

                bridgePath.reset()
                bridgePath.moveTo(cx - gapHalf, cy - dpF(0.7f))
                bridgePath.quadTo(cx, cy - dpF(2.1f), cx + gapHalf, cy - dpF(0.7f))
                canvas.drawPath(bridgePath, glassesPaint)

                // Glowing waveguide projection dot inside right optical lens
                val dotCx = rightRect.centerX()
                val dotCy = rightRect.centerY()
                emeraldHaloPaint.alpha = (32 + (58 * breath)).roundToInt().coerceIn(0, 255)
                canvas.drawCircle(dotCx, dotCy, dpF(2.6f + 0.9f * breath), emeraldHaloPaint)
                canvas.drawCircle(dotCx, dotCy, dpF(1.6f), emeraldCorePaint)
            } else {
                // Muted silver paused ring
                ringPaint.color = COLOR_PAUSED_RING
                canvas.drawCircle(cx, cy, ringRadius, ringPaint)

                // Crisp minimal dual pause bars
                val barW = dpF(3.2f)
                val barH = dpF(13f)
                val gapHalf = dpF(2.1f)
                val corner = dpF(1.6f)

                leftRect.set(
                    cx - gapHalf - barW,
                    cy - barH / 2f,
                    cx - gapHalf,
                    cy + barH / 2f,
                )
                rightRect.set(
                    cx + gapHalf,
                    cy - barH / 2f,
                    cx + gapHalf + barW,
                    cy + barH / 2f,
                )
                canvas.drawRoundRect(leftRect, corner, corner, pauseBarPaint)
                canvas.drawRoundRect(rightRect, corner, corner, pauseBarPaint)
            }
        }
    }

    /**
     * Minimal status indicator dot inside the expanded capsule.
     */
    private inner class StatusDotView(context: Context) : View(context) {
        var isPaused: Boolean = false

        private val haloPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.FILL
            color = 0x3D5CE0B0
        }
        private val corePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.FILL
        }

        override fun onDraw(canvas: Canvas) {
            val cx = width / 2f
            val cy = height / 2f
            if (!isPaused) {
                canvas.drawCircle(cx, cy, dpF(4.8f), haloPaint)
                corePaint.color = COLOR_EMERALD
            } else {
                corePaint.color = COLOR_PAUSED_DOT
            }
            canvas.drawCircle(cx, cy, dpF(3.0f), corePaint)
        }
    }

    /**
     * Minimal directional chevron icon pointing toward the docked screen edge to collapse.
     */
    private inner class CollapseIconView(context: Context) : View(context) {
        var dockedRight: Boolean = true

        private val strokePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            color = 0x99F2F5F4.toInt()
            strokeWidth = dpF(1.6f)
            strokeCap = Paint.Cap.ROUND
            strokeJoin = Paint.Join.ROUND
        }
        private val chevronPath = Path()

        override fun onDraw(canvas: Canvas) {
            val cx = width / 2f
            val cy = height / 2f
            val halfW = dpF(2.4f)
            val halfH = dpF(4.2f)

            chevronPath.reset()
            if (dockedRight) {
                chevronPath.moveTo(cx - halfW, cy - halfH)
                chevronPath.lineTo(cx + halfW, cy)
                chevronPath.lineTo(cx - halfW, cy + halfH)
            } else {
                chevronPath.moveTo(cx + halfW, cy - halfH)
                chevronPath.lineTo(cx - halfW, cy)
                chevronPath.lineTo(cx + halfW, cy + halfH)
            }
            canvas.drawPath(chevronPath, strokePaint)
        }
    }
}
