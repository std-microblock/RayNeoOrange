package com.rayneoorange.os.ui

import android.content.pm.PackageManager
import android.os.Build
import android.widget.Toast
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.BluetoothSearching
import androidx.compose.material.icons.rounded.AutoStories
import androidx.compose.material.icons.rounded.Bluetooth
import androidx.compose.material.icons.rounded.BluetoothConnected
import androidx.compose.material.icons.rounded.ChevronRight
import androidx.compose.material.icons.rounded.DisplaySettings
import androidx.compose.material.icons.rounded.MusicNote
import androidx.compose.material.icons.rounded.Navigation
import androidx.compose.material.icons.rounded.NotificationsNone
import androidx.compose.material.icons.rounded.Sensors
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material.icons.rounded.WbSunny
import androidx.compose.material3.BottomSheetDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.rayneoorange.os.OrangeApplication
import com.rayneoorange.os.R
import com.rayneoorange.os.ble.GlassesBleClient
import com.rayneoorange.os.protocol.OrangeProtocol
import com.rayneoorange.os.ui.theme.HairlineDivider
import com.rayneoorange.os.ui.theme.LiveDot
import com.rayneoorange.os.ui.theme.MonoIconCircle
import com.rayneoorange.os.ui.theme.OrangeColors
import com.rayneoorange.os.ui.theme.SegmentedPillControl
import com.rayneoorange.os.ui.theme.SettingToggleRow
import com.rayneoorange.os.ui.theme.SurfaceBlock
import com.rayneoorange.os.ui.theme.WaveguideSlider
import com.rayneoorange.os.ui.theme.rememberNotificationAccessGranted
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlin.math.roundToInt

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun GlassesTab(
    app: OrangeApplication,
    hasBlePermissions: Boolean,
    onRequestPermissions: () -> Unit,
    onOpenDevicePicker: () -> Unit,
    onOpenAppDetail: (AppDetailRoute) -> Unit,
) {
    val context = LocalContext.current
    val uiScope = rememberCoroutineScope()

    val connState by app.bleClient.connectionState.collectAsState()
    val connectedInfo by app.bleClient.connectedDevice.collectAsState()
    val scannedDevices by app.bleClient.scannedDevices.collectAsState()
    val rssi by app.bleClient.lastRssiDbm.collectAsState()
    val gs by app.bleClient.glassesStatus.collectAsState()
    val telemetry by app.parsedLiveTelemetry.collectAsState()
    val settings by app.settingsStore.state.collectAsState()
    val projecting by app.projectionActive.collectAsState()
    val pausedByPhoneWake by app.projectionPausedByPhoneWake.collectAsState()
    val liveNav by app.navCollector.liveNavSummary.collectAsState()
    val navDemo by app.navCollector.demoActive.collectAsState()
    val musicMeta by app.musicCollector.currentMeta.collectAsState()
    val musicDemo by app.musicCollector.demoActive.collectAsState()
    val legadoBooks by app.bookshelf.legadoBooks.collectAsState()
    val activeLegadoBookUrl by app.bookshelf.activeLegadoBookUrl.collectAsState()
    val activeBookTitleRaw by app.bookshelf.activeBookTitle.collectAsState()
    val listenerEnabled by rememberNotificationAccessGranted()

    val activeBookTitle: String? = activeBookTitleRaw

    var showOpticalSheet by remember { mutableStateOf(false) }
    var showInteractionSheet by remember { mutableStateOf(false) }

    val s = settings.settingsSync
    val isConnected = connState == GlassesBleClient.ConnectionState.CONNECTED ||
        connState == GlassesBleClient.ConnectionState.AUTHENTICATED
    val isConnectingOrScanning = connState == GlassesBleClient.ConnectionState.CONNECTING ||
        connState == GlassesBleClient.ConnectionState.SCANNING
    val isCasting = (projecting || gs.handoffActive) && !pausedByPhoneWake
    val hasLiveRssi = isConnected && rssi > -99

    val deviceTitle = remember(connectedInfo, isConnected) {
        if (isConnected) {
            connectedInfo?.name?.takeIf { it.isNotBlank() } ?: "RayNeo X3"
        } else {
            "RayNeo X3"
        }
    }

    val enabledNotifyCount = remember(context, settings.notifyAllowedPackages) {
        val pm = context.packageManager
        val selfPkg = context.packageName
        settings.notifyAllowedPackages.count { pkg ->
            pkg.isNotBlank() && pkg != selfPkg && runCatching {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    pm.getApplicationInfo(pkg, PackageManager.ApplicationInfoFlags.of(0L))
                } else {
                    @Suppress("DEPRECATION")
                    pm.getApplicationInfo(pkg, 0)
                }
                true
            }.getOrDefault(false)
        }
    }

    val curBriPct = OrangeProtocol.brightnessWireToPct(s.brightness)
    var briFraction by remember(curBriPct) {
        mutableFloatStateOf((curBriPct / 100f).coerceIn(0.05f, 1f))
    }
    var lastBriPushMs by remember { mutableLongStateOf(0L) }

    val pushBrightnessFraction: (Float, Boolean) -> Unit = { frac, force ->
        val clamped = frac.coerceIn(0.05f, 1f)
        briFraction = clamped
        val now = System.currentTimeMillis()
        if (force || now - lastBriPushMs >= 120L) {
            lastBriPushMs = now
            val pct = (clamped * 100f).roundToInt().coerceIn(5, 100)
            val wire = OrangeProtocol.brightnessPctToWire(pct)
            app.pushSettingsNow { it.copy(brightness = wire) }
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 16.dp),
    ) {
        // 1. Official RayNeo-Style Top Bar over Atmospheric Emerald Glow
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(top = 8.dp, bottom = 14.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Row(
                modifier = Modifier
                    .clip(RoundedCornerShape(12.dp))
                    .clickable(onClick = onOpenDevicePicker)
                    .padding(end = 8.dp, top = 4.dp, bottom = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                MinimalStaggeredMenuIcon(
                    tint = OrangeColors.IconMono,
                    modifier = Modifier.size(22.dp),
                )
                Text(
                    text = deviceTitle,
                    style = MaterialTheme.typography.titleLarge.copy(
                        fontSize = 21.sp,
                        fontWeight = FontWeight.Normal,
                    ),
                    color = OrangeColors.InkPrimary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }

            // Right subtle translucent monochrome circular quick button
            Box(
                modifier = Modifier
                    .size(38.dp)
                    .clip(CircleShape)
                    .background(Color(0x2AFFFFFF))
                    .clickable {
                        if (isConnected) {
                            uiScope.launch(Dispatchers.IO) {
                                app.bleClient.sendHandoff(OrangeProtocol.HandoffCmd.WAKE_HOME)
                            }
                            Toast.makeText(context, "已唤醒眼镜主页", Toast.LENGTH_SHORT).show()
                        } else if (!hasBlePermissions) {
                            onRequestPermissions()
                        } else {
                            app.bleClient.startScan(includeAll = false)
                        }
                    },
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = if (isConnected) {
                        Icons.Rounded.BluetoothConnected
                    } else {
                        Icons.AutoMirrored.Rounded.BluetoothSearching
                    },
                    contentDescription = if (isConnected) "唤醒眼镜" else "搜索眼镜",
                    tint = OrangeColors.IconMono,
                    modifier = Modifier.size(19.dp),
                )
            }
        }

        // 2. Hero Product Showcase Card (Dot-matrix backdrop + Studio 3D Render + Clean Bottom Status)
        val batL = gs.batLeft.takeIf { it > 0 } ?: telemetry?.batteryLeftPct?.takeIf { it > 0 }
        val batR = gs.batRight.takeIf { it > 0 } ?: telemetry?.batteryRightPct?.takeIf { it > 0 }
        val wearLabel = when {
            gs.worn -> "佩戴中"
            telemetry?.templeOpen == false -> "已折叠"
            else -> "已展开"
        }

        HeroGlassesShowcaseCard(
            isConnected = isConnected,
            isConnectingOrScanning = isConnectingOrScanning,
            isCasting = isCasting,
            batLeft = batL,
            batRight = batR,
            wearLabel = wearLabel,
            onConnectClick = {
                if (!hasBlePermissions) {
                    onRequestPermissions()
                } else {
                    app.bleClient.startScan(includeAll = false)
                }
            },
            onStatusClick = onOpenDevicePicker,
        )

        // Inline clean monochrome nearby devices when disconnected & discovered (ZERO nested cards)
        if (!isConnected && scannedDevices.isNotEmpty()) {
            Spacer(Modifier.height(10.dp))
            SurfaceBlock(
                cornerRadius = 20.dp,
                contentPadding = PaddingValues(horizontal = 14.dp, vertical = 10.dp),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 2.dp, vertical = 4.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = "附近可连接设备 (${scannedDevices.size})",
                        style = MaterialTheme.typography.labelMedium,
                        color = OrangeColors.InkSecondary,
                    )
                    Text(
                        text = "全部",
                        style = MaterialTheme.typography.labelMedium,
                        color = OrangeColors.InkPrimary,
                        modifier = Modifier
                            .clip(RoundedCornerShape(6.dp))
                            .clickable(onClick = onOpenDevicePicker)
                            .padding(horizontal = 6.dp, vertical = 2.dp),
                    )
                }

                val inlineDevices = scannedDevices.take(3)
                inlineDevices.forEachIndexed { idx, dev ->
                    if (idx > 0) {
                        HairlineDivider(insetStart = 46.dp)
                    }
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(12.dp))
                            .clickable {
                                app.bleClient.stopScan()
                                uiScope.launch(Dispatchers.IO) {
                                    runCatching {
                                        app.bleClient.connectAndAuth(dev.device)
                                    }.onFailure {
                                        app.appendLog("[ERR] 连接失败: ${it.message}")
                                    }
                                }
                            }
                            .padding(vertical = 9.dp),
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        MonoIconCircle(
                            icon = Icons.Rounded.Bluetooth,
                            active = dev.isHighlighted,
                            size = 32.dp,
                            iconSize = 16.dp,
                        )
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(1.dp),
                        ) {
                            Text(
                                text = dev.name.ifBlank { "RayNeo 眼镜" },
                                style = MaterialTheme.typography.bodyMedium,
                                color = OrangeColors.InkPrimary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = if (dev.isBonded) "已配对 · 轻点即连" else dev.address,
                                style = MaterialTheme.typography.labelSmall,
                                color = OrangeColors.InkTertiary,
                                maxLines = 1,
                            )
                        }
                        SignalStrengthBars(rssi = dev.rssi, highlighted = dev.isHighlighted)
                        Spacer(Modifier.width(4.dp))
                        Text(
                            text = "连接",
                            style = MaterialTheme.typography.labelMedium,
                            color = OrangeColors.Emerald,
                        )
                    }
                }
            }
        }

        Spacer(Modifier.height(14.dp))

        // 3. Iconic 3-Pill Quick-Control Strip Directly Under Hero (Official RayNeo signature)
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .height(54.dp),
            horizontalArrangement = Arrangement.spacedBy(10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            BrightnessCapsulePill(
                fraction = briFraction,
                onFractionChange = { f -> pushBrightnessFraction(f, false) },
                onCommit = { pushBrightnessFraction(briFraction, true) },
                modifier = Modifier
                    .weight(1.9f)
                    .fillMaxHeight(),
            )

            QuickControlIconPill(
                icon = Icons.Rounded.DisplaySettings,
                contentDescription = "显示与光学",
                onClick = { showOpticalSheet = true },
                modifier = Modifier
                    .weight(0.95f)
                    .fillMaxHeight(),
            )

            QuickControlIconPill(
                icon = Icons.Rounded.Settings,
                contentDescription = "交互与协同",
                onClick = { showInteractionSheet = true },
                modifier = Modifier
                    .weight(0.95f)
                    .fillMaxHeight(),
            )
        }

        Spacer(Modifier.height(14.dp))

        // 4. Clean 2-Column RayNeo Bento App Grid (tapping any app enters its dedicated detail page)
        val curNav = liveNav
        val navActive = curNav != null || navDemo
        val navSubtitle = when {
            !navDemo && curNav != null -> {
                val road = curNav.roadName.ifBlank { "导航中" }
                "$road · ${formatDetailDist(curNav.distToTurnM)}"
            }
            navDemo -> "导航演示流进行中"
            else -> "高德实时导航 · ${if (settings.navDisplayMode == OrangeProtocol.NavDisplayMode.LITE) "极简" else "3D"}"
        }

        val musicPlaying = musicMeta?.playing == true || musicDemo
        val musicSubtitle = musicMeta?.title?.takeIf { it.isNotBlank() }
            ?: settings.musicStyle.layoutMode.label

        val recentLegadoBook = remember(legadoBooks, activeLegadoBookUrl) {
            legadoBooks.firstOrNull { it.bookUrl == activeLegadoBookUrl }
                ?: legadoBooks.maxByOrNull { it.durChapterTime }
        }
        val readerActive = activeLegadoBookUrl != null
        val readerSubtitle = activeBookTitle?.takeIf { it.isNotBlank() }
            ?: recentLegadoBook?.name?.takeIf { it.isNotBlank() }
            ?: "连接 Legado 同步"

        val notifyActive = listenerEnabled && enabledNotifyCount > 0
        val notifySubtitle = when {
            !listenerEnabled -> "需授权通知访问"
            enabledNotifyCount > 0 -> "已启用 $enabledNotifyCount 个应用"
            else -> "轻点选择推送应用"
        }

        val handoffSubtitle = buildString {
            append(if (settings.strictForegroundHandoff) "严格前台检测" else "全场景流转")
            if (settings.floatingBallEnabled) {
                append(" · 悬浮球")
            }
        }
        val handoffTrailingStatus = when {
            !settings.earTouchEnabled -> "已关闭"
            hasLiveRssi -> "$rssi dBm"
            else -> "已开启"
        }

        Column(verticalArrangement = Arrangement.spacedBy(14.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                BentoAppTile(
                    title = "AR 导航",
                    subtitle = navSubtitle,
                    icon = Icons.Rounded.Navigation,
                    active = navActive,
                    onClick = { onOpenAppDetail(AppDetailRoute.NAV) },
                    modifier = Modifier.weight(1f),
                )
                BentoAppTile(
                    title = "QQ 音乐",
                    subtitle = musicSubtitle,
                    icon = Icons.Rounded.MusicNote,
                    active = musicPlaying,
                    onClick = { onOpenAppDetail(AppDetailRoute.MUSIC) },
                    modifier = Modifier.weight(1f),
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                BentoAppTile(
                    title = "阅读",
                    subtitle = readerSubtitle,
                    icon = Icons.Rounded.AutoStories,
                    active = readerActive,
                    onClick = { onOpenAppDetail(AppDetailRoute.READER) },
                    modifier = Modifier.weight(1f),
                )
                BentoAppTile(
                    title = "消息通知",
                    subtitle = notifySubtitle,
                    icon = Icons.Rounded.NotificationsNone,
                    active = notifyActive,
                    onClick = { onOpenAppDetail(AppDetailRoute.NOTIFICATIONS) },
                    modifier = Modifier.weight(1f),
                )
            }

            // Full-width sleek Bento tile for 贴耳流转 & 悬浮球
            BentoWideAppTile(
                title = "贴耳流转",
                subtitle = handoffSubtitle,
                trailingStatus = handoffTrailingStatus,
                icon = Icons.Rounded.Sensors,
                active = settings.earTouchEnabled,
                onClick = { onOpenAppDetail(AppDetailRoute.HANDOFF) },
            )
        }

        // Generous bottom clearance so scrolling never hides behind the floating capsule
        Spacer(Modifier.height(120.dp))
        Spacer(Modifier.navigationBarsPadding())
    }

    // Modal Sheet 1: 显示与光学
    if (showOpticalSheet) {
        val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
        ModalBottomSheet(
            onDismissRequest = { showOpticalSheet = false },
            sheetState = sheetState,
            containerColor = OrangeColors.SurfaceSheet,
            dragHandle = {
                BottomSheetDefaults.DragHandle(color = OrangeColors.InkTertiary.copy(alpha = 0.55f))
            },
        ) {
            OpticalDisplaySheetContent(
                settings = s,
                debugHudEnabled = settings.debugHud,
                onSelectDistancePreset = { preset ->
                    app.pushSettingsNow { it.copy(distancePreset = preset) }
                },
                onUpdateParallax = { pct ->
                    app.pushSettingsNow { it.copy(parallaxPct = pct) }
                },
                onToggleLightHome = { enabled ->
                    app.pushSettingsNow { it.copy(lightHome = enabled) }
                },
                onToggleDebugHud = { enabled ->
                    app.setDebugHudEnabled(enabled)
                },
            )
        }
    }

    // Modal Sheet 2: 交互与协同
    if (showInteractionSheet) {
        val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
        ModalBottomSheet(
            onDismissRequest = { showInteractionSheet = false },
            sheetState = sheetState,
            containerColor = OrangeColors.SurfaceSheet,
            dragHandle = {
                BottomSheetDefaults.DragHandle(color = OrangeColors.InkTertiary.copy(alpha = 0.55f))
            },
        ) {
            InteractionSyncSheetContent(
                settings = s,
                handoffStatusText = if (settings.earTouchEnabled) "已开启" else "已关闭",
                notifyStatusText = if (!listenerEnabled) "待授权" else "已开 $enabledNotifyCount 个",
                onSelectWakeMode = { mode ->
                    app.pushSettingsNow { it.copy(wakeMode = mode) }
                },
                onUpdateWakeAngle = { deg ->
                    app.pushSettingsNow { it.copy(wakeAngleDeg = deg) }
                },
                onSelectTapSensitivity = { level ->
                    app.pushSettingsNow { it.copy(tapSensitivity = level) }
                },
                onOpenHandoffDetail = {
                    showInteractionSheet = false
                    onOpenAppDetail(AppDetailRoute.HANDOFF)
                },
                onOpenNotifyDetail = {
                    showInteractionSheet = false
                    onOpenAppDetail(AppDetailRoute.NOTIFICATIONS)
                },
            )
        }
    }
}

