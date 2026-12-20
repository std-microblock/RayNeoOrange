package com.rayneoorange.os.ui

import android.content.Intent
import android.provider.Settings
import android.widget.Toast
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
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Bluetooth
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.Devices
import androidx.compose.material.icons.rounded.DoubleArrow
import androidx.compose.material.icons.rounded.FactCheck
import androidx.compose.material.icons.rounded.Layers
import androidx.compose.material.icons.rounded.Memory
import androidx.compose.material.icons.rounded.Notifications
import androidx.compose.material.icons.rounded.NotificationsActive
import androidx.compose.material.icons.rounded.PanoramaHorizontal
import androidx.compose.material.icons.rounded.RadioButtonChecked
import androidx.compose.material.icons.rounded.Schedule
import androidx.compose.material.icons.rounded.Science
import androidx.compose.material.icons.rounded.SettingsRemote
import androidx.compose.material.icons.rounded.Sync
import androidx.compose.material.icons.rounded.Terminal
import androidx.compose.material.icons.rounded.TouchApp
import androidx.compose.material.icons.rounded.VerifiedUser
import androidx.compose.material.icons.rounded.WbSunny
import androidx.compose.material3.BottomSheetDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.rayneoorange.os.BuildConfig
import com.rayneoorange.os.OrangeApplication
import com.rayneoorange.os.ble.GlassesBleClient
import com.rayneoorange.os.handoff.ProjectionFloatingBallService
import com.rayneoorange.os.protocol.OrangeProtocol
import com.rayneoorange.os.root.ArtSeekStatus
import com.rayneoorange.os.ui.theme.EditorialHeader
import com.rayneoorange.os.ui.theme.HairlineDivider
import com.rayneoorange.os.ui.theme.MonoIconCircle
import com.rayneoorange.os.ui.theme.MonoListRow
import com.rayneoorange.os.ui.theme.OrangeColors
import com.rayneoorange.os.ui.theme.SectionKicker
import com.rayneoorange.os.ui.theme.StatusBadgePill
import com.rayneoorange.os.ui.theme.SurfaceBlock
import com.rayneoorange.os.ui.theme.rememberNotificationAccessGranted
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import java.util.concurrent.atomic.AtomicLong

private val remoteTestNotifySeq = AtomicLong(850_000L)

