package com.rayneoorange.os.ui

import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.os.Build
import android.provider.Settings as AndroidSettings
import android.util.LruCache
import android.widget.Toast
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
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
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.OpenInNew
import androidx.compose.material.icons.rounded.AutoStories
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Flag
import androidx.compose.material.icons.rounded.Layers
import androidx.compose.material.icons.rounded.MenuBook
import androidx.compose.material.icons.rounded.MusicNote
import androidx.compose.material.icons.rounded.Navigation
import androidx.compose.material.icons.rounded.NotificationsActive
import androidx.compose.material.icons.rounded.NotificationsOff
import androidx.compose.material.icons.rounded.Pause
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.RoundaboutRight
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Sensors
import androidx.compose.material.icons.rounded.SkipNext
import androidx.compose.material.icons.rounded.SkipPrevious
import androidx.compose.material.icons.rounded.Straight
import androidx.compose.material.icons.rounded.TurnLeft
import androidx.compose.material.icons.rounded.TurnRight
import androidx.compose.material.icons.rounded.TurnSlightLeft
import androidx.compose.material.icons.rounded.TurnSlightRight
import androidx.compose.material.icons.rounded.UTurnLeft
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.graphics.drawable.toBitmap
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.rayneoorange.os.OrangeApplication
import com.rayneoorange.os.ble.GlassesBleClient
import com.rayneoorange.os.handoff.EarTouchFusionEngine
import com.rayneoorange.os.handoff.ProjectionFloatingBallService
import com.rayneoorange.os.handoff.ProjectionKind
import com.rayneoorange.os.nav.AmapSdkMapView
import com.rayneoorange.os.notify.AppIconExtractor
import com.rayneoorange.os.protocol.OrangeProtocol
import com.rayneoorange.os.reader.LegadoBook
import com.rayneoorange.os.root.AmapNavCollector
import com.rayneoorange.os.root.ArtSeekStatus
import com.rayneoorange.os.state.InstalledNotifyApp
import com.rayneoorange.os.ui.theme.HairlineDivider
import com.rayneoorange.os.ui.theme.LiveDot
import com.rayneoorange.os.ui.theme.MinimalSwitch
import com.rayneoorange.os.ui.theme.MonoIconCircle
import com.rayneoorange.os.ui.theme.OrangeColors
import com.rayneoorange.os.ui.theme.PrimaryPillButton
import com.rayneoorange.os.ui.theme.SectionKicker
import com.rayneoorange.os.ui.theme.SegmentedPillControl
import com.rayneoorange.os.ui.theme.SettingToggleRow
import com.rayneoorange.os.ui.theme.StatusBadgePill
import com.rayneoorange.os.ui.theme.SurfaceBlock
import com.rayneoorange.os.ui.theme.TonalChip
import com.rayneoorange.os.ui.theme.WaveguideSlider
import com.rayneoorange.os.ui.theme.rememberNotificationAccessGranted
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.roundToInt

enum class AppDetailRoute {
    NAV,
    MUSIC,
    READER,
    NOTIFICATIONS,
    HANDOFF,
}

private val detailTestNotifySeq = AtomicLong(860_000L)

private object AppIconBitmapCache {
    private val cache = LruCache<String, ImageBitmap>(140)

    fun get(packageName: String): ImageBitmap? = synchronized(cache) { cache.get(packageName) }

    fun put(packageName: String, bitmap: ImageBitmap) {
        synchronized(cache) { cache.put(packageName, bitmap) }
    }
}

/**
 * Lifecycle-aware state observing whether Android `SYSTEM_ALERT_WINDOW` overlay permission
 * is granted, refreshing automatically on `ON_RESUME`.
 */
@Composable
internal fun rememberOverlayPermissionGranted(): State<Boolean> {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val granted = remember(context) {
        mutableStateOf(ProjectionFloatingBallService.canDrawOverlays(context))
    }

    DisposableEffect(lifecycleOwner, context) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_RESUME) {
                granted.value = ProjectionFloatingBallService.canDrawOverlays(context)
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
    }

    return granted
}

@Composable
private fun DetailTopBar(
    title: String,
    onBack: () -> Unit,
    trailing: (@Composable () -> Unit)? = null,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(OrangeColors.Canvas)
            .statusBarsPadding()
            .padding(horizontal = 16.dp, vertical = 12.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Row(
            modifier = Modifier.weight(1f),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(38.dp)
                    .clip(CircleShape)
                    .background(OrangeColors.SurfaceRaised)
                    .clickable(onClick = onBack),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = Icons.AutoMirrored.Rounded.ArrowBack,
                    contentDescription = "返回",
                    tint = OrangeColors.IconMono,
                    modifier = Modifier.size(19.dp),
                )
            }
            Text(
                text = title,
                style = MaterialTheme.typography.titleLarge.copy(fontWeight = FontWeight.Normal),
                color = OrangeColors.InkPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        if (trailing != null) {
            Spacer(Modifier.width(8.dp))
            trailing()
        }
    }
}

// =============================================================================
// 1. AR 导航 Detail Screen
// =============================================================================