@Composable
private fun HeroGlassesShowcaseCard(
    isConnected: Boolean,
    isConnectingOrScanning: Boolean,
    isCasting: Boolean,
    batLeft: Int?,
    batRight: Int?,
    wearLabel: String,
    onConnectClick: () -> Unit,
    onStatusClick: () -> Unit,
) {
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .height(252.dp)
            .clip(RoundedCornerShape(24.dp))
            .background(
                brush = Brush.verticalGradient(
                    colorStops = arrayOf(
                        0.00f to OrangeColors.HeroCardTop,
                        0.58f to OrangeColors.HeroCardMid,
                        1.00f to OrangeColors.HeroCardBottom,
                    ),
                ),
            ),
    ) {
        // Subtle Dot-Matrix Texture matching Official RayNeo Hero Card
        Canvas(modifier = Modifier.fillMaxSize()) {
            val spacing = 7.dp.toPx()
            val dotRadius = 0.85.dp.toPx()
            val fadeEndY = size.height * 0.78f
            var y = spacing
            while (y < fadeEndY) {
                val yFactor = (1f - (y / fadeEndY)).coerceIn(0f, 1f)
                val alpha = 0.14f * yFactor
                var x = spacing
                while (x < size.width - spacing * 0.5f) {
                    drawCircle(
                        color = OrangeColors.HeroDotMatrix.copy(alpha = alpha),
                        radius = dotRadius,
                        center = Offset(x, y),
                    )
                    x += spacing
                }
                y += spacing
            }
        }

        // Studio 3D RayNeo X3 Product Render with Soft Seamless Edge Feathering
        Image(
            painter = painterResource(id = R.drawable.hero_rayneo_x3),
            contentDescription = "RayNeo X3 智能眼镜",
            contentScale = ContentScale.Fit,
            modifier = Modifier
                .fillMaxWidth()
                .height(198.dp)
                .align(Alignment.TopCenter)
                .padding(top = 12.dp, start = 14.dp, end = 14.dp)
                .graphicsLayer { compositingStrategy = CompositingStrategy.Offscreen }
                .drawWithContent {
                    drawContent()
                    drawRect(
                        brush = Brush.horizontalGradient(
                            colorStops = arrayOf(
                                0.00f to Color.Transparent,
                                0.10f to Color.Black,
                                0.90f to Color.Black,
                                1.00f to Color.Transparent,
                            ),
                        ),
                        blendMode = BlendMode.DstIn,
                    )
                    drawRect(
                        brush = Brush.verticalGradient(
                            colorStops = arrayOf(
                                0.00f to Color.Transparent,
                                0.12f to Color.Black,
                                0.82f to Color.Black,
                                1.00f to Color.Transparent,
                            ),
                        ),
                        blendMode = BlendMode.DstIn,
                    )
                },
        )

        // Centered Clean Monochrome Status Footer
        Box(
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .padding(bottom = 18.dp, start = 16.dp, end = 16.dp),
            contentAlignment = Alignment.Center,
        ) {
            when {
                isConnected -> {
                    Row(
                        modifier = Modifier
                            .clip(RoundedCornerShape(999.dp))
                            .clickable(onClick = onStatusClick)
                            .padding(horizontal = 12.dp, vertical = 5.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        LiveDot(
                            color = OrangeColors.Emerald,
                            pulsing = isCasting,
                            size = 5.5.dp,
                        )
                        val leftStr = batLeft?.let { "$it%" } ?: "--%"
                        val rightStr = batRight?.let { "$it%" } ?: "--%"
                        Text(
                            text = "已连接 · 左 $leftStr  右 $rightStr · $wearLabel",
                            style = MaterialTheme.typography.bodyMedium.copy(
                                fontSize = 13.5.sp,
                                fontFeatureSettings = "tnum",
                            ),
                            color = Color(0xFFD8E5E0),
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
                isConnectingOrScanning -> {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(7.dp),
                    ) {
                        LiveDot(
                            color = OrangeColors.Emerald,
                            pulsing = true,
                            size = 5.5.dp,
                        )
                        Text(
                            text = "蓝牙连接中…",
                            style = MaterialTheme.typography.bodyMedium.copy(fontSize = 14.sp),
                            color = Color(0xFFD8E5E0),
                        )
                    }
                }
                else -> {
                    Surface(
                        modifier = Modifier
                            .clip(RoundedCornerShape(999.dp))
                            .clickable(onClick = onConnectClick),
                        shape = RoundedCornerShape(999.dp),
                        color = Color(0xCC122822),
                        border = BorderStroke(0.5.dp, Color(0xFF284F43)),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 16.dp, vertical = 7.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.Bluetooth,
                                contentDescription = null,
                                tint = OrangeColors.EmeraldInk,
                                modifier = Modifier.size(15.dp),
                            )
                            Text(
                                text = "点击连接眼镜",
                                style = MaterialTheme.typography.labelMedium.copy(fontSize = 13.sp),
                                color = OrangeColors.EmeraldInk,
                            )
                        }
                    }
                }
            }
        }
    }
}