private data class MonoGestureGuideItem(
    val icon: ImageVector,
    val title: String,
    val desc: String,
)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TuningTab(
    app: OrangeApplication,
    hasBlePermissions: Boolean,
    onRequestPermissions: () -> Unit,
    onOpenDevicePicker: () -> Unit,
    onOpenDeveloperScreen: () -> Unit,
) {
    val context = LocalContext.current
    val uiScope = rememberCoroutineScope()

    val connState by app.bleClient.connectionState.collectAsState()
    val connectedInfo by app.bleClient.connectedDevice.collectAsState()
    val bootStatus by app.parsedBootStatus.collectAsState()
    val artStatus by app.artSeekClient.status.collectAsState()
    val listenerEnabled by rememberNotificationAccessGranted()
    val overlayGranted by rememberOverlayPermissionGranted()

    var showGestureSheet by remember { mutableStateOf(false) }
    var showHealthSheet by remember { mutableStateOf(false) }
    var showRemoteSheet by remember { mutableStateOf(false) }

    val isConnected = connState == GlassesBleClient.ConnectionState.CONNECTED ||
        connState == GlassesBleClient.ConnectionState.AUTHENTICATED
    val artReady = artStatus is ArtSeekStatus.Ready
    val allHealthy = hasBlePermissions && listenerEnabled && overlayGranted && isConnected

    val artStatusValue = remember(artStatus) {
        when (artStatus) {
            is ArtSeekStatus.Ready -> "已就绪"
            ArtSeekStatus.Connecting -> "连接中…"
            ArtSeekStatus.Idle -> "重连"
            is ArtSeekStatus.NoRoot -> "无 Root · 重连"
            is ArtSeekStatus.MissingBinary -> "未安装 · 重连"
            is ArtSeekStatus.Error -> "重连"
        }
    }
    val artStatusSubtitle = remember(artStatus) {
        when (val st = artStatus) {
            is ArtSeekStatus.Ready -> "${st.detail} · ${st.latencyMs}ms"
            ArtSeekStatus.Connecting -> "正在握手 Root 守护进程…"
            ArtSeekStatus.Idle -> "高德导航与 QQ 音乐深度采集引擎"
            is ArtSeekStatus.NoRoot -> st.reason
            is ArtSeekStatus.MissingBinary -> "未检测到 ${st.path}"
            is ArtSeekStatus.Error -> st.message
        }
    }

    val firmwareLabel = remember(bootStatus, isConnected) {
        val rawOs = bootStatus?.os?.trim().orEmpty()
        when {
            rawOs.isBlank() -> if (isConnected) "RayNeoOrange OS 0.5.2-os" else "待连接"
            rawOs.contains("RayNeo", ignoreCase = true) -> rawOs
            else -> "RayNeoOrange OS $rawOs"
        }
    }

    val connectedName = remember(connectedInfo) {
        connectedInfo?.name?.takeIf { it.isNotBlank() } ?: "RayNeo X3"
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 16.dp),
    ) {
        // 1. Official RayNeo Explore Header (`探索` + right monochrome circular status icon)
        EditorialHeader(
            title = "探索",
            modifier = Modifier.padding(horizontal = 4.dp),
            trailing = {
                Box(
                    modifier = Modifier
                        .size(38.dp)
                        .clip(CircleShape)
                        .background(OrangeColors.IconWell)
                        .clickable { showHealthSheet = true },
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        imageVector = Icons.Rounded.VerifiedUser,
                        contentDescription = "连接与权限体检",
                        tint = if (allHealthy) OrangeColors.Emerald else OrangeColors.IconMono,
                        modifier = Modifier.size(19.dp),
                    )
                }
            },
        )

        // 2. 开始使用 — 2 Equal Monochrome Square Guide Tiles
        SectionKicker(
            title = "开始使用",
            modifier = Modifier.padding(top = 4.dp),
        )

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            ExploreGuideTile(
                icon = Icons.Rounded.FactCheck,
                title = "了解你的眼镜",
                onClick = { showGestureSheet = true },
                modifier = Modifier.weight(1f),
            )
            ExploreGuideTile(
                icon = Icons.Rounded.VerifiedUser,
                title = "连接与权限体检",
                activeIndicator = allHealthy,
                onClick = { showHealthSheet = true },
                modifier = Modifier.weight(1f),
            )
        }

        // 3. 探索更多能力 — ONE Unified Borderless #141416 Flat List Surface
        SectionKicker(title = "探索更多能力")

        SurfaceBlock(cornerRadius = 20.dp) {
            MonoListRow(
                icon = Icons.Rounded.Layers,
                title = "悬浮球权限",
                subtitle = "用于投屏期间随时暂停、继续或停止投影",
                value = if (overlayGranted) "已授权" else "去授权",
                valueColor = if (overlayGranted) OrangeColors.Emerald else OrangeColors.InkPrimary,
                showChevron = !overlayGranted,
                onClick = {
                    ProjectionFloatingBallService.openOverlayPermissionSettings(context)
                },
            )

            HairlineDivider(insetStart = 54.dp)

            MonoListRow(
                icon = Icons.Rounded.Terminal,
                title = "ArtSeek Root 引擎",
                subtitle = artStatusSubtitle,
                value = artStatusValue,
                valueColor = if (artReady) OrangeColors.Emerald else OrangeColors.InkSecondary,
                showChevron = !artReady,
                onClick = {
                    uiScope.launch(Dispatchers.IO) {
                        app.artSeekClient.connectAndPing()
                    }
                    Toast.makeText(context, "正在连接 ArtSeek Root 引擎…", Toast.LENGTH_SHORT).show()
                },
            )

            HairlineDivider(insetStart = 54.dp)

            MonoListRow(
                icon = Icons.Rounded.Notifications,
                title = "通知访问权限",
                subtitle = "用于消息推送、导航与媒体歌词同步",
                value = if (listenerEnabled) "已开启" else "去开启",
                valueColor = if (listenerEnabled) OrangeColors.Emerald else OrangeColors.InkPrimary,
                showChevron = !listenerEnabled,
                onClick = {
                    runCatching {
                        context.startActivity(Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS))
                    }
                },
            )

            HairlineDivider(insetStart = 54.dp)

            MonoListRow(
                icon = Icons.Rounded.SettingsRemote,
                title = "眼镜遥控与唤醒",
                showChevron = true,
                onClick = { showRemoteSheet = true },
            )

            HairlineDivider(insetStart = 54.dp)

            MonoListRow(
                icon = Icons.Rounded.Memory,
                title = "当前固件版本",
                subtitle = "伴侣应用 v${BuildConfig.VERSION_NAME.substringBefore('-')}",
                value = firmwareLabel,
                showChevron = false,
            )

            HairlineDivider(insetStart = 54.dp)

            MonoListRow(
                icon = Icons.Rounded.Science,
                title = "开发者选项 (OTA / 诊断)",
                subtitle = "固件推送、实时遥测与 RAM 日志",
                showChevron = true,
                onClick = onOpenDeveloperScreen,
            )
        }

        // Generous bottom clearance behind floating capsule bottom bar
        Spacer(Modifier.height(108.dp))
        Spacer(Modifier.navigationBarsPadding())
    }

    // Modal Sheet 1: 了解你的眼镜 (6-Gesture Monochrome Guide)
    if (showGestureSheet) {
        val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
        ModalBottomSheet(
            onDismissRequest = { showGestureSheet = false },
            sheetState = sheetState,
            containerColor = OrangeColors.SurfaceSheet,
            dragHandle = {
                BottomSheetDefaults.DragHandle(color = OrangeColors.InkTertiary.copy(alpha = 0.55f))
            },
        ) {
            ExploreGestureGuideSheetContent()
        }
    }

    // Modal Sheet 2: 连接与权限体检
    if (showHealthSheet) {
        val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
        ModalBottomSheet(
            onDismissRequest = { showHealthSheet = false },
            sheetState = sheetState,
            containerColor = OrangeColors.SurfaceSheet,
            dragHandle = {
                BottomSheetDefaults.DragHandle(color = OrangeColors.InkTertiary.copy(alpha = 0.55f))
            },
        ) {
            ConnectionHealthSheetContent(
                hasBlePermissions = hasBlePermissions,
                listenerEnabled = listenerEnabled,
                overlayGranted = overlayGranted,
                artReady = artReady,
                isConnected = isConnected,
                connectedName = connectedName,
                onRequestPermissions = onRequestPermissions,
                onOpenListenerSettings = {
                    runCatching {
                        context.startActivity(Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS))
                    }
                },
                onOpenOverlaySettings = {
                    ProjectionFloatingBallService.openOverlayPermissionSettings(context)
                },
                onReconnectArtSeek = {
                    uiScope.launch(Dispatchers.IO) {
                        app.artSeekClient.connectAndPing()
                    }
                },
                onOpenDevicePicker = {
                    showHealthSheet = false
                    onOpenDevicePicker()
                },
            )
        }
    }

    // Modal Sheet 3: 眼镜遥控与唤醒
    if (showRemoteSheet) {
        val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
        ModalBottomSheet(
            onDismissRequest = { showRemoteSheet = false },
            sheetState = sheetState,
            containerColor = OrangeColors.SurfaceSheet,
            dragHandle = {
                BottomSheetDefaults.DragHandle(color = OrangeColors.InkTertiary.copy(alpha = 0.55f))
            },
        ) {
            GlassesRemoteSheetContent(
                isConnected = isConnected,
                onWakeHome = {
                    uiScope.launch(Dispatchers.IO) {
                        app.bleClient.sendHandoff(OrangeProtocol.HandoffCmd.WAKE_HOME)
                    }
                    Toast.makeText(context, "已发送唤醒眼镜主页指令", Toast.LENGTH_SHORT).show()
                },
                onSendTestToast = {
                    uiScope.launch(Dispatchers.IO) {
                        val id = remoteTestNotifySeq.incrementAndGet()
                        val toast = OrangeProtocol.NotificationToast(
                            id = id,
                            app = OrangeProtocol.NotifyAppKind.WECHAT,
                            ttlMs = 5_000,
                            sender = "RayNeo X3",
                            preview = "通知链路畅通，消息轻提示工作正常。",
                        )
                        app.bleClient.sendNotify(OrangeProtocol.NotifyMessage.Toast(toast))
                    }
                    Toast.makeText(context, "已发送测试通知到眼镜", Toast.LENGTH_SHORT).show()
                },
                onSyncClock = {
                    uiScope.launch(Dispatchers.IO) {
                        app.bleClient.sendClockSyncNow()
                    }
                    Toast.makeText(context, "已同步手机时间到眼镜", Toast.LENGTH_SHORT).show()
                },
            )
        }
    }
}

