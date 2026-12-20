package com.rayneoorange.os.ui

import android.content.Intent
import android.net.Uri
import android.provider.Settings
import android.widget.Toast
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.BorderStroke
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
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Bluetooth
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.CloudDownload
import androidx.compose.material.icons.rounded.Layers
import androidx.compose.material.icons.rounded.NotificationsActive
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.WarningAmber
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.rayneoorange.os.OrangeApplication
import com.rayneoorange.os.R
import com.rayneoorange.os.ble.GlassesBleClient
import com.rayneoorange.os.ble.SafeOtaValidator
import com.rayneoorange.os.ota.GlassesOsKind
import com.rayneoorange.os.ota.OtaCheckState
import com.rayneoorange.os.ui.theme.HairlineDivider
import com.rayneoorange.os.ui.theme.MonoIconCircle
import com.rayneoorange.os.ui.theme.OrangeColors
import com.rayneoorange.os.ui.theme.PrimaryPillButton
import com.rayneoorange.os.ui.theme.StatusBadgePill
import com.rayneoorange.os.ui.theme.SurfaceBlock
import com.rayneoorange.os.ui.theme.TonalChip
import com.rayneoorange.os.ui.theme.rememberNotificationAccessGranted
import kotlinx.coroutines.launch

private enum class OobeStep(val index: Int, val label: String) {
    WELCOME_PERMS(0, "欢迎与权限"),
    CONNECT_GLASSES(1, "连接眼镜"),
    DETECT_AND_UPDATE(2, "系统检测与更新"),
}