/**
 * Wide interactive brightness capsule matching Official RayNeo design:
 * `#1A1A1E` track + Deep Optical Emerald `#144A3C` proportional fill + subtle right-side ticks +
 * monochrome sun icon & `%` label. Supports both horizontal drag and tap.
 */
@Composable
private fun BrightnessCapsulePill(
    fraction: Float,
    onFractionChange: (Float) -> Unit,
    onCommit: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val currentOnChange by rememberUpdatedState(onFractionChange)
    val currentOnCommit by rememberUpdatedState(onCommit)
    val clamped = fraction.coerceIn(0.05f, 1f)
    val pct = (clamped * 100f).roundToInt()

    Box(
        modifier = modifier
            .clip(RoundedCornerShape(18.dp))
            .background(Color(0xFF1A1A1E))
            .pointerInput(Unit) {
                detectTapGestures { offset ->
                    val next = (offset.x / size.width.coerceAtLeast(1)).coerceIn(0.05f, 1f)
                    currentOnChange(next)
                    currentOnCommit()
                }
            }
            .pointerInput(Unit) {
                detectHorizontalDragGestures(
                    onDragStart = { offset ->
                        val next = (offset.x / size.width.coerceAtLeast(1)).coerceIn(0.05f, 1f)
                        currentOnChange(next)
                    },
                    onHorizontalDrag = { change, _ ->
                        change.consume()
                        val next = (change.position.x / size.width.coerceAtLeast(1)).coerceIn(0.05f, 1f)
                        currentOnChange(next)
                    },
                    onDragEnd = { currentOnCommit() },
                    onDragCancel = { currentOnCommit() },
                )
            },
    ) {
        Canvas(modifier = Modifier.fillMaxSize()) {
            val fillWidth = (size.width * clamped).coerceIn(0f, size.width)

            val tickCount = 12
            val tickStartX = size.width * 0.12f
            val tickEndX = size.width * 0.92f
            val tickSpan = (tickEndX - tickStartX).coerceAtLeast(1f)
            val tickH = 10.dp.toPx()
            val tickW = 1.4.dp.toPx()
            val tickY = (size.height - tickH) / 2f

            for (i in 0 until tickCount) {
                val tx = tickStartX + (tickSpan * i / (tickCount - 1))
                if (tx > fillWidth + 5.dp.toPx()) {
                    drawRoundRect(
                        color = Color(0xFF33333A),
                        topLeft = Offset(tx, tickY),
                        size = Size(tickW, tickH),
                        cornerRadius = CornerRadius(tickW / 2f, tickW / 2f),
                    )
                }
            }

            if (fillWidth > 0f) {
                drawRect(
                    color = OrangeColors.EmeraldFill,
                    topLeft = Offset.Zero,
                    size = Size(fillWidth, size.height),
                )
            }
        }

        Row(
            modifier = Modifier
                .align(Alignment.CenterStart)
                .padding(start = 15.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            Icon(
                imageVector = Icons.Rounded.WbSunny,
                contentDescription = "亮度",
                tint = Color(0xFFD6EAE3),
                modifier = Modifier.size(19.dp),
            )
            Text(
                text = "$pct%",
                style = MaterialTheme.typography.labelMedium.copy(
                    fontSize = 12.5.sp,
                    fontFeatureSettings = "tnum",
                ),
                color = Color(0xFFC9E2D9),
            )
        }
    }
}

@Composable
private fun QuickControlIconPill(
    icon: ImageVector,
    contentDescription: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Box(
        modifier = modifier
            .clip(RoundedCornerShape(18.dp))
            .background(Color(0xFF1A1A1E))
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            imageVector = icon,
            contentDescription = contentDescription,
            tint = OrangeColors.IconMono,
            modifier = Modifier.size(21.dp),
        )
    }
}