@Composable
fun NavDetailScreen(
    app: OrangeApplication,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    val uiScope = rememberCoroutineScope()

    val prefs by app.settingsStore.state.collectAsState()
    val liveNav by app.navCollector.liveNavSummary.collectAsState()
    val currentLoc by app.navCollector.currentLocation.collectAsState()
    val activeRoute by app.navCollector.activeRoutePoints.collectAsState()
    val navDemo by app.navCollector.demoActive.collectAsState()
    val navSource by app.navCollector.lastSource.collectAsState()
    val artStatus by app.artSeekClient.status.collectAsState()
    val handoffState by app.handoffState.collectAsState()
    val projecting by app.projectionActive.collectAsState()
    val gs by app.bleClient.glassesStatus.collectAsState()

    val activeLive = if (!navDemo) liveNav else null
    val activeDemo = if (navDemo) liveNav else null
    val isNavProjecting = (projecting && (handoffState.kind == ProjectionKind.NAV_LIVE || handoffState.kind == ProjectionKind.NAV_DEMO)) ||
        (gs.handoffActive && gs.activeApp == OrangeProtocol.APP_ID_NAV)

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(OrangeColors.Canvas),
    ) {
        DetailTopBar(
            title = "AR 导航",
            onBack = onBack,
            trailing = {
                StatusBadgePill(
                    label = when {
                        activeLive != null -> "实时导航"
                        navDemo -> "演示流"
                        else -> "待机"
                    },
                    active = activeLive != null || navDemo,
                    pulsingDot = activeLive != null || navDemo,
                )
            },
        )

        Column(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp),
        ) {
            Spacer(Modifier.height(4.dp))

            // Block 0: Live ReadyAMapSDK 3D / 2D Interactive Map Preview
            val is3dMap = prefs.navDisplayMode != OrangeProtocol.NavDisplayMode.MAP_2D
            SurfaceBlock(
                cornerRadius = 20.dp,
                contentPadding = PaddingValues(0.dp),
            ) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(220.dp)
                        .clip(RoundedCornerShape(20.dp)),
                ) {
                    AmapSdkMapView(
                        location = currentLoc,
                        routePoints = activeRoute,
                        is3d = is3dMap,
                        modifier = Modifier.fillMaxSize(),
                    )
                    Row(
                        modifier = Modifier
                            .align(Alignment.TopEnd)
                            .padding(10.dp)
                            .clip(RoundedCornerShape(14.dp))
                            .background(OrangeColors.SurfaceRaised.copy(alpha = 0.88f))
                            .padding(horizontal = 6.dp, vertical = 4.dp),
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        TonalChip(
                            label = "3D",
                            active = is3dMap,
                            onClick = {
                                app.settingsStore.setNavDisplayMode(OrangeProtocol.NavDisplayMode.IMMERSIVE_3D)
                                app.navCollector.pushDisplayModeUpdate(OrangeProtocol.NavDisplayMode.IMMERSIVE_3D)
                            },
                        )
                        TonalChip(
                            label = "2D",
                            active = !is3dMap,
                            onClick = {
                                app.settingsStore.setNavDisplayMode(OrangeProtocol.NavDisplayMode.MAP_2D)
                                app.navCollector.pushDisplayModeUpdate(OrangeProtocol.NavDisplayMode.MAP_2D)
                            },
                        )
                    }
                }
            }

            Spacer(Modifier.height(12.dp))

            // Block 1: Live Navigation Status & Quick Projection Actions
            SurfaceBlock(
                cornerRadius = 20.dp,
                contentPadding = PaddingValues(18.dp),
            ) {
                when {
                    activeLive != null -> {
                        DetailNavGuidanceBlock(
                            maneuver = activeLive.maneuver,
                            distToTurnM = activeLive.distToTurnM,
                            roadName = activeLive.roadName,
                            remainingM = activeLive.remainingM,
                            remainingMin = activeLive.remainingMin,
                            etaText = activeLive.etaText,
                            sourceHint = navSource.ifBlank { "高德地图实时导航" },
                            isSimulated = false,
                        )
                    }
                    activeDemo != null -> {
                        DetailNavGuidanceBlock(
                            maneuver = activeDemo.maneuver,
                            distToTurnM = activeDemo.distToTurnM,
                            roadName = activeDemo.roadName,
                            remainingM = activeDemo.remainingM,
                            remainingMin = activeDemo.remainingMin,
                            etaText = activeDemo.etaText,
                            sourceHint = "本地 4Hz 模拟演示流",
                            isSimulated = true,
                        )
                    }
                    else -> {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(12.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            MonoIconCircle(
                                icon = Icons.Rounded.Navigation,
                                active = false,
                                size = 44.dp,
                                iconSize = 22.dp,
                            )
                            Column(
                                modifier = Modifier.weight(1f),
                                verticalArrangement = Arrangement.spacedBy(3.dp),
                            ) {
                                Text(
                                    text = "打开高德地图开始导航即可同步",
                                    style = MaterialTheme.typography.bodyLarge,
                                    color = OrangeColors.InkPrimary,
                                )
                                Text(
                                    text = "支持高德 / 百度地图路口指引与实时投屏",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = OrangeColors.InkSecondary,
                                )
                            }
                        }
                    }
                }

                Spacer(Modifier.height(16.dp))
                HairlineDivider()
                Spacer(Modifier.height(14.dp))

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    PrimaryPillButton(
                        label = "打开高德地图",
                        icon = Icons.AutoMirrored.Rounded.OpenInNew,
                        onClick = {
                            if (!app.launchAmapApp()) {
                                Toast.makeText(context, "未检测到高德地图，请先安装或手动打开导航应用", Toast.LENGTH_SHORT).show()
                            }
                        },
                        modifier = Modifier.weight(1f),
                    )
                    if (isNavProjecting) {
                        TonalChip(
                            label = "停止导航投影",
                            destructive = true,
                            onClick = {
                                app.stopAllProjections(sendStopHandoff = true)
                                Toast.makeText(context, "已停止导航投影", Toast.LENGTH_SHORT).show()
                            },
                            modifier = Modifier.weight(1f),
                        )
                    } else {
                        TonalChip(
                            label = "投屏至眼镜",
                            active = true,
                            onClick = {
                                uiScope.launch(Dispatchers.IO) {
                                    app.markProjectionStarted(
                                        kind = ProjectionKind.NAV_LIVE,
                                        label = "AR 导航流转中",
                                        targetPackage = AmapNavCollector.PKG_AMAP,
                                    )
                                    app.bleClient.sendHandoff(OrangeProtocol.HandoffCmd.START_NAV)
                                    app.navCollector.startLiveCollection()
                                    app.navCollector.requestImmediateResync()
                                }
                                Toast.makeText(context, "已启动眼镜导航视图", Toast.LENGTH_SHORT).show()
                            },
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
            }

            // Block 2: Display Mode Segmented Selector
            SectionKicker(title = "导航显示模式")

            SurfaceBlock(
                cornerRadius = 20.dp,
                contentPadding = PaddingValues(18.dp),
            ) {
                SegmentedPillControl(
                    options = listOf(
                        OrangeProtocol.NavDisplayMode.IMMERSIVE_3D to "3D 地图",
                        OrangeProtocol.NavDisplayMode.MAP_2D to "2D 地图",
                        OrangeProtocol.NavDisplayMode.LITE to "轻打扰",
                    ),
                    selected = prefs.navDisplayMode,
                    onSelect = { mode ->
                        if (prefs.navDisplayMode != mode) {
                            app.settingsStore.setNavDisplayMode(mode)
                            app.navCollector.pushDisplayModeUpdate(mode)
                        }
                    },
                )
                Spacer(Modifier.height(10.dp))
                Text(
                    text = when (prefs.navDisplayMode) {
                        OrangeProtocol.NavDisplayMode.IMMERSIVE_3D ->
                            "真 3D 无人机 360° 环视视角：支持自由扭头看周边真实建筑、实时方位罗盘与留白店铺牌"
                        OrangeProtocol.NavDisplayMode.MAP_2D ->
                            "高德 2D 俯视平面矢量地图：清晰呈现真实路网折线、建筑平面轮廓、店铺与北向指北针"
                        OrangeProtocol.NavDisplayMode.LITE ->
                            "仅在视野上方保留转向箭头与路口距离，保持日常视线通透"
                    },
                    style = MaterialTheme.typography.bodySmall,
                    color = OrangeColors.InkSecondary,
                )
            }

            // Block 3: ArtSeek Root Navigation Hook
            SectionKicker(title = "定位与路径引擎")

            SurfaceBlock(
                cornerRadius = 20.dp,
                contentPadding = PaddingValues(horizontal = 18.dp, vertical = 4.dp),
            ) {
                SettingToggleRow(
                    title = "Root 仅读高德位置与路径",
                    subtitle = "Root 仅采集当前位置与导航路径；3D/2D 地图、周边建筑与店铺由高德 SDK 提供",
                    checked = prefs.artSeekAmapHookEnabled,
                    onCheckedChange = { app.settingsStore.setArtSeekAmapHook(it) },
                )
                HairlineDivider()
                ArtSeekStatusInlineRow(
                    status = artStatus,
                    onReconnect = {
                        uiScope.launch(Dispatchers.IO) {
                            app.artSeekClient.connectAndPing()
                        }
                    },
                )
            }

            // Subtle bottom Demo toggle for testing
            Spacer(Modifier.height(18.dp))
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.Center,
            ) {
                Text(
                    text = if (navDemo) "停止预览演示流" else "预览演示流",
                    style = MaterialTheme.typography.labelMedium,
                    color = if (navDemo) OrangeColors.Crimson else OrangeColors.InkTertiary,
                    modifier = Modifier
                        .clip(RoundedCornerShape(999.dp))
                        .clickable {
                            if (navDemo) app.navCollector.stopDemoStream(true)
                            else app.navCollector.startDemoStream()
                        }
                        .padding(horizontal = 16.dp, vertical = 8.dp),
                )
            }

            Spacer(Modifier.height(28.dp))
            Spacer(Modifier.navigationBarsPadding())
        }
    }
}

