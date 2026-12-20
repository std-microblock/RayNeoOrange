package com.rayneoorange.os.ui

import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Bluetooth
import androidx.compose.material.icons.rounded.Explore
import androidx.compose.material3.BottomSheetDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.rayneoorange.os.OrangeApplication
import com.rayneoorange.os.ble.GlassesBleClient
import com.rayneoorange.os.handoff.ProjectionKind
import com.rayneoorange.os.protocol.OrangeProtocol
import com.rayneoorange.os.ui.theme.HairlineDivider
import com.rayneoorange.os.ui.theme.LiveDot
import com.rayneoorange.os.ui.theme.MinimalSwitch
import com.rayneoorange.os.ui.theme.MonoIconCircle
import com.rayneoorange.os.ui.theme.OrangeColors
import com.rayneoorange.os.ui.theme.PrimaryPillButton
import com.rayneoorange.os.ui.theme.StatusBadgePill
import com.rayneoorange.os.ui.theme.TonalChip
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import java.io.File

private sealed interface RootScreen {
    data object Oobe : RootScreen
    data object MainTabs : RootScreen
    data class Detail(val route: AppDetailRoute) : RootScreen
    data object Developer : RootScreen
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun OrangeAppRoot(
    app: OrangeApplication,
    hasBlePermissions: Boolean,
    fastOtaFile: File?,
    stockOtaFolder: File?,
    onRequestPermissions: () -> Unit,
    onImportTxtBook: () -> Unit = {},
    onInspectOtaFolders: () -> Unit,
    onRunFastOta: () -> Unit,
    onRunPreflight: () -> Unit,
    onRunStockSafeOta: () -> Unit,
    onQueryBootRecord: () -> Unit,
    onQueryTelemetry: () -> Unit,
    onFetchRamLog: () -> Unit,
    onRequestEndTrial: () -> Unit,
    onSaveLogToFile: () -> Unit,
) {
    // Kept as optional default parameter for caller compatibility; offline TXT import is removed.
    @Suppress("UNUSED_EXPRESSION")
    onImportTxtBook

    val context = LocalContext.current
    var selectedTab by remember { mutableIntStateOf(0) } // 0 = 眼镜, 1 = 探索
    var activeDetailRoute by remember { mutableStateOf<AppDetailRoute?>(null) }
    var showDeveloperScreen by remember { mutableStateOf(false) }
    var forceShowOobe by remember { mutableStateOf(false) }
    var showScanSheet by remember { mutableStateOf(false) }
    var showAllDevices by remember { mutableStateOf(false) }

    val appPrefs by app.settingsStore.state.collectAsState()
    val otaProgress by app.otaProgress.collectAsState()
    val scannedDevices by app.bleClient.scannedDevices.collectAsState()
    val connState by app.bleClient.connectionState.collectAsState()
    val connectedInfo by app.bleClient.connectedDevice.collectAsState()
    val gs by app.bleClient.glassesStatus.collectAsState()
    val projecting by app.projectionActive.collectAsState()
    val pausedByPhoneWake by app.projectionPausedByPhoneWake.collectAsState()
    val handoffState by app.handoffState.collectAsState()
    val navSummary by app.navCollector.currentSummary.collectAsState()
    val musicMeta by app.musicCollector.currentMeta.collectAsState()
    val musicLyric by app.musicCollector.currentLyricText.collectAsState()
    val legadoBooks by app.bookshelf.legadoBooks.collectAsState()
    val activeLegadoBookUrl by app.bookshelf.activeLegadoBookUrl.collectAsState()
    val activeBookTitleRaw by app.bookshelf.activeBookTitle.collectAsState()

    val uiScope = rememberCoroutineScope()

    val isConnected = connState == GlassesBleClient.ConnectionState.CONNECTED ||
        connState == GlassesBleClient.ConnectionState.AUTHENTICATED
    val activeLegadoBook = remember(legadoBooks, activeLegadoBookUrl) {
        legadoBooks.firstOrNull { it.bookUrl == activeLegadoBookUrl }
            ?: legadoBooks.maxByOrNull { it.durChapterTime }
    }
    val activeBookTitleNullable: String? = activeBookTitleRaw
    val activeBookTitle: String? = activeBookTitleNullable?.takeIf { it.isNotBlank() }
        ?: activeLegadoBook?.name?.takeIf { it.isNotBlank() }
    val activeBookPct = remember(activeLegadoBook) {
        val b = activeLegadoBook ?: return@remember 0
        (((b.durChapterIndex + 1) * 100) / b.totalChapterNum.coerceAtLeast(1)).coerceIn(0, 100)
    }
    val hasActiveOrPausedProjection = pausedByPhoneWake || projecting || gs.handoffActive

    BackHandler(enabled = showDeveloperScreen || activeDetailRoute != null) {
        when {
            showDeveloperScreen -> showDeveloperScreen = false
            activeDetailRoute != null -> activeDetailRoute = null
        }
    }

    val openDevicePicker: () -> Unit = {
        if (!hasBlePermissions) {
            onRequestPermissions()
        } else if (!isConnected) {
            app.bleClient.startScan(showAllDevices)
        }
        showScanSheet = true
    }

    val detailRoute = activeDetailRoute
    val currentScreen: RootScreen = when {
        forceShowOobe || !appPrefs.oobeCompleted -> RootScreen.Oobe
        showDeveloperScreen -> RootScreen.Developer
        detailRoute != null -> RootScreen.Detail(detailRoute)
        else -> RootScreen.MainTabs
    }

    AnimatedContent(
        targetState = currentScreen,
        transitionSpec = {
            val pushing = targetState !is RootScreen.MainTabs && initialState is RootScreen.MainTabs
            val popping = targetState is RootScreen.MainTabs && initialState !is RootScreen.MainTabs
            when {
                pushing -> {
                    (slideInHorizontally(tween(240)) { it / 5 } + fadeIn(tween(220))) togetherWith
                        (slideOutHorizontally(tween(220)) { -it / 8 } + fadeOut(tween(180)))
                }
                popping -> {
                    (slideInHorizontally(tween(240)) { -it / 6 } + fadeIn(tween(220))) togetherWith
                        (slideOutHorizontally(tween(220)) { it / 5 } + fadeOut(tween(180)))
                }
                else -> {
                    fadeIn(tween(180)) togetherWith fadeOut(tween(150))
                }
            }
        },
        label = "rootNavigation",
    ) { screen ->
        when (screen) {
            is RootScreen.Oobe -> {
                OobeScreen(
                    app = app,
                    hasBlePermissions = hasBlePermissions,
                    onRequestBlePermissions = onRequestPermissions,
                    onCompleteOobe = {
                        app.settingsStore.setOobeCompleted(true)
                        forceShowOobe = false
                    },
                )
            }
            is RootScreen.Developer -> {
                DeveloperScreen(
                    app = app,
                    fastOtaFile = fastOtaFile,
                    stockOtaFolder = stockOtaFolder,
                    onBack = { showDeveloperScreen = false },
                    onInspectOtaFolders = onInspectOtaFolders,
                    onRunFastOta = onRunFastOta,
                    onRunPreflight = onRunPreflight,
                    onRunStockSafeOta = onRunStockSafeOta,
                    onQueryBootRecord = onQueryBootRecord,
                    onQueryTelemetry = onQueryTelemetry,
                    onFetchRamLog = onFetchRamLog,
                    onRequestEndTrial = onRequestEndTrial,
                    onSaveLogToFile = onSaveLogToFile,
                    onOpenOobe = {
                        showDeveloperScreen = false
                        forceShowOobe = true
                    },
                )
            }
            is RootScreen.Detail -> {
                when (screen.route) {
                    AppDetailRoute.NAV -> NavDetailScreen(
                        app = app,
                        onBack = { activeDetailRoute = null },
                    )
                    AppDetailRoute.MUSIC -> MusicDetailScreen(
                        app = app,
                        onBack = { activeDetailRoute = null },
                    )
                    AppDetailRoute.READER -> ReaderDetailScreen(
                        app = app,
                        onBack = { activeDetailRoute = null },
                    )
                    AppDetailRoute.NOTIFICATIONS -> NotificationsDetailScreen(
                        app = app,
                        onBack = { activeDetailRoute = null },
                    )
                    AppDetailRoute.HANDOFF -> HandoffDetailScreen(
                        app = app,
                        onBack = { activeDetailRoute = null },
                    )
                }
            }
            is RootScreen.MainTabs -> {
                val heroGlowAlpha by animateFloatAsState(
                    targetValue = if (selectedTab == 0) 1f else 0f,
                    animationSpec = tween(260),
                    label = "heroGlowAlpha",
                )

                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .background(OrangeColors.Canvas),
                ) {
                    // Atmospheric Deep Forest Emerald Top Glow — ONLY behind Tab 0 (眼镜)
                    if (heroGlowAlpha > 0.01f) {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(430.dp)
                                .align(Alignment.TopCenter)
                                .alpha(heroGlowAlpha)
                                .background(
                                    brush = Brush.verticalGradient(
                                        colorStops = arrayOf(
                                            0.00f to OrangeColors.HeroGlowTop,
                                            0.42f to OrangeColors.HeroGlowMid,
                                            0.76f to OrangeColors.HeroGlowFade,
                                            1.00f to Color.Transparent,
                                        ),
                                    ),
                                ),
                        )
                    }

                    Column(
                        modifier = Modifier
                            .fillMaxSize()
                            .statusBarsPadding(),
                    ) {
                        // Compact OTA Progress Strip (when flashing)
                        val progress = otaProgress
                        AnimatedVisibility(
                            visible = progress != null,
                            enter = expandVertically(tween(200)) + fadeIn(tween(180)),
                            exit = shrinkVertically(tween(180)) + fadeOut(tween(150)),
                        ) {
                            if (progress != null) {
                                val frac = if (progress.totalBytes > 0) {
                                    (progress.bytesSent.toFloat() / progress.totalBytes).coerceIn(0f, 1f)
                                } else {
                                    0f
                                }
                                Surface(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .padding(horizontal = 16.dp, vertical = 6.dp),
                                    shape = RoundedCornerShape(16.dp),
                                    color = Color(0xE817171A),
                                    border = BorderStroke(0.5.dp, OrangeColors.NavBarBorder),
                                ) {
                                    Column(
                                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                                        verticalArrangement = Arrangement.spacedBy(7.dp),
                                    ) {
                                        Row(
                                            modifier = Modifier.fillMaxWidth(),
                                            horizontalArrangement = Arrangement.SpaceBetween,
                                            verticalAlignment = Alignment.CenterVertically,
                                        ) {
                                            Text(
                                                text = "正在更新眼镜固件",
                                                style = MaterialTheme.typography.labelMedium,
                                                color = OrangeColors.InkPrimary,
                                            )
                                            Text(
                                                text = "${(frac * 100).toInt()}%",
                                                style = MaterialTheme.typography.labelMedium.copy(
                                                    fontFeatureSettings = "tnum",
                                                    fontWeight = FontWeight.Medium,
                                                ),
                                                color = OrangeColors.Emerald,
                                            )
                                        }
                                        LinearProgressIndicator(
                                            progress = { frac },
                                            modifier = Modifier
                                                .fillMaxWidth()
                                                .height(2.5.dp)
                                                .clip(RoundedCornerShape(2.dp)),
                                            color = OrangeColors.Emerald,
                                            trackColor = OrangeColors.SurfaceRaised,
                                        )
                                    }
                                }
                            }
                        }

                        // Compact Live Handoff Strip (when casting / paused)
                        AnimatedVisibility(
                            visible = hasActiveOrPausedProjection,
                            enter = expandVertically(tween(220)) + fadeIn(tween(180)),
                            exit = shrinkVertically(tween(180)) + fadeOut(tween(150)),
                        ) {
                            val (bannerTitle, bannerDetail) = remember(
                                pausedByPhoneWake,
                                handoffState.kind,
                                gs.activeApp,
                                navSummary,
                                musicMeta,
                                musicLyric,
                                activeBookTitle,
                                activeBookPct,
                            ) {
                                resolveBannerDisplay(
                                    paused = pausedByPhoneWake,
                                    kind = handoffState.kind,
                                    activeApp = gs.activeApp,
                                    navSummary = navSummary,
                                    musicMeta = musicMeta,
                                    musicLyric = musicLyric,
                                    activeBookTitle = activeBookTitle,
                                    activeBookPct = activeBookPct,
                                )
                            }
                            LiveHandoffBanner(
                                paused = pausedByPhoneWake,
                                title = bannerTitle,
                                detail = bannerDetail,
                                onResume = { app.resumePausedProjection() },
                                onStop = { app.stopAllProjections(sendStopHandoff = true) },
                            )
                        }

                        // Main 2-Tab Viewport: 眼镜 / 探索
                        Box(
                            modifier = Modifier
                                .weight(1f)
                                .fillMaxWidth(),
                        ) {
                            AnimatedContent(
                                targetState = selectedTab,
                                transitionSpec = {
                                    fadeIn(tween(170)) togetherWith fadeOut(tween(130))
                                },
                                label = "tabSwitch",
                            ) { tab ->
                                when (tab) {
                                    0 -> GlassesTab(
                                        app = app,
                                        hasBlePermissions = hasBlePermissions,
                                        onRequestPermissions = onRequestPermissions,
                                        onOpenDevicePicker = openDevicePicker,
                                        onOpenAppDetail = { route -> activeDetailRoute = route },
                                    )
                                    else -> TuningTab(
                                        app = app,
                                        hasBlePermissions = hasBlePermissions,
                                        onRequestPermissions = onRequestPermissions,
                                        onOpenDevicePicker = openDevicePicker,
                                        onOpenDeveloperScreen = { showDeveloperScreen = true },
                                    )
                                }
                            }
                        }
                    }

                    // Bottom Gradient Scrim so scrolling cards fade gracefully behind the floating capsule
                    Box(
                        modifier = Modifier
                            .align(Alignment.BottomCenter)
                            .fillMaxWidth()
                            .background(
                                brush = Brush.verticalGradient(
                                    colorStops = arrayOf(
                                        0.00f to Color.Transparent,
                                        0.48f to Color(0xCC000000),
                                        0.85f to Color(0xFA000000),
                                        1.00f to OrangeColors.Canvas,
                                    ),
                                ),
                            )
                            .navigationBarsPadding()
                            .height(104.dp),
                    )

                    // Floating Capsule Bottom Navigation Bar — 2 Crisp Tabs (`眼镜` · `探索`)
                    Box(
                        modifier = Modifier
                            .align(Alignment.BottomCenter)
                            .navigationBarsPadding()
                            .padding(horizontal = 24.dp, vertical = 12.dp),
                    ) {
                        FloatingCapsuleBottomBar(
                            selectedTab = selectedTab,
                            onSelectTab = { selectedTab = it },
                        )
                    }
                }
            }
        }
    }

    if (showScanSheet) {
        val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
        ModalBottomSheet(
            onDismissRequest = {
                app.bleClient.stopScan()
                showScanSheet = false
            },
            sheetState = sheetState,
            containerColor = OrangeColors.SurfaceSheet,
            dragHandle = {
                BottomSheetDefaults.DragHandle(
                    color = OrangeColors.InkTertiary.copy(alpha = 0.55f),
                )
            },
        ) {
            DevicePickerSheetContent(
                hasBlePermissions = hasBlePermissions,
                isConnected = isConnected,
                connectedDeviceName = connectedInfo?.name?.takeIf { it.isNotBlank() } ?: "RayNeo X3",
                isScanning = connState == GlassesBleClient.ConnectionState.SCANNING,
                scannedDevices = scannedDevices,
                showAllDevices = showAllDevices,
                onRequestPermissions = onRequestPermissions,
                onRescan = { app.bleClient.startScan(showAllDevices) },
                onLoadBonded = { app.bleClient.loadBondedDevices() },
                onWakeConnected = {
                    uiScope.launch(Dispatchers.IO) {
                        app.bleClient.sendHandoff(OrangeProtocol.HandoffCmd.WAKE_HOME)
                    }
                    Toast.makeText(context, "已发送唤醒指令到眼镜", Toast.LENGTH_SHORT).show()
                },
                onDisconnectConnected = {
                    app.bleClient.disconnect()
                    showScanSheet = false
                    Toast.makeText(context, "已断开眼镜连接", Toast.LENGTH_SHORT).show()
                },
                onToggleShowAll = { enabled ->
                    showAllDevices = enabled
                    app.bleClient.setShowAllDevices(enabled)
                },
                onSelectDevice = { dev ->
                    app.bleClient.stopScan()
                    showScanSheet = false
                    uiScope.launch(Dispatchers.IO) {
                        runCatching {
                            app.bleClient.connectAndAuth(dev.device)
                        }.onFailure {
                            app.appendLog("[ERR] 连接失败: ${it.message}")
                        }
                    }
                },
            )
        }
    }
}