/**
 * Clean 2-column RayNeo Monochrome Bento App Tile (`#141416`, `20dp` radius, borderless):
 * monochrome icon well + subtle emerald active dot + crisp title + concise 1-line live status.
 */
@Composable
private fun BentoAppTile(
    title: String,
    subtitle: String,
    icon: ImageVector,
    active: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    SurfaceBlock(
        modifier = modifier.height(124.dp),
        cornerRadius = 20.dp,
        contentPadding = PaddingValues(16.dp),
        onClick = onClick,
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.Top,
        ) {
            MonoIconCircle(
                icon = icon,
                active = active,
                size = 38.dp,
                iconSize = 19.dp,
            )
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
                modifier = Modifier.padding(top = 4.dp),
            ) {
                if (active) {
                    Box(
                        modifier = Modifier
                            .size(6.dp)
                            .clip(CircleShape)
                            .background(OrangeColors.Emerald),
                    )
                }
                Icon(
                    imageVector = Icons.Rounded.ChevronRight,
                    contentDescription = null,
                    tint = OrangeColors.InkTertiary.copy(alpha = 0.7f),
                    modifier = Modifier.size(16.dp),
                )
            }
        }

        Spacer(Modifier.weight(1f))

        Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
            Text(
                text = title,
                style = MaterialTheme.typography.titleMedium.copy(
                    fontSize = 16.sp,
                    fontWeight = FontWeight.Normal,
                ),
                color = OrangeColors.InkPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                text = subtitle,
                style = MaterialTheme.typography.labelSmall.copy(
                    fontSize = 12.sp,
                    fontFeatureSettings = "tnum",
                ),
                color = if (active) OrangeColors.Emerald else OrangeColors.InkSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

/**
 * Full-width sleek RayNeo Monochrome Bento Tile for Ear-Touch Handoff & Floating Ball controls.
 */
@Composable
private fun BentoWideAppTile(
    title: String,
    subtitle: String,
    trailingStatus: String,
    icon: ImageVector,
    active: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    SurfaceBlock(
        modifier = modifier.fillMaxWidth(),
        cornerRadius = 20.dp,
        contentPadding = PaddingValues(horizontal = 16.dp, vertical = 16.dp),
        onClick = onClick,
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            MonoIconCircle(
                icon = icon,
                active = active,
                size = 40.dp,
                iconSize = 20.dp,
            )
            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Text(
                    text = title,
                    style = MaterialTheme.typography.titleMedium.copy(
                        fontSize = 16.sp,
                        fontWeight = FontWeight.Normal,
                    ),
                    color = OrangeColors.InkPrimary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = subtitle,
                    style = MaterialTheme.typography.labelSmall.copy(fontSize = 12.sp),
                    color = OrangeColors.InkSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                if (active) {
                    Box(
                        modifier = Modifier
                            .size(6.dp)
                            .clip(CircleShape)
                            .background(OrangeColors.Emerald),
                    )
                }
                Text(
                    text = trailingStatus,
                    style = MaterialTheme.typography.labelSmall.copy(
                        fontSize = 12.sp,
                        fontFeatureSettings = "tnum",
                    ),
                    color = if (active) OrangeColors.Emerald else OrangeColors.InkTertiary,
                    maxLines = 1,
                )
                Icon(
                    imageVector = Icons.Rounded.ChevronRight,
                    contentDescription = null,
                    tint = OrangeColors.InkTertiary.copy(alpha = 0.7f),
                    modifier = Modifier.size(16.dp),
                )
            }
        }
    }
}