@Composable
private fun ExploreGuideTile(
    icon: ImageVector,
    title: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    activeIndicator: Boolean = false,
) {
    SurfaceBlock(
        modifier = modifier.height(128.dp),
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
                size = 40.dp,
                iconSize = 20.dp,
            )
            if (activeIndicator) {
                Box(
                    modifier = Modifier
                        .padding(top = 4.dp)
                        .size(6.dp)
                        .clip(CircleShape)
                        .background(OrangeColors.Emerald),
                )
            }
        }

        Spacer(Modifier.weight(1f))

        Text(
            text = title,
            style = MaterialTheme.typography.bodyLarge.copy(
                fontSize = 15.sp,
                fontWeight = FontWeight.Normal,
            ),
            color = OrangeColors.InkPrimary,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
private fun ExploreGestureGuideSheetContent() {
    val gestures = remember {
        listOf(
            MonoGestureGuideItem(
                icon = Icons.Rounded.Sync,
                title = "旋转表冠切项",
                desc = "顺/逆时针拨动右侧表冠，切换主页应用、滚动阅读或切换导航视图",
            ),
            MonoGestureGuideItem(
                icon = Icons.Rounded.RadioButtonChecked,
                title = "短按 / 轻敲确认",
                desc = "确认当前选中项，在音乐界面控制播放或暂停",
            ),
            MonoGestureGuideItem(
                icon = Icons.Rounded.DoubleArrow,
                title = "双击唤起快捷面板",
                desc = "随时呼出波导快捷菜单，配合头部凝视指针快速操控",
            ),
            MonoGestureGuideItem(
                icon = Icons.Rounded.TouchApp,
                title = "长按返回主页时钟",
                desc = "退出当前投屏回到主页时钟，在主页长按可快速熄屏",
            ),
            MonoGestureGuideItem(
                icon = Icons.Rounded.PanoramaHorizontal,
                title = "摇头快速熄屏",
                desc = "左右轻摇头部即可立即熄灭波导显示并结束当前投屏",
            ),
            MonoGestureGuideItem(
                icon = Icons.Rounded.CheckCircle,
                title = "点头确认",
                desc = "收到通知提示或确认弹窗时轻点头部即可免手确认",
            ),
        )
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp)
            .padding(bottom = 32.dp),
    ) {
        Text(
            text = "了解你的眼镜",
            style = MaterialTheme.typography.titleLarge,
            color = OrangeColors.InkPrimary,
        )
        Spacer(Modifier.height(4.dp))
        Text(
            text = "掌握 RayNeo X3 表冠与头部姿态的自然交互方式",
            style = MaterialTheme.typography.bodySmall,
            color = OrangeColors.InkSecondary,
        )
        Spacer(Modifier.height(16.dp))

        gestures.forEachIndexed { idx, item ->
            if (idx > 0) {
                HairlineDivider(insetStart = 54.dp)
            }
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(vertical = 13.dp),
                horizontalArrangement = Arrangement.spacedBy(14.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                MonoIconCircle(
                    icon = item.icon,
                    size = 40.dp,
                    iconSize = 20.dp,
                )
                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    Text(
                        text = item.title,
                        style = MaterialTheme.typography.bodyLarge,
                        color = OrangeColors.InkPrimary,
                    )
                    Text(
                        text = item.desc,
                        style = MaterialTheme.typography.bodySmall,
                        color = OrangeColors.InkSecondary,
                    )
                }
            }
        }
    }
}