@Composable
private fun DetailNavGuidanceBlock(
    maneuver: OrangeProtocol.Maneuver,
    distToTurnM: Long,
    roadName: String,
    remainingM: Long,
    remainingMin: Int,
    etaText: String,
    sourceHint: String,
    isSimulated: Boolean,
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        MonoIconCircle(
            icon = detailManeuverIcon(maneuver),
            active = !isSimulated,
            size = 46.dp,
            iconSize = 24.dp,
        )
        Column(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            Row(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "${formatDetailDist(distToTurnM)} ${detailManeuverLabel(maneuver)}",
                    style = MaterialTheme.typography.titleMedium.copy(fontFeatureSettings = "tnum"),
                    color = OrangeColors.InkPrimary,
                    maxLines = 1,
                )
                if (isSimulated) {
                    Text(
                        text = "演示",
                        style = MaterialTheme.typography.labelSmall.copy(fontSize = 10.sp),
                        color = OrangeColors.InkSecondary,
                        modifier = Modifier
                            .clip(RoundedCornerShape(4.dp))
                            .background(OrangeColors.SurfaceRaised)
                            .padding(horizontal = 5.dp, vertical = 1.dp),
                    )
                }
            }
            Text(
                text = buildString {
                    append(roadName.ifBlank { "前方路口" })
                    val eta = etaText.ifBlank { if (remainingMin > 0) "约 $remainingMin 分钟" else "" }
                    if (eta.isNotBlank()) {
                        append(" · ")
                        append(eta)
                    }
                    if (remainingM > 0L) {
                        append(" · 剩 ")
                        append(formatDetailDist(remainingM))
                    }
                },
                style = MaterialTheme.typography.bodySmall.copy(fontFeatureSettings = "tnum"),
                color = OrangeColors.InkSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                text = sourceHint,
                style = MaterialTheme.typography.labelSmall,
                color = OrangeColors.InkTertiary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

// =============================================================================
// 2. QQ 音乐 Detail Screen (Star Feature: Lyric Layout & Style Controls)
// =============================================================================

@Composable
fun MusicDetailScreen(
    app: OrangeApplication,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    val uiScope = rememberCoroutineScope()

    val prefs by app.settingsStore.state.collectAsState()
    val musicMeta by app.musicCollector.currentMeta.collectAsState()
    val musicLyric by app.musicCollector.currentLyricText.collectAsState()
    val lyricsSource by app.musicCollector.lyricsSource.collectAsState()
    val musicDemo by app.musicCollector.demoActive.collectAsState()
    val artStatus by app.artSeekClient.status.collectAsState()

    val style = prefs.musicStyle
    val isMinimal = style.layoutMode == OrangeProtocol.MusicLayoutMode.MINIMAL_SINGLE_LINE
    val isPlaying = musicMeta?.playing == true
    val sourceLabel = remember(lyricsSource, musicDemo, musicMeta) {
        when {
            lyricsSource.isNotBlank() && lyricsSource != "空闲" && lyricsSource != "未播放" -> lyricsSource
            musicDemo -> "演示歌词"
            musicMeta != null -> "实时同步"
            else -> "待机"
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(OrangeColors.Canvas),
    ) {
        DetailTopBar(
            title = "QQ 音乐",
            onBack = onBack,
            trailing = {
                StatusBadgePill(
                    label = sourceLabel,
                    active = isPlaying || musicDemo,
                    pulsingDot = isPlaying || musicDemo,
                )
            },
        )

        Column(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp),
        ) {
            Spacer(Modifier.height(4.dp))

            // Block 1: Live Now-Playing Header + Transport & Quick Launch
            SurfaceBlock(
                cornerRadius = 20.dp,
                contentPadding = PaddingValues(18.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    MonoIconCircle(
                        icon = Icons.Rounded.MusicNote,
                        active = isPlaying || musicDemo,
                        size = 44.dp,
                        iconSize = 22.dp,
                    )
                    Column(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(2.dp),
                    ) {
                        Text(
                            text = musicMeta?.title?.takeIf { it.isNotBlank() } ?: "等待播放音乐",
                            style = MaterialTheme.typography.titleMedium,
                            color = OrangeColors.InkPrimary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = musicMeta?.artist?.takeIf { it.isNotBlank() }
                                ?: "打开 QQ 音乐播放歌曲，眼镜实时同步逐字歌词",
                            style = MaterialTheme.typography.bodySmall,
                            color = OrangeColors.InkSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    StatusBadgePill(
                        label = when {
                            isPlaying -> "播放中"
                            musicMeta != null -> "已暂停"
                            else -> "未播放"
                        },
                        active = isPlaying,
                    )
                }

                Spacer(Modifier.height(16.dp))

                // Clean monochrome transport strip
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(18.dp, Alignment.CenterHorizontally),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Box(
                        modifier = Modifier
                            .size(40.dp)
                            .clip(CircleShape)
                            .background(OrangeColors.SurfaceRaised)
                            .clickable { app.musicCollector.skipPrevious() },
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.SkipPrevious,
                            contentDescription = "上一首",
                            tint = OrangeColors.IconMono,
                            modifier = Modifier.size(20.dp),
                        )
                    }

                    Box(
                        modifier = Modifier
                            .size(48.dp)
                            .clip(CircleShape)
                            .background(if (isPlaying) OrangeColors.EmeraldFill else OrangeColors.SurfaceRaisedActive)
                            .clickable { app.musicCollector.togglePlayPause() },
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = if (isPlaying) Icons.Rounded.Pause else Icons.Rounded.PlayArrow,
                            contentDescription = if (isPlaying) "暂停" else "播放",
                            tint = if (isPlaying) OrangeColors.EmeraldInk else Color.White,
                            modifier = Modifier.size(24.dp),
                        )
                    }

                    Box(
                        modifier = Modifier
                            .size(40.dp)
                            .clip(CircleShape)
                            .background(OrangeColors.SurfaceRaised)
                            .clickable { app.musicCollector.skipNext() },
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.SkipNext,
                            contentDescription = "下一首",
                            tint = OrangeColors.IconMono,
                            modifier = Modifier.size(20.dp),
                        )
                    }
                }

                Spacer(Modifier.height(16.dp))
                HairlineDivider()
                Spacer(Modifier.height(14.dp))

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    PrimaryPillButton(
                        label = "打开 QQ 音乐",
                        icon = Icons.AutoMirrored.Rounded.OpenInNew,
                        onClick = {
                            if (!app.launchMusicApp()) {
                                Toast.makeText(context, "未检测到 QQ 音乐，请手动打开音乐应用", Toast.LENGTH_SHORT).show()
                            }
                        },
                        modifier = Modifier.weight(1f),
                    )
                    TonalChip(
                        label = "投屏歌词",
                        active = true,
                        onClick = {
                            uiScope.launch(Dispatchers.IO) {
                                app.markProjectionStarted(
                                    kind = ProjectionKind.MUSIC_LIVE,
                                    label = "音乐歌词流转中",
                                )
                                app.bleClient.sendHandoff(OrangeProtocol.HandoffCmd.START_MUSIC)
                                app.musicCollector.startLiveCollection()
                                app.musicCollector.requestImmediateResync()
                            }
                            Toast.makeText(context, "已推送歌词页面至眼镜", Toast.LENGTH_SHORT).show()
                        },
                        modifier = Modifier.weight(1f),
                    )
                }
            }

            // Block 2: Live Mini Monochrome Waveguide Preview Strip
            SectionKicker(title = "波导歌词实时预览")

            val rawTitle = musicMeta?.title?.trim().orEmpty()
            val rawArtist = musicMeta?.artist?.trim().orEmpty()
            val rawLyric = musicLyric.trim()
            val hasRealTrack = rawTitle.isNotEmpty()
            val hasLiveLyric = rawLyric.isNotEmpty()
            val isLiveContext = hasRealTrack || hasLiveLyric

            MusicWaveguidePreviewStrip(
                style = style,
                trackTitle = when {
                    hasRealTrack -> rawTitle
                    hasLiveLyric -> "实时歌词"
                    else -> "晴天"
                },
                trackArtist = when {
                    hasRealTrack -> rawArtist
                    hasLiveLyric -> "逐字同步"
                    else -> "周杰伦"
                },
                currentLyric = when {
                    hasLiveLyric -> rawLyric
                    hasRealTrack -> if (isPlaying) "正在同步当前歌曲歌词…" else "继续播放以同步逐字歌词"
                    else -> "刮风这天 我试过握着你手"
                },
                prevLyric = if (isLiveContext) "上一句 · 逐字渐隐" else "从前从前 有个人爱你很久",
                nextLyric = if (isLiveContext) "下一句 · 即将高亮" else "但偏偏 风渐渐 把距离吹得好远",
                playing = isPlaying,
            )

            // Block 3: Lyric Layout Mode + Style Toggles
            SectionKicker(title = "歌词布局模式")

            SurfaceBlock(
                cornerRadius = 20.dp,
                contentPadding = PaddingValues(18.dp),
            ) {
                SegmentedPillControl(
                    options = listOf(
                        OrangeProtocol.MusicLayoutMode.CENTERED to "居中三行",
                        OrangeProtocol.MusicLayoutMode.LEFT_ALIGNED to "居左对齐",
                        OrangeProtocol.MusicLayoutMode.MINIMAL_SINGLE_LINE to "极简单句",
                    ),
                    selected = style.layoutMode,
                    onSelect = { mode ->
                        if (style.layoutMode != mode) {
                            app.updateMusicStyleAndSync { it.copy(layoutMode = mode) }
                        }
                    },
                )
                Spacer(Modifier.height(10.dp))
                Text(
                    text = when (style.layoutMode) {
                        OrangeProtocol.MusicLayoutMode.CENTERED ->
                            "居中三行排布，前后句柔和淡化，突出当前逐字歌词"
                        OrangeProtocol.MusicLayoutMode.LEFT_ALIGNED ->
                            "左侧对齐排布，行首对齐更易在移动中快速扫读"
                        OrangeProtocol.MusicLayoutMode.MINIMAL_SINGLE_LINE ->
                            "轻打扰，仅显示当前一句歌词"
                    },
                    style = MaterialTheme.typography.bodySmall,
                    color = OrangeColors.InkSecondary,
                )

                Spacer(Modifier.height(12.dp))
                HairlineDivider()

                SettingToggleRow(
                    title = "粗字体",
                    subtitle = "增强远距户外可读性",
                    checked = style.boldFont,
                    onCheckedChange = { enabled ->
                        app.updateMusicStyleAndSync { it.copy(boldFont = enabled) }
                    },
                )

                HairlineDivider()

                SettingToggleRow(
                    title = "显示进度条与播放按钮",
                    subtitle = if (isMinimal) "极简单句模式下自动隐藏" else "在歌词下方显示播放进度与切歌控制",
                    checked = if (isMinimal) false else style.showControls,
                    enabled = !isMinimal,
                    onCheckedChange = { enabled ->
                        app.updateMusicStyleAndSync { it.copy(showControls = enabled) }
                    },
                )

                HairlineDivider()

                SettingToggleRow(
                    title = "显示顶部歌名与歌手",
                    subtitle = if (isMinimal) "极简单句模式下自动隐藏" else "在波导顶部展示歌曲名称与歌手信息",
                    checked = if (isMinimal) false else style.showHeader,
                    enabled = !isMinimal,
                    onCheckedChange = { enabled ->
                        app.updateMusicStyleAndSync { it.copy(showHeader = enabled) }
                    },
                )
            }

            // Block 4: ArtSeek Root Lyrics Hook
            SectionKicker(title = "歌词采集引擎")

            SurfaceBlock(
                cornerRadius = 20.dp,
                contentPadding = PaddingValues(horizontal = 18.dp, vertical = 4.dp),
            ) {
                SettingToggleRow(
                    title = "ArtSeek Root 歌词采集",
                    subtitle = "直接读取 QQ 音乐内部歌词状态，实现逐字同步",
                    checked = prefs.artSeekMusicHookEnabled,
                    onCheckedChange = { app.settingsStore.setArtSeekMusicHook(it) },
                )
                HairlineDivider()
                ArtSeekStatusInlineRow(
                    status = artStatus,
                    onReconnect = {
                        uiScope.launch(Dispatchers.IO) {
                            app.artSeekClient.connectAndPing()
                        }
                    },
                )
            }

            // Subtle bottom test button
            Spacer(Modifier.height(18.dp))
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.Center,
            ) {
                Text(
                    text = if (musicDemo) "停止歌词演示流" else "歌词演示流",
                    style = MaterialTheme.typography.labelMedium,
                    color = if (musicDemo) OrangeColors.Crimson else OrangeColors.InkTertiary,
                    modifier = Modifier
                        .clip(RoundedCornerShape(999.dp))
                        .clickable {
                            if (musicDemo) app.musicCollector.stopDemoStream(true)
                            else app.musicCollector.startDemoStream()
                        }
                        .padding(horizontal = 16.dp, vertical = 8.dp),
                )
            }

            Spacer(Modifier.height(28.dp))
            Spacer(Modifier.navigationBarsPadding())
        }
    }
}