@Composable
fun OobeScreen(
    app: OrangeApplication,
    hasBlePermissions: Boolean,
    onRequestBlePermissions: () -> Unit,
    onCompleteOobe: () -> Unit,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()

    var step by remember { mutableStateOf(OobeStep.WELCOME_PERMS) }
    var probingOs by remember { mutableStateOf(false) }
    var flashBusy by remember { mutableStateOf(false) }
    var flashDoneMessage by remember { mutableStateOf<String?>(null) }
    var overlayRefreshTick by remember { mutableIntStateOf(0) }

    val connState by app.bleClient.connectionState.collectAsState()
    val scannedDevices by app.bleClient.scannedDevices.collectAsState()
    val connectedInfo by app.bleClient.connectedDevice.collectAsState()
    val detectedOs by app.detectedOsKind.collectAsState()
    val preflight by app.detectedPreflight.collectAsState()
    val bootStatus by app.parsedBootStatus.collectAsState()
    val otaCheckState by app.githubOta.checkState.collectAsState()
    val otaDownloadState by app.githubOta.downloadState.collectAsState()
    val otaProgress by app.otaProgress.collectAsState()
    val prefs by app.settingsStore.state.collectAsState()

    val hasNotificationAccess by rememberNotificationAccessGranted()
    val hasOverlayPermission = remember(overlayRefreshTick) {
        Settings.canDrawOverlays(context)
    }

    val isConnected = connState == GlassesBleClient.ConnectionState.CONNECTED ||
        connState == GlassesBleClient.ConnectionState.AUTHENTICATED

    // Auto-start BLE scan when entering step 1
    LaunchedEffect(step, hasBlePermissions, isConnected) {
        if (step == OobeStep.CONNECT_GLASSES && hasBlePermissions && !isConnected) {
            app.bleClient.startScan(false)
        }
        if (step == OobeStep.CONNECT_GLASSES && isConnected) {
            app.bleClient.stopScan()
            step = OobeStep.DETECT_AND_UPDATE
        }
    }

    // Auto-probe OS and check GitHub manifest when entering step 2
    LaunchedEffect(step, isConnected) {
        if (step == OobeStep.DETECT_AND_UPDATE) {
            probingOs = true
            try {
                if (isConnected) {
                    app.detectConnectedGlassesOs()
                }
                app.checkGithubUpdates()
            } finally {
                probingOs = false
            }
        }
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(OrangeColors.Canvas),
    ) {
        // Atmospheric Top Emerald Glow
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(360.dp)
                .align(Alignment.TopCenter)
                .background(
                    brush = Brush.verticalGradient(
                        colorStops = arrayOf(
                            0.00f to OrangeColors.HeroGlowTop,
                            0.45f to OrangeColors.HeroGlowMid,
                            0.80f to OrangeColors.HeroGlowFade,
                            1.00f to Color.Transparent,
                        ),
                    ),
                ),
        )

        Column(
            modifier = Modifier
                .fillMaxSize()
                .statusBarsPadding()
                .navigationBarsPadding()
                .padding(horizontal = 20.dp),
        ) {
            // Top bar: Step indicator + Skip button
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 8.dp, bottom = 12.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Row(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    OobeStep.entries.forEach { s ->
                        val active = s.index <= step.index
                        Box(
                            modifier = Modifier
                                .height(4.dp)
                                .size(width = if (s == step) 28.dp else 12.dp, height = 4.dp)
                                .clip(CircleShape)
                                .background(if (active) OrangeColors.Emerald else OrangeColors.SurfaceRaised),
                        )
                    }
                }
                TextButton(
                    enabled = !flashBusy && !otaDownloadState.active && otaProgress == null,
                    onClick = {
                        app.bleClient.stopScan()
                        onCompleteOobe()
                    },
                ) {
                    Text(
                        text = "跳过",
                        style = MaterialTheme.typography.labelMedium,
                        color = OrangeColors.InkSecondary,
                    )
                }
            }

            AnimatedContent(
                targetState = step,
                transitionSpec = { fadeIn() togetherWith fadeOut() },
                modifier = Modifier.weight(1f),
                label = "oobeStep",
            ) { currentStep ->
                when (currentStep) {
                    OobeStep.WELCOME_PERMS -> {
                        OobeWelcomeStep(
                            hasBlePermissions = hasBlePermissions,
                            hasNotificationAccess = hasNotificationAccess,
                            hasOverlayPermission = hasOverlayPermission,
                            onRequestBle = onRequestBlePermissions,
                            onOpenNotificationSettings = {
                                runCatching {
                                    context.startActivity(Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS))
                                }
                            },
                            onOpenOverlaySettings = {
                                runCatching {
                                    context.startActivity(
                                        Intent(
                                            Settings.ACTION_MANAGE_OVERLAY_PERMISSION,
                                            Uri.parse("package:${context.packageName}"),
                                        ),
                                    )
                                    overlayRefreshTick++
                                }
                            },
                            onContinue = {
                                if (!hasBlePermissions) {
                                    onRequestBlePermissions()
                                } else {
                                    step = OobeStep.CONNECT_GLASSES
                                }
                            },
                        )
                    }

                    OobeStep.CONNECT_GLASSES -> {
                        OobeConnectStep(
                            connState = connState,
                            scannedDevices = scannedDevices,
                            onRescan = { app.bleClient.startScan(false) },
                            onScanAll = { app.bleClient.startScan(true) },
                            onSelectDevice = { dev ->
                                app.bleClient.stopScan()
                                scope.launch { app.bleClient.connect(dev.device) }
                            },
                            onSkipToMain = {
                                app.bleClient.stopScan()
                                onCompleteOobe()
                            },
                        )
                    }

                    OobeStep.DETECT_AND_UPDATE -> {
                        val useMirror = prefs.otaMirrorPrefix.isNotBlank()
                        OobeDetectAndUpdateStep(
                            deviceName = connectedInfo?.name ?: "RayNeo X3",
                            probingOs = probingOs,
                            detectedOs = detectedOs,
                            bootOsVersion = bootStatus?.os,
                            preflightBattery = preflight?.batteryLevel,
                            preflightOsVersion = preflight?.osVersion,
                            otaCheckState = otaCheckState,
                            otaDownloadState = otaDownloadState,
                            otaProgress = otaProgress,
                            flashBusy = flashBusy,
                            flashDoneMessage = flashDoneMessage,
                            useMirror = useMirror,
                            onToggleMirror = {
                                app.settingsStore.setOtaMirrorPrefix(if (useMirror) "" else "https://ghfast.top/")
                                scope.launch { app.checkGithubUpdates() }
                            },
                            onRecheck = {
                                scope.launch {
                                    probingOs = true
                                    try {
                                        if (isConnected) app.detectConnectedGlassesOs()
                                        app.checkGithubUpdates()
                                    } finally {
                                        probingOs = false
                                    }
                                }
                            },
                            onFlashDual = { manifest ->
                                scope.launch {
                                    flashBusy = true
                                    flashDoneMessage = null
                                    try {
                                        val res = app.downloadAndFlashDualOta(manifest)
                                        res.fold(
                                            onSuccess = {
                                                flashDoneMessage = "双系统包已推送完成！请等待眼镜自动重启进入 RayNeoOrange。"
                                            },
                                            onFailure = { e ->
                                                Toast.makeText(context, "刷写中止: ${e.message}", Toast.LENGTH_LONG).show()
                                            },
                                        )
                                    } finally {
                                        flashBusy = false
                                    }
                                }
                            },
                            onFlashFast = { manifest ->
                                scope.launch {
                                    flashBusy = true
                                    flashDoneMessage = null
                                    try {
                                        val res = app.downloadAndFlashFastOta(manifest)
                                        res.fold(
                                            onSuccess = {
                                                flashDoneMessage = "Fast OTA 更新完成！眼镜正在重启应用新版本。"
                                            },
                                            onFailure = { e ->
                                                Toast.makeText(context, "更新失败: ${e.message}", Toast.LENGTH_LONG).show()
                                            },
                                        )
                                    } finally {
                                        flashBusy = false
                                    }
                                }
                            },
                            onFinish = onCompleteOobe,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun OobeWelcomeStep(
    hasBlePermissions: Boolean,
    hasNotificationAccess: Boolean,
    hasOverlayPermission: Boolean,
    onRequestBle: () -> Unit,
    onOpenNotificationSettings: () -> Unit,
    onOpenOverlaySettings: () -> Unit,
    onContinue: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState()),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Spacer(Modifier.height(4.dp))

        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(170.dp)
                .clip(RoundedCornerShape(24.dp))
                .background(OrangeColors.SurfaceCard),
            contentAlignment = Alignment.Center,
        ) {
            Image(
                painter = painterResource(id = R.drawable.hero_rayneo_x3),
                contentDescription = "RayNeo X3",
                contentScale = ContentScale.Crop,
                modifier = Modifier.fillMaxSize(),
            )
        }

        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Text(
                text = "欢迎使用 RayNeoOrange",
                style = MaterialTheme.typography.headlineSmall,
                fontWeight = FontWeight.SemiBold,
                color = OrangeColors.InkPrimary,
            )
            Text(
                text = "专为 RayNeo X3 打造的裸机 Rust 光波导系统与伴侣应用。请先授予必要权限，随后配对眼镜并自动检测固件状态。",
                style = MaterialTheme.typography.bodySmall,
                color = OrangeColors.InkSecondary,
                lineHeight = 20.sp,
            )
        }

        SurfaceBlock(
            cornerRadius = 20.dp,
            contentPadding = PaddingValues(14.dp),
        ) {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                PermissionRow(
                    icon = Icons.Rounded.Bluetooth,
                    title = "蓝牙与附近设备",
                    subtitle = "必需 · 用于发现并连接 RayNeo X3 及推送 OTA",
                    granted = hasBlePermissions,
                    onGrant = onRequestBle,
                )
                HairlineDivider()
                PermissionRow(
                    icon = Icons.Rounded.NotificationsActive,
                    title = "通知读取权限",
                    subtitle = "推荐 · 同步微信/飞书消息、音乐歌词与导航",
                    granted = hasNotificationAccess,
                    onGrant = onOpenNotificationSettings,
                )
                HairlineDivider()
                PermissionRow(
                    icon = Icons.Rounded.Layers,
                    title = "悬浮窗权限",
                    subtitle = "可选 · 用于贴耳流转快捷悬浮球",
                    granted = hasOverlayPermission,
                    onGrant = onOpenOverlaySettings,
                )
            }
        }

        Spacer(Modifier.weight(1f))

        PrimaryPillButton(
            label = if (hasBlePermissions) "下一步：连接 RayNeo X3" else "一键授予蓝牙权限",
            onClick = onContinue,
            modifier = Modifier
                .fillMaxWidth()
                .padding(bottom = 16.dp),
        )
    }
}