/**
 * Minimalist 3-bar left-aligned menu icon matching Official RayNeo top bar.
 */
@Composable
private fun MinimalStaggeredMenuIcon(
    tint: Color,
    modifier: Modifier = Modifier,
) {
    Canvas(modifier = modifier) {
        val stroke = 1.9.dp.toPx()
        val xStart = size.width * 0.12f
        val y1 = size.height * 0.28f
        val y2 = size.height * 0.50f
        val y3 = size.height * 0.72f
        drawLine(
            color = tint,
            start = Offset(xStart, y1),
            end = Offset(size.width * 0.88f, y1),
            strokeWidth = stroke,
            cap = StrokeCap.Round,
        )
        drawLine(
            color = tint,
            start = Offset(xStart, y2),
            end = Offset(size.width * 0.72f, y2),
            strokeWidth = stroke,
            cap = StrokeCap.Round,
        )
        drawLine(
            color = tint,
            start = Offset(xStart, y3),
            end = Offset(size.width * 0.56f, y3),
            strokeWidth = stroke,
            cap = StrokeCap.Round,
        )
    }
}

@Composable
private fun OpticalDisplaySheetContent(
    settings: OrangeProtocol.SettingsSync,
    debugHudEnabled: Boolean,
    onSelectDistancePreset: (Int) -> Unit,
    onUpdateParallax: (Int) -> Unit,
    onToggleLightHome: (Boolean) -> Unit,
    onToggleDebugHud: (Boolean) -> Unit,
) {
    var parallax by remember(settings.parallaxPct) { mutableFloatStateOf(settings.parallaxPct.toFloat()) }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp)
            .padding(bottom = 32.dp),
    ) {
        Text(
            text = "显示与光学",
            style = MaterialTheme.typography.titleLarge,
            color = OrangeColors.InkPrimary,
        )
        Spacer(Modifier.height(4.dp))
        Text(
            text = "实时调节 RayNeo X3 光波导成像焦距与视差深度",
            style = MaterialTheme.typography.bodySmall,
            color = OrangeColors.InkSecondary,
        )

        Spacer(Modifier.height(20.dp))

        // 1. 虚像焦距
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("虚像焦距", style = MaterialTheme.typography.bodyLarge, color = OrangeColors.InkPrimary)
            val focalLabel = when (settings.distancePreset) {
                0 -> "1.5m · 近景"
                2 -> "5.0m · 远景"
                else -> "2.5m · 标准"
            }
            Text(
                text = focalLabel,
                style = MaterialTheme.typography.labelMedium.copy(fontFeatureSettings = "tnum"),
                color = OrangeColors.Emerald,
            )
        }
        Spacer(Modifier.height(10.dp))
        SegmentedPillControl(
            options = listOf(
                0 to "1.5m",
                1 to "2.5m",
                2 to "5.0m",
            ),
            selected = settings.distancePreset,
            onSelect = onSelectDistancePreset,
        )

        Spacer(Modifier.height(18.dp))
        HairlineDivider()
        Spacer(Modifier.height(16.dp))

        // 2. 空间视差
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("空间视差", style = MaterialTheme.typography.bodyLarge, color = OrangeColors.InkPrimary)
            Text(
                text = "${parallax.roundToInt()}%",
                style = MaterialTheme.typography.labelLarge.copy(fontFeatureSettings = "tnum"),
                color = OrangeColors.Emerald,
            )
        }
        Spacer(Modifier.height(2.dp))
        Text(
            text = "0% 平面贴合 · 100% 标准双目景深 · 160% 增强立体感",
            style = MaterialTheme.typography.bodySmall,
            color = OrangeColors.InkSecondary,
        )
        WaveguideSlider(
            value = parallax,
            onValueChange = { parallax = it },
            onValueChangeFinished = {
                onUpdateParallax(parallax.roundToInt().coerceIn(0, OrangeProtocol.MAX_PARALLAX_PCT))
            },
            valueRange = 0f..OrangeProtocol.MAX_PARALLAX_PCT.toFloat(),
        )

        HairlineDivider()

        // 3. 桌面轻打扰
        SettingToggleRow(
            title = "桌面轻打扰",
            subtitle = "仅保留时钟与核心入口，日常佩戴保持视野通透",
            checked = settings.lightHome,
            onCheckedChange = onToggleLightHome,
        )

        HairlineDivider()

        // 4. 性能调试浮层开关
        SettingToggleRow(
            title = "性能调试浮层",
            subtitle = "在波导角落显示实时 FPS、GPU 耗时与 IMU 姿态",
            checked = debugHudEnabled,
            onCheckedChange = onToggleDebugHud,
        )
    }
}