@Composable
private fun MusicWaveguidePreviewStrip(
    style: OrangeProtocol.MusicStyleConfig,
    trackTitle: String,
    trackArtist: String,
    currentLyric: String,
    prevLyric: String,
    nextLyric: String,
    playing: Boolean,
) {
    val isMinimal = style.layoutMode == OrangeProtocol.MusicLayoutMode.MINIMAL_SINGLE_LINE
    val isLeft = style.layoutMode == OrangeProtocol.MusicLayoutMode.LEFT_ALIGNED
    val horizAlign = if (isLeft) Alignment.Start else Alignment.CenterHorizontally
    val textAlign = if (isLeft) TextAlign.Start else TextAlign.Center
    val activeWeight = if (style.boldFont) FontWeight.Bold else FontWeight.Normal

    SurfaceBlock(
        cornerRadius = 20.dp,
        containerColor = Color(0xFF060B09),
        borderColor = Color(0xFF1A3A2F),
        contentPadding = PaddingValues(horizontal = 18.dp, vertical = 16.dp),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 124.dp),
            horizontalAlignment = horizAlign,
            verticalArrangement = Arrangement.Center,
        ) {
            AnimatedVisibility(
                visible = !isMinimal && style.showHeader,
                enter = expandVertically(tween(180)) + fadeIn(tween(160)),
                exit = shrinkVertically(tween(160)) + fadeOut(tween(120)),
            ) {
                val headerText = if (trackArtist.isNotBlank()) "$trackTitle · $trackArtist" else trackTitle
                Text(
                    text = headerText,
                    style = MaterialTheme.typography.labelSmall.copy(
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Medium,
                    ),
                    color = OrangeColors.Emerald.copy(alpha = 0.72f),
                    textAlign = textAlign,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(bottom = 10.dp),
                )
            }

            if (isMinimal) {
                Text(
                    text = currentLyric,
                    style = MaterialTheme.typography.titleMedium.copy(
                        fontSize = 16.5.sp,
                        fontWeight = activeWeight,
                    ),
                    color = OrangeColors.Emerald,
                    textAlign = TextAlign.Center,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(vertical = 12.dp),
                )
            } else {
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalAlignment = horizAlign,
                    verticalArrangement = Arrangement.spacedBy(5.dp),
                ) {
                    Text(
                        text = prevLyric,
                        style = MaterialTheme.typography.bodySmall.copy(fontSize = 11.5.sp),
                        color = OrangeColors.Emerald.copy(alpha = 0.34f),
                        textAlign = textAlign,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = if (isLeft) Arrangement.Start else Arrangement.Center,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (isLeft) {
                            Box(
                                modifier = Modifier
                                    .padding(end = 8.dp)
                                    .width(2.5.dp)
                                    .height(16.dp)
                                    .clip(RoundedCornerShape(2.dp))
                                    .background(OrangeColors.Emerald),
                            )
                        }
                        Text(
                            text = currentLyric,
                            style = MaterialTheme.typography.bodyLarge.copy(
                                fontSize = 15.5.sp,
                                fontWeight = activeWeight,
                            ),
                            color = OrangeColors.Emerald,
                            textAlign = textAlign,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Text(
                        text = nextLyric,
                        style = MaterialTheme.typography.bodySmall.copy(fontSize = 11.5.sp),
                        color = OrangeColors.Emerald.copy(alpha = 0.42f),
                        textAlign = textAlign,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
            }

            AnimatedVisibility(
                visible = !isMinimal && style.showControls,
                enter = expandVertically(tween(180)) + fadeIn(tween(160)),
                exit = shrinkVertically(tween(160)) + fadeOut(tween(120)),
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(top = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    LinearProgressIndicator(
                        progress = { 0.42f },
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(2.5.dp)
                            .clip(RoundedCornerShape(2.dp)),
                        color = OrangeColors.Emerald.copy(alpha = 0.85f),
                        trackColor = Color(0xFF153429),
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = if (isLeft) {
                            Arrangement.spacedBy(18.dp, Alignment.Start)
                        } else {
                            Arrangement.spacedBy(22.dp, Alignment.CenterHorizontally)
                        },
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.SkipPrevious,
                            contentDescription = null,
                            tint = OrangeColors.Emerald.copy(alpha = 0.62f),
                            modifier = Modifier.size(15.dp),
                        )
                        Icon(
                            imageVector = if (playing) Icons.Rounded.Pause else Icons.Rounded.PlayArrow,
                            contentDescription = null,
                            tint = OrangeColors.Emerald,
                            modifier = Modifier.size(16.dp),
                        )
                        Icon(
                            imageVector = Icons.Rounded.SkipNext,
                            contentDescription = null,
                            tint = OrangeColors.Emerald.copy(alpha = 0.62f),
                            modifier = Modifier.size(15.dp),
                        )
                    }
                }
            }
        }
    }
}