@Composable
private fun ConnectionHealthSheetContent(
    hasBlePermissions: Boolean,
    listenerEnabled: Boolean,
    overlayGranted: Boolean,
    artReady: Boolean,
    isConnected: Boolean,
    connectedName: String,
    onRequestPermissions: () -> Unit,
    onOpenListenerSettings: () -> Unit,
    onOpenOverlaySettings: () -> Unit,
    onReconnectArtSeek: () -> Unit,
    onOpenDevicePicker: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp)
            .padding(bottom = 32.dp),
    ) {
        Text(
            text = "连接与权限体检",
            style = MaterialTheme.typography.titleLarge,
            color = OrangeColors.InkPrimary,
        )
        Spacer(Modifier.height(4.dp))
        Text(
            text = "确保蓝牙链路、通知、悬浮窗与采集引擎畅通",
            style = MaterialTheme.typography.bodySmall,
            color = OrangeColors.InkSecondary,
        )
        Spacer(Modifier.height(18.dp))

        HealthCheckItemRow(
            icon = Icons.Rounded.Bluetooth,
            title = "蓝牙连接权限",
            subtitle = "用于发现并稳定连接 RayNeo 眼镜",
            ready = hasBlePermissions,
            readyLabel = "已授权",
            actionLabel = "去授权",
            onAction = onRequestPermissions,
        )

        HairlineDivider(insetStart = 52.dp)

        HealthCheckItemRow(
            icon = Icons.Rounded.Notifications,
            title = "通知访问权限",
            subtitle = "用于消息轻提示、导航与音乐歌词同步",
            ready = listenerEnabled,
            readyLabel = "已开启",
            actionLabel = "去开启",
            onAction = onOpenListenerSettings,
        )

        HairlineDivider(insetStart = 52.dp)

        HealthCheckItemRow(
            icon = Icons.Rounded.Layers,
            title = "悬浮球权限",
            subtitle = "用于投屏期间快捷暂停、继续与停止投影",
            ready = overlayGranted,
            readyLabel = "已授权",
            actionLabel = "去授权",
            onAction = onOpenOverlaySettings,
        )

        HairlineDivider(insetStart = 52.dp)

        HealthCheckItemRow(
            icon = Icons.Rounded.Terminal,
            title = "ArtSeek Root 引擎",
            subtitle = "用于严格前台检测与高德/QQ 音乐深度采集",
            ready = artReady,
            readyLabel = "已就绪",
            actionLabel = "重连",
            onAction = onReconnectArtSeek,
        )

        HairlineDivider(insetStart = 52.dp)

        HealthCheckItemRow(
            icon = Icons.Rounded.Devices,
            title = "眼镜连接状态",
            subtitle = if (isConnected) "当前设备 · $connectedName" else "展开镜腿即可连接附近眼镜",
            ready = isConnected,
            readyLabel = "已连接",
            actionLabel = "去连接",
            onAction = onOpenDevicePicker,
        )
    }
}