@Composable
private fun LiveHandoffBanner(
    paused: Boolean,
    title: String,
    detail: String?,
    onResume: () -> Unit,
    onStop: () -> Unit,
) {
    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 16.dp, vertical = 6.dp),
        shape = RoundedCornerShape(16.dp),
        color = Color(0xE817171A),
        border = BorderStroke(0.5.dp, OrangeColors.NavBarBorder),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 14.dp, vertical = 10.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Row(
                modifier = Modifier
                    .weight(1f)
                    .padding(end = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                LiveDot(
                    color = if (paused) OrangeColors.InkSecondary else OrangeColors.Emerald,
                    pulsing = !paused,
                    size = 6.dp,
                )
                Column(verticalArrangement = Arrangement.spacedBy(1.dp)) {
                    Text(
                        text = title,
                        style = MaterialTheme.typography.labelLarge,
                        color = OrangeColors.InkPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (!detail.isNullOrBlank()) {
                        Text(
                            text = detail,
                            style = MaterialTheme.typography.bodySmall,
                            color = OrangeColors.InkSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }

            Row(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                if (paused) {
                    TonalChip(
                        label = "恢复",
                        active = true,
                        onClick = onResume,
                    )
                }
                TonalChip(
                    label = "结束",
                    destructive = true,
                    onClick = onStop,
                )
            }
        }
    }
}

@Composable
private fun FloatingCapsuleBottomBar(
    selectedTab: Int,
    onSelectTab: (Int) -> Unit,
) {
    Surface(
        modifier = Modifier.widthIn(min = 216.dp, max = 256.dp),
        shape = RoundedCornerShape(34.dp),
        color = OrangeColors.NavBar,
        border = BorderStroke(0.5.dp, OrangeColors.NavBarBorder),
        shadowElevation = 14.dp,
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 6.dp, vertical = 5.dp),
            horizontalArrangement = Arrangement.spacedBy(4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            CapsuleNavItem(
                label = "眼镜",
                selected = selectedTab == 0,
                onClick = { onSelectTab(0) },
                modifier = Modifier.weight(1f),
                iconContent = { tint ->
                    GlassesGlyphIcon(
                        tint = tint,
                        modifier = Modifier.size(width = 23.dp, height = 16.dp),
                    )
                },
            )
            CapsuleNavItem(
                label = "探索",
                selected = selectedTab == 1,
                onClick = { onSelectTab(1) },
                modifier = Modifier.weight(1f),
                iconVector = Icons.Rounded.Explore,
            )
        }
    }
}

@Composable
private fun CapsuleNavItem(
    label: String,
    selected: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    iconVector: ImageVector? = null,
    iconContent: (@Composable (Color) -> Unit)? = null,
) {
    val pillBg by animateColorAsState(
        targetValue = if (selected) OrangeColors.NavBarActivePill else Color.Transparent,
        animationSpec = tween(180),
        label = "capsulePillBg",
    )
    val tint by animateColorAsState(
        targetValue = if (selected) Color.White else Color(0xFF7E8188),
        animationSpec = tween(180),
        label = "capsuleTint",
    )

    Column(
        modifier = modifier
            .height(54.dp)
            .clip(RoundedCornerShape(28.dp))
            .background(pillBg)
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClick = onClick,
            ),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(3.dp, Alignment.CenterVertically),
    ) {
        Box(
            modifier = Modifier.height(21.dp),
            contentAlignment = Alignment.Center,
        ) {
            if (iconContent != null) {
                iconContent(tint)
            } else if (iconVector != null) {
                Icon(
                    imageVector = iconVector,
                    contentDescription = label,
                    tint = tint,
                    modifier = Modifier.size(20.dp),
                )
            }
        }
        Text(
            text = label,
            style = MaterialTheme.typography.labelSmall.copy(
                fontSize = 10.5.sp,
                fontWeight = if (selected) FontWeight.Medium else FontWeight.Normal,
            ),
            color = tint,
            maxLines = 1,
        )
    }
}