// =============================================================================
// 3. 阅读 Detail Screen (Pure Legado Only — Zero Offline TXT)
// =============================================================================

@Composable
fun ReaderDetailScreen(
    app: OrangeApplication,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    val uiScope = rememberCoroutineScope()

    val legadoBooks by app.bookshelf.legadoBooks.collectAsState()
    val legadoStatusRaw by app.bookshelf.legadoStatus.collectAsState()
    val activeLegadoBookUrl by app.bookshelf.activeLegadoBookUrl.collectAsState()
    val isSyncing by app.bookshelf.isSyncing.collectAsState()
    val lastWriteBackStatus by app.bookshelf.lastWriteBackStatus.collectAsState()

    val legadoStatusNullable: String? = legadoStatusRaw
    val legadoStatus: String = legadoStatusNullable.orEmpty()

    LaunchedEffect(Unit) {
        withContext(Dispatchers.IO) {
            app.bookshelf.refreshLegadoBookshelf()
        }
    }

    val sortedBooks = remember(legadoBooks) {
        legadoBooks.sortedByDescending { it.durChapterTime }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(OrangeColors.Canvas),
    ) {
        DetailTopBar(
            title = "阅读",
            onBack = onBack,
            trailing = {
                StatusBadgePill(
                    label = when {
                        isSyncing -> "同步中"
                        sortedBooks.isNotEmpty() -> "${sortedBooks.size} 本书"
                        else -> "未同步"
                    },
                    active = sortedBooks.isNotEmpty() || activeLegadoBookUrl != null,
                    pulsingDot = isSyncing,
                )
            },
        )

        Column(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp),
        ) {
            Spacer(Modifier.height(4.dp))

            // Block 1: Legado Connection Status & Quick Actions
            SurfaceBlock(
                cornerRadius = 20.dp,
                contentPadding = PaddingValues(18.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    MonoIconCircle(
                        icon = Icons.Rounded.AutoStories,
                        active = sortedBooks.isNotEmpty() || activeLegadoBookUrl != null,
                        size = 44.dp,
                        iconSize = 22.dp,
                    )
                    Column(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(2.dp),
                    ) {
                        Text(
                            text = "阅读 (Legado)",
                            style = MaterialTheme.typography.titleMedium,
                            color = OrangeColors.InkPrimary,
                        )
                        Text(
                            text = buildString {
                                append(legadoStatus.ifBlank { "等待连接 Legado 同步书架" })
                                val wb = lastWriteBackStatus
                                if (!wb.isNullOrBlank()) {
                                    append(" · ")
                                    append(wb)
                                }
                            },
                            style = MaterialTheme.typography.bodySmall,
                            color = if (sortedBooks.isNotEmpty()) OrangeColors.Emerald else OrangeColors.InkSecondary,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }

                Spacer(Modifier.height(16.dp))
                HairlineDivider()
                Spacer(Modifier.height(14.dp))

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    TonalChip(
                        label = if (isSyncing) "刷新中…" else "刷新书架",
                        icon = Icons.Rounded.Refresh,
                        enabled = !isSyncing,
                        onClick = {
                            uiScope.launch {
                                withContext(Dispatchers.IO) {
                                    app.bookshelf.refreshLegadoBookshelf()
                                }
                                val count = app.bookshelf.legadoBooks.value.size
                                val msg = if (count > 0) {
                                    "已同步 $count 本 Legado 书架书籍"
                                } else {
                                    "未读取到 Legado 书架，请确认已打开阅读并开启 Web 服务"
                                }
                                Toast.makeText(context, msg, Toast.LENGTH_SHORT).show()
                            }
                        },
                        modifier = Modifier.weight(1f),
                    )
                    PrimaryPillButton(
                        label = "打开阅读 App",
                        icon = Icons.AutoMirrored.Rounded.OpenInNew,
                        onClick = {
                            if (!app.launchLegadoApp()) {
                                Toast.makeText(context, "未检测到已安装的阅读 (Legado) 应用", Toast.LENGTH_SHORT).show()
                            }
                        },
                        modifier = Modifier.weight(1f),
                    )
                }
            }

            // Block 2: Synced Legado Bookshelf
            SectionKicker(title = "Legado 同步书架")

            SurfaceBlock(
                cornerRadius = 20.dp,
                contentPadding = PaddingValues(horizontal = 18.dp, vertical = 6.dp),
            ) {
                if (sortedBooks.isNotEmpty()) {
                    sortedBooks.forEachIndexed { index, book ->
                        if (index > 0) {
                            HairlineDivider()
                        }
                        val isActive = activeLegadoBookUrl == book.bookUrl
                        LegadoDetailBookRow(
                            book = book,
                            isActive = isActive,
                            onPush = {
                                uiScope.launch {
                                    val pushed = withContext(Dispatchers.IO) {
                                        app.bookshelf.pushLegadoBookToGlasses(book)
                                    }
                                    val title = formatDetailBookTitle(book.name)
                                    val msg = if (pushed) {
                                        "已同步 $title 到眼镜"
                                    } else {
                                        "未能推送 $title，请确认阅读章节可用"
                                    }
                                    Toast.makeText(context, msg, Toast.LENGTH_SHORT).show()
                                }
                            },
                        )
                    }
                } else {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(vertical = 26.dp, horizontal = 8.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        MonoIconCircle(
                            icon = Icons.Rounded.MenuBook,
                            active = false,
                            size = 44.dp,
                            iconSize = 22.dp,
                        )
                        Text(
                            text = "暂无已同步书籍",
                            style = MaterialTheme.typography.titleSmall,
                            color = OrangeColors.InkPrimary,
                        )
                        Text(
                            text = "在手机上安装阅读 (Legado) 并添加书籍后自动同步（开启 Web 服务可实时同步正在阅读的页面）",
                            style = MaterialTheme.typography.bodySmall,
                            color = OrangeColors.InkSecondary,
                            textAlign = TextAlign.Center,
                        )
                    }
                }
            }

            Spacer(Modifier.height(28.dp))
            Spacer(Modifier.navigationBarsPadding())
        }
    }
}

@Composable
private fun LegadoDetailBookRow(
    book: LegadoBook,
    isActive: Boolean,
    onPush: () -> Unit,
) {
    val safeTotal = book.totalChapterNum.coerceAtLeast(1)
    val displayChapter = (book.durChapterIndex + 1).coerceAtLeast(1)
    val chapterTitle = book.durChapterTitle.ifBlank { "第 $displayChapter 章" }
    val progress = ((book.durChapterIndex + 1f) / safeTotal).coerceIn(0f, 1f)
    val progressPct = (progress * 100f).toInt().coerceIn(0, 100)

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onPush)
            .padding(vertical = 14.dp),
        verticalArrangement = Arrangement.spacedBy(9.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(
                modifier = Modifier
                    .weight(1f)
                    .padding(end = 12.dp),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Row(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    if (isActive) {
                        LiveDot(color = OrangeColors.Emerald, pulsing = true, size = 5.5.dp)
                    }
                    Text(
                        text = book.name.ifBlank { "未命名书籍" },
                        style = MaterialTheme.typography.bodyLarge,
                        color = if (isActive) OrangeColors.EmeraldInk else OrangeColors.InkPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f, fill = false),
                    )
                    if (isActive) {
                        Text(
                            text = "已同步",
                            style = MaterialTheme.typography.labelSmall.copy(
                                fontSize = 10.5.sp,
                                fontWeight = FontWeight.Medium,
                            ),
                            color = OrangeColors.Emerald,
                            maxLines = 1,
                            softWrap = false,
                        )
                    }
                }

                val metaLine = buildString {
                    if (book.author.isNotBlank()) {
                        append(book.author.trim())
                        append(" · ")
                    }
                    append(chapterTitle)
                }
                Text(
                    text = metaLine,
                    style = MaterialTheme.typography.bodySmall,
                    color = OrangeColors.InkSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }

            TonalChip(
                label = if (isActive) "重新推送" else "投屏",
                active = isActive,
                onClick = onPush,
            )
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            LinearProgressIndicator(
                progress = { progress },
                modifier = Modifier
                    .weight(1f)
                    .height(2.5.dp)
                    .clip(RoundedCornerShape(2.dp)),
                color = if (isActive) OrangeColors.Emerald else OrangeColors.InkSecondary.copy(alpha = 0.55f),
                trackColor = OrangeColors.SurfaceRaised,
            )
            Text(
                text = "$progressPct% · $displayChapter/$safeTotal 章",
                style = MaterialTheme.typography.labelSmall.copy(fontFeatureSettings = "tnum"),
                color = if (isActive) OrangeColors.Emerald else OrangeColors.InkTertiary,
                maxLines = 1,
            )
        }
    }
}