@Composable
private fun InteractionSyncSheetContent(
    settings: OrangeProtocol.SettingsSync,
    handoffStatusText: String,
    notifyStatusText: String,
    onSelectWakeMode: (OrangeProtocol.WakeMode) -> Unit,
    onUpdateWakeAngle: (Int) -> Unit,
    onSelectTapSensitivity: (Int) -> Unit,
    onOpenHandoffDetail: () -> Unit,
    onOpenNotifyDetail: () -> Unit,
) {
    var wakeAngle by remember(settings.wakeAngleDeg) { mutableFloatStateOf(settings.wakeAngleDeg.toFloat()) }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp)
            .padding(bottom = 32.dp),
    ) {
        Text(
            text = "交互与协同",
            style = MaterialTheme.typography.titleLarge,
            color = OrangeColors.InkPrimary,
        )
        Spacer(Modifier.height(4.dp))
        Text(
            text = "配置自动亮屏姿态、轻敲灵敏度与流转协同",
            style = MaterialTheme.typography.bodySmall,
            color = OrangeColors.InkSecondary,
        )

        Spacer(Modifier.height(20.dp))

        // 1. 自动亮屏模式
        Text("自动亮屏模式", style = MaterialTheme.typography.bodyLarge, color = OrangeColors.InkPrimary)
        Spacer(Modifier.height(10.dp))
        SegmentedPillControl(
            options = listOf(
                OrangeProtocol.WakeMode.HEAD_UP to "抬头亮屏",
                OrangeProtocol.WakeMode.HEAD_DOWN to "低头亮屏",
                OrangeProtocol.WakeMode.OFF to "关闭",
            ),
            selected = settings.wakeMode,
            onSelect = onSelectWakeMode,
        )

        Spacer(Modifier.height(16.dp))

        // 2. 唤醒仰角
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("唤醒仰角", style = MaterialTheme.typography.bodyLarge, color = OrangeColors.InkPrimary)
            Text(
                text = "${wakeAngle.roundToInt()}°",
                style = MaterialTheme.typography.labelLarge.copy(fontFeatureSettings = "tnum"),
                color = OrangeColors.Emerald,
            )
        }
        Spacer(Modifier.height(2.dp))
        Text(
            text = "角度越小越轻快，越大越稳重防误触",
            style = MaterialTheme.typography.bodySmall,
            color = OrangeColors.InkSecondary,
        )
        WaveguideSlider(
            value = wakeAngle,
            onValueChange = { wakeAngle = it },
            onValueChangeFinished = {
                onUpdateWakeAngle(
                    wakeAngle.roundToInt().coerceIn(
                        OrangeProtocol.MIN_WAKE_ANGLE_DEG,
                        OrangeProtocol.MAX_WAKE_ANGLE_DEG,
                    ),
                )
            },
            valueRange = OrangeProtocol.MIN_WAKE_ANGLE_DEG.toFloat()..OrangeProtocol.MAX_WAKE_ANGLE_DEG.toFloat(),
        )

        HairlineDivider()

        // 3. 轻敲灵敏度
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(vertical = 14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text("轻敲灵敏度", style = MaterialTheme.typography.bodyLarge, color = OrangeColors.InkPrimary)
            SegmentedPillControl(
                options = listOf(
                    OrangeProtocol.TAP_SENSITIVITY_LOW to "防误触",
                    OrangeProtocol.TAP_SENSITIVITY_MEDIUM to "适中",
                    OrangeProtocol.TAP_SENSITIVITY_HIGH to "灵敏",
                ),
                selected = settings.tapSensitivity,
                onSelect = onSelectTapSensitivity,
            )
        }

        HairlineDivider()

        // 4. Jump to 贴耳流转详情
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clickable(onClick = onOpenHandoffDetail)
                .padding(vertical = 15.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(
                    text = "贴耳流转与悬浮球",
                    style = MaterialTheme.typography.bodyLarge,
                    color = OrangeColors.InkPrimary,
                )
                Text(
                    text = "严格前台页面检测、悬浮球控制与 RSSI 灵敏度",
                    style = MaterialTheme.typography.bodySmall,
                    color = OrangeColors.InkSecondary,
                )
            }
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Text(
                    text = handoffStatusText,
                    style = MaterialTheme.typography.bodySmall,
                    color = OrangeColors.InkSecondary,
                )
                Icon(
                    imageVector = Icons.Rounded.ChevronRight,
                    contentDescription = null,
                    tint = OrangeColors.InkTertiary,
                    modifier = Modifier.size(18.dp),
                )
            }
        }

        HairlineDivider()

        // 5. Jump to 消息通知详情
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clickable(onClick = onOpenNotifyDetail)
                .padding(vertical = 15.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(
                    text = "消息通知应用",
                    style = MaterialTheme.typography.bodyLarge,
                    color = OrangeColors.InkPrimary,
                )
                Text(
                    text = "自由选择手机已安装应用的消息推送至眼镜",
                    style = MaterialTheme.typography.bodySmall,
                    color = OrangeColors.InkSecondary,
                )
            }
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Text(
                    text = notifyStatusText,
                    style = MaterialTheme.typography.bodySmall,
                    color = OrangeColors.InkSecondary,
                )
                Icon(
                    imageVector = Icons.Rounded.ChevronRight,
                    contentDescription = null,
                    tint = OrangeColors.InkTertiary,
                    modifier = Modifier.size(18.dp),
                )
            }
        }
    }
}