/**
 * Minimalist dual-lens smart glasses silhouette icon matching Official RayNeo bottom capsule.
 */
@Composable
private fun GlassesGlyphIcon(
    tint: Color,
    modifier: Modifier = Modifier,
) {
    Canvas(modifier = modifier) {
        val w = size.width
        val h = size.height
        val lensW = w * 0.39f
        val lensH = h * 0.66f
        val topY = (h - lensH) / 2f
        val r = CornerRadius(lensH * 0.48f, lensH * 0.48f)

        drawRoundRect(
            color = tint,
            topLeft = Offset(w * 0.03f, topY),
            size = Size(lensW, lensH),
            cornerRadius = r,
        )
        drawRoundRect(
            color = tint,
            topLeft = Offset(w - w * 0.03f - lensW, topY),
            size = Size(lensW, lensH),
            cornerRadius = r,
        )
        val bridgePath = Path().apply {
            moveTo(w * 0.03f + lensW - 1.dp.toPx(), topY + lensH * 0.34f)
            quadraticTo(
                w * 0.50f,
                topY + lensH * 0.08f,
                w - w * 0.03f - lensW + 1.dp.toPx(),
                topY + lensH * 0.34f,
            )
        }
        drawPath(
            path = bridgePath,
            color = tint,
            style = Stroke(width = 2.0.dp.toPx(), cap = StrokeCap.Round),
        )
    }
}