// =============================================================================
// 4. 消息通知 Detail Screen (All Installed Apps + Real Android App Icons)
// =============================================================================

@Composable
fun NotificationsDetailScreen(
    app: OrangeApplication,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    val uiScope = rememberCoroutineScope()

    val prefs by app.settingsStore.state.collectAsState()
    val listenerEnabled by rememberNotificationAccessGranted()
    val allowedPackages = prefs.notifyAllowedPackages

    var installedApps by remember { mutableStateOf<List<InstalledNotifyApp>>(emptyList()) }
    var isLoadingApps by remember { mutableStateOf(true) }
    var searchQuery by remember { mutableStateOf("") }
    var filterEnabledOnly by remember { mutableStateOf(false) }

    LaunchedEffect(Unit) {
        isLoadingApps = true
        val loaded = withContext(Dispatchers.IO) {
            app.settingsStore.loadInstalledNotifyApps(context)
        }
        installedApps = loaded
        isLoadingApps = false
    }

    val enabledCount = remember(context, installedApps, allowedPackages) {
        if (installedApps.isNotEmpty()) {
            installedApps.count { it.packageName in allowedPackages }
        } else {
            val pm = context.packageManager
            val selfPkg = context.packageName
            allowedPackages.count { pkg ->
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
    }

    val filteredApps = remember(installedApps, searchQuery, filterEnabledOnly, allowedPackages) {
        val q = searchQuery.trim()
        installedApps.filter { item ->
            val matchesFilter = !filterEnabledOnly || (item.packageName in allowedPackages)
            val matchesSearch = q.isEmpty() ||
                item.label.contains(q, ignoreCase = true) ||
                item.packageName.contains(q, ignoreCase = true)
            matchesFilter && matchesSearch
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(OrangeColors.Canvas),
    ) {
        DetailTopBar(
            title = "消息通知",
            onBack = onBack,
            trailing = {
                TonalChip(
                    label = "测试通知",
                    active = true,
                    onClick = {
                        uiScope.launch(Dispatchers.IO) {
                            val id = detailTestNotifySeq.incrementAndGet()
                            val sampleApp = installedApps.firstOrNull { it.packageName in allowedPackages }
                                ?: installedApps.firstOrNull()
                            val samplePkg = sampleApp?.packageName ?: "com.tencent.mm"
                            val sampleKind = sampleApp?.kind ?: OrangeProtocol.NotifyAppKind.WECHAT
                            val sampleLabel = sampleApp?.label ?: "微信"
                            val iconBytes = AppIconExtractor.extractForPackage(context, samplePkg)
                            val toast = OrangeProtocol.NotificationToast(
                                id = id,
                                app = sampleKind,
                                ttlMs = 5_000,
                                sender = "$sampleLabel · 雷鸟 IO",
                                preview = "通知转发与真实应用图标同步测试",
                                icon16x16 = iconBytes,
                            )
                            app.bleClient.sendNotify(OrangeProtocol.NotifyMessage.Toast(toast))
                        }
                        Toast.makeText(context, "已发送测试通知到眼镜", Toast.LENGTH_SHORT).show()
                    },
                )
            },
        )

        LazyColumn(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth(),
            contentPadding = PaddingValues(horizontal = 16.dp, vertical = 4.dp),
        ) {
            // Permission Banner when Notification Listener Access is not granted
            if (!listenerEnabled) {
                item(key = "perm_banner") {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(18.dp))
                            .background(Color(0xFF1A1A1E))
                            .padding(horizontal = 14.dp, vertical = 12.dp),
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.NotificationsOff,
                            contentDescription = null,
                            tint = OrangeColors.IconMono,
                            modifier = Modifier.size(19.dp),
                        )
                        Text(
                            text = "尚未开启通知访问权限，开启后可将所选应用消息推送到眼镜",
                            style = MaterialTheme.typography.bodySmall,
                            color = OrangeColors.InkSecondary,
                            modifier = Modifier.weight(1f),
                        )
                        Box(
                            modifier = Modifier
                                .clip(RoundedCornerShape(999.dp))
                                .background(OrangeColors.IconMono)
                                .clickable {
                                    runCatching {
                                        context.startActivity(
                                            Intent(AndroidSettings.ACTION_NOTIFICATION_LISTENER_SETTINGS),
                                        )
                                    }
                                }
                                .padding(horizontal = 12.dp, vertical = 6.dp),
                        ) {
                            Text(
                                text = "前往开启",
                                style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                                color = OrangeColors.Canvas,
                            )
                        }
                    }
                    Spacer(Modifier.height(12.dp))
                }
            }

            // Search Pill & Filter Chips
            item(key = "search_and_filter") {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(46.dp)
                            .clip(RoundedCornerShape(16.dp))
                            .background(OrangeColors.SurfaceCard)
                            .padding(horizontal = 14.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Search,
                            contentDescription = null,
                            tint = OrangeColors.InkTertiary,
                            modifier = Modifier.size(18.dp),
                        )
                        Box(
                            modifier = Modifier.weight(1f),
                            contentAlignment = Alignment.CenterStart,
                        ) {
                            if (searchQuery.isEmpty()) {
                                Text(
                                    text = "搜索应用名称或包名…",
                                    style = MaterialTheme.typography.bodyMedium,
                                    color = OrangeColors.InkTertiary,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            BasicTextField(
                                value = searchQuery,
                                onValueChange = { searchQuery = it },
                                singleLine = true,
                                textStyle = MaterialTheme.typography.bodyMedium.copy(
                                    color = OrangeColors.InkPrimary,
                                ),
                                cursorBrush = SolidColor(OrangeColors.Emerald),
                                modifier = Modifier.fillMaxWidth(),
                            )
                        }
                        if (searchQuery.isNotEmpty()) {
                            Box(
                                modifier = Modifier
                                    .size(26.dp)
                                    .clip(CircleShape)
                                    .background(OrangeColors.SurfaceRaised)
                                    .clickable { searchQuery = "" },
                                contentAlignment = Alignment.Center,
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.Close,
                                    contentDescription = "清除搜索",
                                    tint = OrangeColors.InkSecondary,
                                    modifier = Modifier.size(14.dp),
                                )
                            }
                        }
                    }

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        TonalChip(
                            label = if (installedApps.isNotEmpty()) "全部 (${installedApps.size})" else "全部",
                            active = !filterEnabledOnly,
                            onClick = { filterEnabledOnly = false },
                        )
                        TonalChip(
                            label = "已开启 ($enabledCount)",
                            active = filterEnabledOnly,
                            onClick = { filterEnabledOnly = true },
                        )
                    }
                }
                Spacer(Modifier.height(12.dp))
            }

            // Loading / Empty / Lazy App Rows inside unified borderless #141416 surface
            when {
                isLoadingApps -> {
                    item(key = "loading_apps") {
                        SurfaceBlock(
                            cornerRadius = 20.dp,
                            contentPadding = PaddingValues(vertical = 36.dp, horizontal = 18.dp),
                        ) {
                            Column(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalAlignment = Alignment.CenterHorizontally,
                                verticalArrangement = Arrangement.spacedBy(12.dp),
                            ) {
                                CircularProgressIndicator(
                                    color = OrangeColors.Emerald,
                                    strokeWidth = 2.dp,
                                    modifier = Modifier.size(24.dp),
                                )
                                Text(
                                    text = "正在读取已安装应用…",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = OrangeColors.InkSecondary,
                                )
                            }
                        }
                    }
                }
                filteredApps.isEmpty() -> {
                    item(key = "empty_apps") {
                        SurfaceBlock(
                            cornerRadius = 20.dp,
                            contentPadding = PaddingValues(vertical = 32.dp, horizontal = 18.dp),
                        ) {
                            Column(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalAlignment = Alignment.CenterHorizontally,
                                verticalArrangement = Arrangement.spacedBy(10.dp),
                            ) {
                                Text(
                                    text = if (searchQuery.isNotBlank()) "未找到匹配的应用" else "暂无已开启推送的应用",
                                    style = MaterialTheme.typography.bodyMedium,
                                    color = OrangeColors.InkSecondary,
                                )
                                if (searchQuery.isNotBlank() || filterEnabledOnly) {
                                    TonalChip(
                                        label = "查看全部应用",
                                        onClick = {
                                            searchQuery = ""
                                            filterEnabledOnly = false
                                        },
                                    )
                                }
                            }
                        }
                    }
                }
                else -> {
                    val lastIdx = filteredApps.lastIndex
                    itemsIndexed(
                        items = filteredApps,
                        key = { _, item -> item.packageName },
                    ) { index, item ->
                        val isEnabled = item.packageName in allowedPackages
                        val shape = when {
                            filteredApps.size == 1 -> RoundedCornerShape(20.dp)
                            index == 0 -> RoundedCornerShape(topStart = 20.dp, topEnd = 20.dp)
                            index == lastIdx -> RoundedCornerShape(bottomStart = 20.dp, bottomEnd = 20.dp)
                            else -> RoundedCornerShape(0.dp)
                        }

                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(shape)
                                .background(OrangeColors.SurfaceCard),
                        ) {
                            if (index > 0) {
                                HairlineDivider(insetStart = 66.dp, insetEnd = 16.dp)
                            }
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clickable {
                                        app.settingsStore.setPackageNotifyEnabled(item.packageName, !isEnabled)
                                    }
                                    .padding(horizontal = 16.dp, vertical = 12.dp),
                                horizontalArrangement = Arrangement.spacedBy(12.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                InstalledAppIcon(
                                    packageName = item.packageName,
                                    contentDescription = item.label,
                                    size = 36.dp,
                                )
                                Column(
                                    modifier = Modifier.weight(1f),
                                    verticalArrangement = Arrangement.spacedBy(1.dp),
                                ) {
                                    Text(
                                        text = item.label,
                                        style = MaterialTheme.typography.bodyLarge,
                                        color = OrangeColors.InkPrimary,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                    if (searchQuery.isNotBlank()) {
                                        Text(
                                            text = item.packageName,
                                            style = MaterialTheme.typography.labelSmall,
                                            color = OrangeColors.InkTertiary,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                    }
                                }
                                MinimalSwitch(
                                    checked = isEnabled,
                                    onCheckedChange = { checked ->
                                        app.settingsStore.setPackageNotifyEnabled(item.packageName, checked)
                                    },
                                )
                            }
                        }
                    }
                }
            }

            item(key = "bottom_spacer") {
                Spacer(Modifier.height(28.dp))
                Spacer(Modifier.navigationBarsPadding())
            }
        }
    }
}