@Composable
private fun PermissionRow(
    icon: ImageVector,
    title: String,
    subtitle: String,
    granted: Boolean,
    onGrant: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(enabled = !granted, onClick = onGrant),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        MonoIconCircle(icon = icon, active = granted)
        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = title,
                style = MaterialTheme.typography.bodyMedium,
                fontWeight = FontWeight.Medium,
                color = OrangeColors.InkPrimary,
            )
            Text(
                text = subtitle,
                style = MaterialTheme.typography.labelSmall,
                color = OrangeColors.InkSecondary,
            )
        }
        if (granted) {
            Icon(
                imageVector = Icons.Rounded.CheckCircle,
                contentDescription = "已授权",
                tint = OrangeColors.Emerald,
                modifier = Modifier.size(20.dp),
            )
        } else {
            TonalChip(label = "去授权", onClick = onGrant)
        }
    }
}

@Composable
private fun OobeConnectStep(
    connState: GlassesBleClient.ConnectionState,
    scannedDevices: List<GlassesBleClient.ScannedDevice>,
    onRescan: () -> Unit,
    onScanAll: () -> Unit,
    onSelectDevice: (GlassesBleClient.ScannedDevice) -> Unit,
    onSkipToMain: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState()),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Text(
                text = "搜索并连接 RayNeo X3",
                style = MaterialTheme.typography.headlineSmall,
                fontWeight = FontWeight.SemiBold,
                color = OrangeColors.InkPrimary,
            )
            Text(
                text = "请展开眼镜镜腿并保持亮屏。无论是原厂 Strix OS 还是已刷 RayNeoOrange，点击列表即可连接。",
                style = MaterialTheme.typography.bodySmall,
                color = OrangeColors.InkSecondary,
                lineHeight = 20.sp,
            )
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            val statusLabel = when (connState) {
                GlassesBleClient.ConnectionState.SCANNING -> "正在扫描附近蓝牙设备..."
                GlassesBleClient.ConnectionState.CONNECTING -> "正在建立 GATT 连接..."
                else -> "发现 ${scannedDevices.size} 台设备"
            }
            StatusBadgePill(label = statusLabel, active = connState == GlassesBleClient.ConnectionState.SCANNING)
            Spacer(Modifier.weight(1f))
            TonalChip(label = "重新扫描", icon = Icons.Rounded.Refresh, onClick = onRescan)
        }

        SurfaceBlock(
            cornerRadius = 20.dp,
            contentPadding = PaddingValues(14.dp),
        ) {
            if (scannedDevices.isEmpty()) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(vertical = 28.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    CircularProgressIndicator(
                        color = OrangeColors.Emerald,
                        strokeWidth = 2.5.dp,
                        modifier = Modifier.size(28.dp),
                    )
                    Text(
                        text = "未发现设备？请确认眼镜已开机且蓝牙已开启",
                        style = MaterialTheme.typography.bodySmall,
                        color = OrangeColors.InkSecondary,
                        textAlign = TextAlign.Center,
                    )
                    TextButton(onClick = onScanAll) {
                        Text("显示全部附近 BLE 设备", color = OrangeColors.Emerald)
                    }
                }
            } else {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    scannedDevices.take(8).forEachIndexed { idx, dev ->
                        if (idx > 0) HairlineDivider()
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clickable { onSelectDevice(dev) }
                                .padding(vertical = 6.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    text = dev.name.ifBlank { "未知设备" },
                                    style = MaterialTheme.typography.bodyMedium,
                                    fontWeight = FontWeight.Medium,
                                    color = if (dev.isHighlighted) OrangeColors.Emerald else OrangeColors.InkPrimary,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                Text(
                                    text = "${dev.address} · ${dev.rssi} dBm${if (dev.matchReason.isNotBlank()) " · ${dev.matchReason}" else ""}",
                                    style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                                    color = OrangeColors.InkTertiary,
                                )
                            }
                            TonalChip(label = "连接", onClick = { onSelectDevice(dev) })
                        }
                    }
                }
            }
        }

        Spacer(Modifier.weight(1f))

        TextButton(
            onClick = onSkipToMain,
            modifier = Modifier
                .align(Alignment.CenterHorizontally)
                .padding(bottom = 16.dp),
        ) {
            Text("暂不连接，先进入主页体验", color = OrangeColors.InkSecondary)
        }
    }
}