@Composable
private fun HealthCheckItemRow(
    icon: ImageVector,
    title: String,
    subtitle: String,
    ready: Boolean,
    readyLabel: String,
    actionLabel: String,
    onAction: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(enabled = !ready, onClick = onAction)
            .padding(vertical = 14.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        MonoIconCircle(
            icon = icon,
            active = ready,
            size = 38.dp,
            iconSize = 19.dp,
        )
        Column(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Text(
                text = title,
                style = MaterialTheme.typography.bodyLarge,
                color = OrangeColors.InkPrimary,
            )
            Text(
                text = subtitle,
                style = MaterialTheme.typography.bodySmall,
                color = OrangeColors.InkSecondary,
            )
        }
        if (ready) {
            StatusBadgePill(
                label = readyLabel,
                active = true,
            )
        } else {
            Box(
                modifier = Modifier
                    .clip(RoundedCornerShape(999.dp))
                    .background(OrangeColors.IconMono)
                    .clickable(onClick = onAction)
                    .padding(horizontal = 13.dp, vertical = 6.dp),
            ) {
                Text(
                    text = actionLabel,
                    style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                    color = OrangeColors.Canvas,
                )
            }
        }
    }
}

@Composable
private fun GlassesRemoteSheetContent(
    isConnected: Boolean,
    onWakeHome: () -> Unit,
    onSendTestToast: () -> Unit,
    onSyncClock: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 20.dp)
            .padding(bottom = 32.dp),
    ) {
        Text(
            text = "眼镜遥控与唤醒",
            style = MaterialTheme.typography.titleLarge,
            color = OrangeColors.InkPrimary,
        )
        Spacer(Modifier.height(4.dp))
        Text(
            text = "一键校验波导唤醒、消息轻提示与系统校时",
            style = MaterialTheme.typography.bodySmall,
            color = OrangeColors.InkSecondary,
        )
        Spacer(Modifier.height(18.dp))

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RemoteActionTile(
                icon = Icons.Rounded.WbSunny,
                label = "唤醒主页",
                active = isConnected,
                onClick = onWakeHome,
                modifier = Modifier.weight(1f),
            )
            RemoteActionTile(
                icon = Icons.Rounded.NotificationsActive,
                label = "测试通知",
                active = false,
                onClick = onSendTestToast,
                modifier = Modifier.weight(1f),
            )
            RemoteActionTile(
                icon = Icons.Rounded.Schedule,
                label = "同步时间",
                active = false,
                onClick = onSyncClock,
                modifier = Modifier.weight(1f),
            )
        }
    }
}

@Composable
private fun RemoteActionTile(
    icon: ImageVector,
    label: String,
    active: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier = modifier
            .clip(RoundedCornerShape(18.dp))
            .background(if (active) OrangeColors.EmeraldFill else OrangeColors.SurfaceRaised)
            .clickable(onClick = onClick)
            .padding(vertical = 18.dp, horizontal = 8.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Icon(
            imageVector = icon,
            contentDescription = label,
            tint = if (active) OrangeColors.EmeraldInk else OrangeColors.IconMono,
            modifier = Modifier.size(22.dp),
        )
        Text(
            text = label,
            style = MaterialTheme.typography.labelMedium,
            color = if (active) OrangeColors.EmeraldInk else OrangeColors.InkPrimary,
            maxLines = 1,
        )
    }
}