@Composable
private fun InstalledAppIcon(
    packageName: String,
    contentDescription: String,
    size: Dp = 36.dp,
) {
    val context = LocalContext.current
    var bitmap by remember(packageName) {
        mutableStateOf(AppIconBitmapCache.get(packageName))
    }

    LaunchedEffect(packageName) {
        if (bitmap == null) {
            val loaded = withContext(Dispatchers.IO) {
                runCatching {
                    val drawable = context.packageManager.getApplicationIcon(packageName)
                    val px = (42 * context.resources.displayMetrics.density).roundToInt().coerceIn(56, 128)
                    drawable.toBitmap(width = px, height = px, config = Bitmap.Config.ARGB_8888).asImageBitmap()
                }.getOrNull()
            }
            if (loaded != null) {
                AppIconBitmapCache.put(packageName, loaded)
                bitmap = loaded
            }
        }
    }

    val shape = RoundedCornerShape(10.dp)
    val loadedBmp = bitmap
    if (loadedBmp != null) {
        Image(
            bitmap = loadedBmp,
            contentDescription = contentDescription,
            contentScale = ContentScale.Crop,
            modifier = Modifier
                .size(size)
                .clip(shape),
        )
    } else {
        Box(
            modifier = Modifier
                .size(size)
                .clip(shape)
                .background(OrangeColors.IconWell),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                imageVector = Icons.Rounded.NotificationsActive,
                contentDescription = contentDescription,
                tint = OrangeColors.IconMono,
                modifier = Modifier.size(18.dp),
            )
        }
    }
}

// =============================================================================
// 5. 贴耳流转 Detail Screen (Strict Foreground Handoff + Floating Ball)
// =============================================================================