@Composable
private fun OobeDetectAndUpdateStep(
    deviceName: String,
    probingOs: Boolean,
    detectedOs: GlassesOsKind,
    bootOsVersion: String?,
    preflightBattery: Int?,
    preflightOsVersion: String?,
    otaCheckState: OtaCheckState,
    otaDownloadState: com.rayneoorange.os.ota.OtaDownloadState,
    otaProgress: GlassesBleClient.OtaProgress?,
    flashBusy: Boolean,
    flashDoneMessage: String?,
    useMirror: Boolean,
    onToggleMirror: () -> Unit,
    onRecheck: () -> Unit,
    onFlashDual: (com.rayneoorange.os.ota.ReleaseManifest) -> Unit,
    onFlashFast: (com.rayneoorange.os.ota.ReleaseManifest) -> Unit,
    onFinish: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState()),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Text(
                text = when (detectedOs) {
                    GlassesOsKind.RAYNEO_ORANGE -> "已检测到 RayNeoOrange"
                    GlassesOsKind.STOCK_STRIX -> "检测到原厂 Strix OS"
                    GlassesOsKind.UNKNOWN -> "正在识别眼镜系统"
                },
                style = MaterialTheme.typography.headlineSmall,
                fontWeight = FontWeight.SemiBold,
                color = OrangeColors.InkPrimary,
            )
            Text(
                text = "已连接设备：$deviceName",
                style = MaterialTheme.typography.bodySmall,
                color = OrangeColors.InkSecondary,
            )
        }

        if (probingOs) {
            SurfaceBlock(cornerRadius = 20.dp, contentPadding = PaddingValues(24.dp)) {
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    CircularProgressIndicator(color = OrangeColors.Emerald, strokeWidth = 2.5.dp)
                    Text(
                        text = "正在查询眼镜固件状态与 GitHub 最新版本...",
                        style = MaterialTheme.typography.bodySmall,
                        color = OrangeColors.InkSecondary,
                    )
                }
            }
        } else {
            val available = otaCheckState as? OtaCheckState.Available
            val manifest = available?.manifest

            SurfaceBlock(cornerRadius = 20.dp, contentPadding = PaddingValues(16.dp)) {
                Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        StatusBadgePill(
                            label = when (detectedOs) {
                                GlassesOsKind.RAYNEO_ORANGE -> "RayNeoOrange · ${bootOsVersion?.ifBlank { "已安装" } ?: "已安装"}"
                                GlassesOsKind.STOCK_STRIX -> "Strix OS ${preflightOsVersion ?: "1.0.8.13"}"
                                GlassesOsKind.UNKNOWN -> "未识别系统"
                            },
                            active = detectedOs == GlassesOsKind.RAYNEO_ORANGE,
                        )
                        TonalChip(
                            label = if (useMirror) "镜像源" else "GitHub 直连",
                            onClick = onToggleMirror,
                        )
                    }

                    if (detectedOs == GlassesOsKind.STOCK_STRIX) {
                        val lowBat = preflightBattery != null && preflightBattery < SafeOtaValidator.MIN_BATTERY_LEVEL
                        Surface(
                            shape = RoundedCornerShape(14.dp),
                            color = if (lowBat) OrangeColors.CrimsonSoft else OrangeColors.SurfaceRaised,
                            border = BorderStroke(
                                1.dp,
                                if (lowBat) OrangeColors.Crimson.copy(alpha = 0.4f) else OrangeColors.Hairline,
                            ),
                        ) {
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(12.dp),
                                horizontalArrangement = Arrangement.spacedBy(10.dp),
                                verticalAlignment = Alignment.Top,
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.WarningAmber,
                                    contentDescription = null,
                                    tint = if (lowBat) OrangeColors.Crimson else OrangeColors.Emerald,
                                    modifier = Modifier.size(18.dp),
                                )
                                Text(
                                    text = buildString {
                                        append("刷入双系统包（Strix 1.0.8.13 + OrangeBootMux + RayNeoOrange）需保持眼镜电量 ≥ 50%")
                                        if (preflightBattery != null) append("（当前 ${preflightBattery}%）")
                                        append("，传输期间请勿折叠镜腿或离开蓝牙范围。支持随时安全回退原厂。")
                                    },
                                    style = MaterialTheme.typography.bodySmall,
                                    color = OrangeColors.InkSecondary,
                                    lineHeight = 18.sp,
                                )
                            }
                        }
                    }

                    when (otaCheckState) {
                        is OtaCheckState.Available -> {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.CloudDownload,
                                    contentDescription = null,
                                    tint = OrangeColors.Emerald,
                                    modifier = Modifier.size(18.dp),
                                )
                                Text(
                                    text = "远端最新版本：${otaCheckState.manifest.tag}",
                                    style = MaterialTheme.typography.bodyMedium,
                                    fontWeight = FontWeight.Medium,
                                    color = OrangeColors.InkPrimary,
                                )
                            }
                            if (otaCheckState.manifest.changelog.isNotBlank()) {
                                Text(
                                    text = otaCheckState.manifest.changelog,
                                    style = MaterialTheme.typography.bodySmall,
                                    color = OrangeColors.InkSecondary,
                                )
                            }
                        }
                        is OtaCheckState.Error -> {
                            Text(
                                text = "无法连接 GitHub：${otaCheckState.message}\n可点击上方切换「镜像源」后重试，或先跳过进入主页。",
                                style = MaterialTheme.typography.bodySmall,
                                color = OrangeColors.Crimson,
                            )
                            TonalChip(label = "重试检查", icon = Icons.Rounded.Refresh, onClick = onRecheck)
                        }
                        else -> Unit
                    }

                    if (otaDownloadState.active || otaDownloadState.statusText.isNotBlank()) {
                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            Text(
                                text = otaDownloadState.statusText,
                                style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                                color = if (otaDownloadState.error != null) OrangeColors.Crimson else OrangeColors.Emerald,
                            )
                            if (otaDownloadState.active) {
                                LinearProgressIndicator(
                                    progress = { otaDownloadState.fraction },
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .height(3.dp)
                                        .clip(RoundedCornerShape(2.dp)),
                                    color = OrangeColors.Emerald,
                                    trackColor = OrangeColors.SurfaceRaised,
                                )
                            }
                        }
                    }

                    if (otaProgress != null) {
                        val frac = if (otaProgress.totalBytes > 0) {
                            (otaProgress.bytesSent.toFloat() / otaProgress.totalBytes).coerceIn(0f, 1f)
                        } else {
                            0f
                        }
                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            Text(
                                text = "${otaProgress.phase} · ${(frac * 100).toInt()}%",
                                style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                                color = OrangeColors.Emerald,
                            )
                            LinearProgressIndicator(
                                progress = { frac },
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(3.dp)
                                    .clip(RoundedCornerShape(2.dp)),
                                color = OrangeColors.Emerald,
                                trackColor = OrangeColors.SurfaceRaised,
                            )
                        }
                    }

                    if (!flashDoneMessage.isNullOrBlank()) {
                        Text(
                            text = flashDoneMessage,
                            style = MaterialTheme.typography.bodySmall,
                            color = OrangeColors.Emerald,
                            fontWeight = FontWeight.Medium,
                        )
                    }
                }
            }

            Spacer(Modifier.weight(1f))

            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(bottom = 16.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                val busy = flashBusy || otaDownloadState.active || otaProgress != null
                when {
                    !flashDoneMessage.isNullOrBlank() -> {
                        PrimaryPillButton(
                            label = "进入 RayNeoOrange 主页",
                            onClick = onFinish,
                            modifier = Modifier.fillMaxWidth(),
                        )
                    }
                    detectedOs == GlassesOsKind.STOCK_STRIX && manifest?.dualBundle != null -> {
                        val lowBat = preflightBattery != null && preflightBattery < SafeOtaValidator.MIN_BATTERY_LEVEL
                        PrimaryPillButton(
                            label = if (busy) "正在下载 / 刷入双系统..." else "一键下载并刷入双系统 (${manifest.tag})",
                            enabled = !busy && !lowBat,
                            onClick = { onFlashDual(manifest) },
                            modifier = Modifier.fillMaxWidth(),
                        )
                        TextButton(
                            enabled = !busy,
                            onClick = onFinish,
                            modifier = Modifier.align(Alignment.CenterHorizontally),
                        ) {
                            Text("先跳过，进入主页", color = OrangeColors.InkSecondary)
                        }
                    }
                    detectedOs == GlassesOsKind.RAYNEO_ORANGE && available?.firmwareUpdateAvailable == true && manifest?.fastPayload != null -> {
                        PrimaryPillButton(
                            label = if (busy) "正在更新固件..." else "一键 Fast OTA 更新至 ${manifest.tag}",
                            enabled = !busy,
                            onClick = { onFlashFast(manifest) },
                            modifier = Modifier.fillMaxWidth(),
                        )
                        TextButton(
                            enabled = !busy,
                            onClick = onFinish,
                            modifier = Modifier.align(Alignment.CenterHorizontally),
                        ) {
                            Text("暂不更新，进入主页", color = OrangeColors.InkSecondary)
                        }
                    }
                    else -> {
                        PrimaryPillButton(
                            label = "开始使用 RayNeoOrange",
                            enabled = !busy,
                            onClick = onFinish,
                            modifier = Modifier.fillMaxWidth(),
                        )
                    }
                }
            }
        }
    }
}