@Composable
private fun DevicePickerSheetContent(
    hasBlePermissions: Boolean,
    isConnected: Boolean,
    connectedDeviceName: String,
    isScanning: Boolean,
    scannedDevices: List<GlassesBleClient.ScannedDevice>,
    showAllDevices: Boolean,
    onRequestPermissions: () -> Unit,
    onRescan: () -> Unit,
    onLoadBonded: () -> Unit,
    onWakeConnected: () -> Unit,
    onDisconnectConnected: () -> Unit,
    onToggleShowAll: (Boolean) -> Unit,
    onSelectDevice: (GlassesBleClient.ScannedDevice) -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 20.dp)
            .padding(bottom = 28.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(
                    text = "我的设备",
                    style = MaterialTheme.typography.titleLarge,
                    color = OrangeColors.InkPrimary,
                )
                Text(
                    text = "展开 RayNeo X3 镜腿即可被附近蓝牙发现",
                    style = MaterialTheme.typography.bodySmall,
                    color = OrangeColors.InkSecondary,
                )
            }
            if (isScanning) {
                StatusBadgePill(
                    label = "搜索中",
                    active = true,
                    pulsingDot = true,
                )
            }
        }

        Spacer(Modifier.height(16.dp))

        if (isConnected) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(18.dp))
                    .background(OrangeColors.SurfaceRaised)
                    .padding(14.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Row(
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        MonoIconCircle(
                            icon = Icons.Rounded.Bluetooth,
                            active = true,
                            size = 36.dp,
                            iconSize = 18.dp,
                        )
                        Column(verticalArrangement = Arrangement.spacedBy(1.dp)) {
                            Text(
                                text = connectedDeviceName,
                                style = MaterialTheme.typography.bodyLarge,
                                color = OrangeColors.InkPrimary,
                            )
                            Text(
                                text = "当前已连接",
                                style = MaterialTheme.typography.bodySmall,
                                color = OrangeColors.Emerald,
                            )
                        }
                    }
                    LiveDot(color = OrangeColors.Emerald, pulsing = true, size = 6.dp)
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    TonalChip(
                        label = "唤醒主页",
                        active = true,
                        onClick = onWakeConnected,
                        modifier = Modifier.weight(1f),
                    )
                    TonalChip(
                        label = "断开连接",
                        destructive = true,
                        onClick = onDisconnectConnected,
                        modifier = Modifier.weight(1f),
                    )
                }
            }

            Spacer(Modifier.height(16.dp))
        }

        if (!hasBlePermissions) {
            Text(
                text = "需要蓝牙连接与扫描权限才能发现附近的 RayNeo 智能眼镜。",
                style = MaterialTheme.typography.bodyMedium,
                color = OrangeColors.InkSecondary,
            )
            Spacer(Modifier.height(16.dp))
            PrimaryPillButton(
                label = "授予蓝牙权限",
                onClick = onRequestPermissions,
                modifier = Modifier.fillMaxWidth(),
            )
            return
        }

        if (scannedDevices.isEmpty()) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(104.dp)
                    .clip(RoundedCornerShape(18.dp))
                    .background(OrangeColors.SurfaceRaised),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = if (isScanning) "正在扫描附近的 RayNeo 眼镜…" else "未发现其他设备，轻点下方重新搜索",
                    style = MaterialTheme.typography.bodyMedium,
                    color = OrangeColors.InkSecondary,
                )
            }
        } else {
            LazyColumn(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(max = 260.dp)
                    .clip(RoundedCornerShape(18.dp))
                    .background(OrangeColors.SurfaceRaised),
            ) {
                itemsIndexed(scannedDevices, key = { _, d -> d.address }) { index, dev ->
                    if (index > 0) {
                        HairlineDivider(insetStart = 62.dp)
                    }
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable { onSelectDevice(dev) }
                            .padding(horizontal = 14.dp, vertical = 13.dp),
                        horizontalArrangement = Arrangement.spacedBy(12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        MonoIconCircle(
                            icon = Icons.Rounded.Bluetooth,
                            active = dev.isHighlighted,
                            size = 34.dp,
                            iconSize = 17.dp,
                        )
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            Text(
                                text = dev.name.ifBlank { "RayNeo 眼镜" },
                                style = MaterialTheme.typography.bodyLarge,
                                color = if (dev.isHighlighted) OrangeColors.InkPrimary else OrangeColors.InkSecondary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            val sub = when {
                                dev.isBonded -> "已配对 · 点击连接"
                                dev.isHighlighted -> "RayNeo X3 附近设备"
                                else -> dev.address
                            }
                            Text(
                                text = sub,
                                style = MaterialTheme.typography.bodySmall,
                                color = if (dev.isHighlighted) OrangeColors.Emerald else OrangeColors.InkTertiary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        SignalStrengthBars(
                            rssi = dev.rssi,
                            highlighted = dev.isHighlighted,
                        )
                    }
                }
            }
        }

        Spacer(Modifier.height(14.dp))

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            TonalChip(
                label = "重新搜索",
                active = true,
                onClick = onRescan,
                modifier = Modifier.weight(1f),
            )
            TonalChip(
                label = "已配对设备",
                onClick = onLoadBonded,
                modifier = Modifier.weight(1f),
            )
        }

        Spacer(Modifier.height(12.dp))
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 4.dp, vertical = 4.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = "显示附近全部蓝牙设备",
                style = MaterialTheme.typography.bodySmall,
                color = OrangeColors.InkSecondary,
            )
            MinimalSwitch(
                checked = showAllDevices,
                onCheckedChange = onToggleShowAll,
            )
        }
    }
}