@Composable
fun HandoffDetailScreen(
    app: OrangeApplication,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    val uiScope = rememberCoroutineScope()

    val prefs by app.settingsStore.state.collectAsState()
    val connState by app.bleClient.connectionState.collectAsState()
    val rssi by app.bleClient.lastRssiDbm.collectAsState()
    val earTelemetry by app.earTouchDetector.telemetry.collectAsState()
    val overlayGranted by rememberOverlayPermissionGranted()

    val isConnected = connState == GlassesBleClient.ConnectionState.CONNECTED ||
        connState == GlassesBleClient.ConnectionState.AUTHENTICATED
    val hasLiveRssi = isConnected && rssi > -99

    var rssiThreshold by remember(prefs.earTouchRssiThresholdDbm) {
        mutableFloatStateOf(prefs.earTouchRssiThresholdDbm.coerceIn(-70, -40).toFloat())
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(OrangeColors.Canvas),
    ) {
        DetailTopBar(
            title = "贴耳流转",
            onBack = onBack,
            trailing = {
                StatusBadgePill(
                    label = if (prefs.earTouchEnabled) "已开启" else "已关闭",
                    active = prefs.earTouchEnabled,
                )
            },
        )

        Column(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp),
        ) {
            Spacer(Modifier.height(4.dp))

            // Block 1: Core Ear-Touch & Foreground Policy Toggles
            SurfaceBlock(
                cornerRadius = 20.dp,
                contentPadding = PaddingValues(horizontal = 18.dp, vertical = 4.dp),
            ) {
                SettingToggleRow(
                    title = "贴耳自动流转",
                    subtitle = "手机靠近右镜腿自动将当前页面接力投屏到眼镜",
                    checked = prefs.earTouchEnabled,
                    onCheckedChange = { app.settingsStore.setEarTouchEnabled(it) },
                )

                HairlineDivider()

                SettingToggleRow(
                    title = "严格前台页面检测",
                    subtitle = "仅在前台处于导航页、歌词页或阅读页时流转",
                    checked = prefs.strictForegroundHandoff,
                    onCheckedChange = { app.setStrictForegroundHandoff(it) },
                )

                HairlineDivider()

                SettingToggleRow(
                    title = "流转后自动息屏",
                    subtitle = "贴耳流转后熄灭手机屏幕，再次点亮手机自动暂停投影",
                    checked = prefs.earTouchAutoSleepPhone,
                    onCheckedChange = { app.settingsStore.setEarTouchAutoSleep(it) },
                )
            }

            // Block 2: Projection Control Floating Ball
            SectionKicker(title = "投影控制悬浮球")

            SurfaceBlock(
                cornerRadius = 20.dp,
                contentPadding = PaddingValues(horizontal = 18.dp, vertical = 4.dp),
            ) {
                SettingToggleRow(
                    title = "投影控制悬浮球",
                    subtitle = "投屏期间显示轻量化悬浮球，随时暂停、继续或停止投影",
                    checked = prefs.floatingBallEnabled,
                    onCheckedChange = { enabled ->
                        app.setFloatingBallEnabled(enabled)
                        if (enabled && !ProjectionFloatingBallService.canDrawOverlays(context)) {
                            Toast.makeText(context, "请授予悬浮窗权限以启用投影悬浮球", Toast.LENGTH_SHORT).show()
                        }
                    },
                )

                HairlineDivider()

                if (!overlayGranted) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable {
                                ProjectionFloatingBallService.openOverlayPermissionSettings(context)
                            }
                            .padding(vertical = 14.dp),
                        horizontalArrangement = Arrangement.spacedBy(12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        MonoIconCircle(
                            icon = Icons.Rounded.Layers,
                            active = false,
                            size = 34.dp,
                            iconSize = 17.dp,
                        )
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            Text(
                                text = "悬浮窗权限未开启",
                                style = MaterialTheme.typography.bodyMedium,
                                color = OrangeColors.InkPrimary,
                            )
                            Text(
                                text = "授权后可在任意界面快捷控制眼镜投影",
                                style = MaterialTheme.typography.bodySmall,
                                color = OrangeColors.InkSecondary,
                            )
                        }
                        Box(
                            modifier = Modifier
                                .clip(RoundedCornerShape(999.dp))
                                .background(OrangeColors.IconMono)
                                .clickable {
                                    ProjectionFloatingBallService.openOverlayPermissionSettings(context)
                                }
                                .padding(horizontal = 12.dp, vertical = 6.dp),
                        ) {
                            Text(
                                text = "授予悬浮窗权限",
                                style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                                color = OrangeColors.Canvas,
                            )
                        }
                    }
                } else {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(vertical = 14.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = "悬浮窗权限",
                            style = MaterialTheme.typography.bodyMedium,
                            color = OrangeColors.InkSecondary,
                        )
                        StatusBadgePill(label = "已授权", active = true)
                    }
                }
            }

            // Block 3: RSSI Distance Sensitivity Slider
            SectionKicker(title = "贴耳距离灵敏度")

            SurfaceBlock(
                cornerRadius = 20.dp,
                contentPadding = PaddingValues(18.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = "RSSI 触发阈值",
                        style = MaterialTheme.typography.bodyLarge,
                        color = OrangeColors.InkPrimary,
                    )
                    Text(
                        text = "${rssiThreshold.roundToInt()} dBm",
                        style = MaterialTheme.typography.labelLarge.copy(fontFeatureSettings = "tnum"),
                        color = OrangeColors.Emerald,
                    )
                }

                Spacer(Modifier.height(4.dp))
                Text(
                    text = "数值越高需越贴近右镜腿，数值越低触发距离更宽松",
                    style = MaterialTheme.typography.bodySmall,
                    color = OrangeColors.InkSecondary,
                )

                Spacer(Modifier.height(4.dp))

                WaveguideSlider(
                    value = rssiThreshold,
                    onValueChange = { rssiThreshold = it },
                    onValueChangeFinished = {
                        app.settingsStore.setEarTouchRssiThreshold(
                            rssiThreshold.roundToInt().coerceIn(-70, -40),
                        )
                    },
                    valueRange = -70f..-40f,
                )

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text(
                        text = "-70 dBm · 较灵敏",
                        style = MaterialTheme.typography.labelSmall.copy(fontFeatureSettings = "tnum"),
                        color = OrangeColors.InkTertiary,
                    )
                    Text(
                        text = "-40 dBm · 需紧贴",
                        style = MaterialTheme.typography.labelSmall.copy(fontFeatureSettings = "tnum"),
                        color = OrangeColors.InkTertiary,
                    )
                }

                Spacer(Modifier.height(14.dp))
                HairlineDivider()
                Spacer(Modifier.height(12.dp))

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(2.dp),
                    ) {
                        Text(
                            text = "实时蓝牙信号",
                            style = MaterialTheme.typography.bodyMedium,
                            color = OrangeColors.InkPrimary,
                        )
                        Text(
                            text = if (hasLiveRssi) {
                                "当前 $rssi dBm · ${earTelemetry.lastRejectReason}"
                            } else {
                                "连接眼镜后显示实时信号强度"
                            },
                            style = MaterialTheme.typography.bodySmall.copy(fontFeatureSettings = "tnum"),
                            color = OrangeColors.InkSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    if (hasLiveRssi) {
                        Row(
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            SignalStrengthBars(rssi = rssi, highlighted = rssi >= rssiThreshold.roundToInt())
                            TonalChip(
                                label = "贴耳校准",
                                onClick = {
                                    val calibrated = EarTouchFusionEngine
                                        .calibrateRssiThreshold(rssi)
                                        .coerceIn(-70, -40)
                                    rssiThreshold = calibrated.toFloat()
                                    app.settingsStore.setEarTouchRssiThreshold(calibrated)
                                    Toast.makeText(context, "已校准阈值为 $calibrated dBm", Toast.LENGTH_SHORT).show()
                                },
                            )
                        }
                    }
                }
            }

            // Manual Trigger Test Button
            Spacer(Modifier.height(16.dp))
            PrimaryPillButton(
                label = "立即测试贴耳流转",
                icon = Icons.Rounded.Sensors,
                onClick = {
                    uiScope.launch(Dispatchers.IO) {
                        app.performContextualHandoff(autoSleep = false)
                    }
                    Toast.makeText(context, "已执行一次贴耳流转检测", Toast.LENGTH_SHORT).show()
                },
                modifier = Modifier.fillMaxWidth(),
            )

            Spacer(Modifier.height(28.dp))
            Spacer(Modifier.navigationBarsPadding())
        }
    }
}

// =============================================================================
// Shared Detail Helpers
// =============================================================================

@Composable
internal fun ArtSeekStatusInlineRow(
    status: ArtSeekStatus,
    onReconnect: () -> Unit,
) {
    val (label, subtitle, isReady) = remember(status) {
        when (status) {
            is ArtSeekStatus.Ready -> Triple("已就绪", "${status.detail} · ${status.latencyMs}ms", true)
            ArtSeekStatus.Connecting -> Triple("连接中", "正在握手 ArtSeek Root 守护进程…", false)
            ArtSeekStatus.Idle -> Triple("未启动", "点击连接并探测 ArtSeek Root 引擎", false)
            is ArtSeekStatus.NoRoot -> Triple("无 Root", status.reason, false)
            is ArtSeekStatus.MissingBinary -> Triple("未安装", "缺少二进制 ${status.path}", false)
            is ArtSeekStatus.Error -> Triple("异常", status.message, false)
        }
    }

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onReconnect)
            .padding(vertical = 14.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(
            modifier = Modifier
                .weight(1f)
                .padding(end = 12.dp),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Text(
                text = "ArtSeek 引擎状态",
                style = MaterialTheme.typography.bodyLarge,
                color = OrangeColors.InkPrimary,
            )
            Text(
                text = subtitle,
                style = MaterialTheme.typography.bodySmall.copy(fontFeatureSettings = "tnum"),
                color = OrangeColors.InkSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        StatusBadgePill(
            label = if (isReady) label else "$label · 重连",
            active = isReady,
            pulsingDot = status is ArtSeekStatus.Connecting,
        )
    }
}

private fun detailManeuverIcon(maneuver: OrangeProtocol.Maneuver): ImageVector = when (maneuver) {
    OrangeProtocol.Maneuver.STRAIGHT -> Icons.Rounded.Straight
    OrangeProtocol.Maneuver.TURN_RIGHT -> Icons.Rounded.TurnRight
    OrangeProtocol.Maneuver.TURN_LEFT -> Icons.Rounded.TurnLeft
    OrangeProtocol.Maneuver.SLIGHT_RIGHT -> Icons.Rounded.TurnSlightRight
    OrangeProtocol.Maneuver.SLIGHT_LEFT -> Icons.Rounded.TurnSlightLeft
    OrangeProtocol.Maneuver.UTURN -> Icons.Rounded.UTurnLeft
    OrangeProtocol.Maneuver.ROUNDABOUT -> Icons.Rounded.RoundaboutRight
    OrangeProtocol.Maneuver.ARRIVE -> Icons.Rounded.Flag
}

private fun detailManeuverLabel(maneuver: OrangeProtocol.Maneuver): String = when (maneuver) {
    OrangeProtocol.Maneuver.STRAIGHT -> "直行"
    OrangeProtocol.Maneuver.TURN_RIGHT -> "右转"
    OrangeProtocol.Maneuver.TURN_LEFT -> "左转"
    OrangeProtocol.Maneuver.SLIGHT_RIGHT -> "右前方"
    OrangeProtocol.Maneuver.SLIGHT_LEFT -> "左前方"
    OrangeProtocol.Maneuver.UTURN -> "掉头"
    OrangeProtocol.Maneuver.ROUNDABOUT -> "进环岛"
    OrangeProtocol.Maneuver.ARRIVE -> "到达"
}

internal fun formatDetailDist(meters: Long): String = when {
    meters >= 1000L -> "%.1f公里".format(meters / 1000.0)
    else -> "${meters.coerceAtLeast(0L)}米"
}

private fun formatDetailBookTitle(title: String): String {
    val trimmed = title.trim()
    return if (trimmed.startsWith("《") && trimmed.endsWith("》")) trimmed else "《$trimmed》"
}