@Composable
internal fun SignalStrengthBars(
    rssi: Int,
    highlighted: Boolean,
) {
    val activeBars = when {
        rssi == 0 -> 2
        rssi >= -60 -> 3
        rssi >= -76 -> 2
        else -> 1
    }
    val activeColor = if (highlighted) OrangeColors.Emerald else OrangeColors.InkSecondary
    val inactiveColor = OrangeColors.SurfaceRaisedActive

    Canvas(modifier = Modifier.size(width = 16.dp, height = 14.dp)) {
        val barWidth = 3.dp.toPx()
        val gap = 3.dp.toPx()
        val heights = listOf(size.height * 0.42f, size.height * 0.70f, size.height)
        heights.forEachIndexed { idx, bh ->
            val x = idx * (barWidth + gap)
            drawRoundRect(
                color = if (idx < activeBars) activeColor else inactiveColor,
                topLeft = Offset(x, size.height - bh),
                size = Size(barWidth, bh),
                cornerRadius = CornerRadius(1.5.dp.toPx(), 1.5.dp.toPx()),
            )
        }
    }
}

private fun resolveBannerDisplay(
    paused: Boolean,
    kind: ProjectionKind,
    activeApp: Int,
    navSummary: OrangeProtocol.NavSummary?,
    musicMeta: OrangeProtocol.MusicMeta?,
    musicLyric: String,
    activeBookTitle: String?,
    activeBookPct: Int,
): Pair<String, String?> {
    if (paused) {
        return "投屏已暂停" to "点亮手机自动暂停 · 轻点恢复"
    }
    return when {
        kind == ProjectionKind.NAV_LIVE ||
            kind == ProjectionKind.NAV_DEMO ||
            activeApp == OrangeProtocol.APP_ID_NAV -> {
            val detail = navSummary?.let { s ->
                val dist = formatDetailDist(s.distToTurnM)
                if (s.roadName.isNotBlank()) "距路口 $dist · ${s.roadName}" else "距路口 $dist"
            } ?: "路口指引同步中"
            "正在投屏 · AR 导航" to detail
        }
        kind == ProjectionKind.MUSIC_LIVE ||
            kind == ProjectionKind.MUSIC_DEMO ||
            activeApp == OrangeProtocol.APP_ID_MUSIC -> {
            val detail = when {
                musicLyric.isNotBlank() -> musicLyric
                musicMeta != null && musicMeta.title.isNotBlank() -> "${musicMeta.title} · ${musicMeta.artist}"
                else -> "歌词实时同步中"
            }
            "正在投屏 · 同步歌词" to detail
        }
        kind == ProjectionKind.READER || activeApp == OrangeProtocol.APP_ID_READER -> {
            val title = activeBookTitle?.takeIf { it.isNotBlank() } ?: "阅读"
            "正在投屏 · $title" to if (activeBookPct > 0) "阅读进度 $activeBookPct%" else "Legado 实时同步中"
        }
        else -> "眼镜投屏中" to null
    }
}
