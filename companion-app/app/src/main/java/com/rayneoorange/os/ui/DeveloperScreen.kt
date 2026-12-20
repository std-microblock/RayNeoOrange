package com.rayneoorange.os.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.widget.Toast
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.DeleteSweep
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.Save
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CheckboxDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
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
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.rayneoorange.os.OrangeApplication
import com.rayneoorange.os.ble.GlassesBleClient
import com.rayneoorange.os.ble.SafeOtaValidator
import com.rayneoorange.os.ota.OtaCheckState
import com.rayneoorange.os.handoff.EarTouchFusionEngine
import com.rayneoorange.os.handoff.HandoffLifecycleState
import com.rayneoorange.os.handoff.ProjectionKind
import com.rayneoorange.os.protocol.OrangeProtocol
import com.rayneoorange.os.protocol.ParsedBootStatus
import com.rayneoorange.os.protocol.ParsedLiveTelemetry
import com.rayneoorange.os.reader.LegadoBook
import com.rayneoorange.os.root.ArtSeekStatus
import com.rayneoorange.os.ui.theme.HairlineDivider
import com.rayneoorange.os.ui.theme.MinimalSwitch
import com.rayneoorange.os.ui.theme.OrangeColors
import com.rayneoorange.os.ui.theme.SectionKicker
import com.rayneoorange.os.ui.theme.SettingToggleRow
import com.rayneoorange.os.ui.theme.StatusBadgePill
import com.rayneoorange.os.ui.theme.SurfaceBlock
import com.rayneoorange.os.ui.theme.TonalChip
import com.rayneoorange.os.ui.theme.WaveguideSlider
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import kotlin.math.roundToInt

private enum class DevMirrorMode {
    PAUSED,
    NAV,
    MUSIC,
    READER,
    IDLE,
}

@Composable
fun DeveloperScreen(
    app: OrangeApplication,
    fastOtaFile: File?,
    stockOtaFolder: File?,
    onBack: () -> Unit,
    onInspectOtaFolders: () -> Unit,
    onRunFastOta: () -> Unit,
    onRunPreflight: () -> Unit,
    onRunStockSafeOta: () -> Unit,
    onQueryBootRecord: () -> Unit,
    onQueryTelemetry: () -> Unit,
    onFetchRamLog: () -> Unit,
    onRequestEndTrial: () -> Unit,
    onSaveLogToFile: () -> Unit,
    onOpenOobe: () -> Unit = {},
) {
    val context = LocalContext.current
    val uiScope = rememberCoroutineScope()

    val connState by app.bleClient.connectionState.collectAsState()
    val connectedInfo by app.bleClient.connectedDevice.collectAsState()
    val rssi by app.bleClient.lastRssiDbm.collectAsState()
    val gs by app.bleClient.glassesStatus.collectAsState()
    val prefs by app.settingsStore.state.collectAsState()
    val otaProgress by app.otaProgress.collectAsState()
    val otaCheckState by app.githubOta.checkState.collectAsState()
    val otaDownloadState by app.githubOta.downloadState.collectAsState()
    val preflightSummary by app.lastPreflightSummary.collectAsState()
    val validationReport by app.lastOtaValidation.collectAsState()
    val diagOutput by app.lastDiagOutput.collectAsState()
    val parsedBootStatus by app.parsedBootStatus.collectAsState()
    val parsedLiveTelemetry by app.parsedLiveTelemetry.collectAsState()
    val ramLog by app.lastRamLog.collectAsState()
    val logs by app.logs.collectAsState()
    val artStatus by app.artSeekClient.status.collectAsState()
    val navSource by app.navCollector.lastSource.collectAsState()
    val earTelemetry by app.earTouchDetector.telemetry.collectAsState()
    val handoffState by app.handoffState.collectAsState()
    val pausedByPhoneWake by app.projectionPausedByPhoneWake.collectAsState()
    val navSummary by app.navCollector.currentSummary.collectAsState()
    val musicMeta by app.musicCollector.currentMeta.collectAsState()
    val musicLyric by app.musicCollector.currentLyricText.collectAsState()
    val legadoBooks by app.bookshelf.legadoBooks.collectAsState()
    val activeLegadoBookUrl by app.bookshelf.activeLegadoBookUrl.collectAsState()

    var step1Checked by remember { mutableStateOf(false) }
    var step2Unlocked by remember { mutableStateOf(false) }
    var showStockOtaDialog by remember { mutableStateOf(false) }
    var showRollbackDialog by remember { mutableStateOf(false) }
    var showRawDiagJson by remember { mutableStateOf(false) }

    val isConnected = connState == GlassesBleClient.ConnectionState.CONNECTED ||
        connState == GlassesBleClient.ConnectionState.AUTHENTICATED
    val hasLiveRssi = isConnected && rssi > -99
    val bundleValid = validationReport?.valid == true
    val activeBook = remember(legadoBooks, activeLegadoBookUrl) {
        legadoBooks.firstOrNull { it.bookUrl == activeLegadoBookUrl } ?: legadoBooks.firstOrNull()
    }

    if (showStockOtaDialog) {
        val b = validationReport?.bundle
        AlertDialog(
            onDismissRequest = { showStockOtaDialog = false },
            containerColor = OrangeColors.SurfaceCard,
            title = { Text("确认推送 AP-Only Trial OTA", color = OrangeColors.InkPrimary) },
            text = {
                Text(
                    text = if (b != null) {
                        "文件: ${b.entry.name} (${b.entry.size} B)\n" +
                            "MD5: ${b.entry.md5}\n" +
                            "BurnMode: ${b.entry.burnMode}\n" +
                            "DualMux 1.0.8.13: ${b.isDualPayloadMux10813}\n\n" +
                            "将在进入 Mode 2 前自动校验电量 >= 50% 与空闲状态。是否继续？"
                    } else {
                        "未找到有效 OTA 包。"
                    },
                    style = MaterialTheme.typography.bodySmall,
                    color = OrangeColors.InkSecondary,
                )
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        showStockOtaDialog = false
                        step1Checked = false
                        step2Unlocked = false
                        onRunStockSafeOta()
                    },
                ) {
                    Text("确认刷写", color = OrangeColors.Emerald, fontWeight = FontWeight.Medium)
                }
            },
            dismissButton = {
                TextButton(onClick = { showStockOtaDialog = false }) {
                    Text("取消", color = OrangeColors.InkSecondary)
                }
            },
        )
    }

    if (showRollbackDialog) {
        AlertDialog(
            onDismissRequest = { showRollbackDialog = false },
            containerColor = OrangeColors.SurfaceCard,
            title = { Text("恢复原厂 Strix OS?", color = OrangeColors.Crimson) },
            text = {
                Text(
                    text = "将向眼镜发送 0xF3 kind=6 {\"end\":1}，结束 RayNeoOrange 试用并安全重启回出厂 Strix OS 1.0.8.13。",
                    style = MaterialTheme.typography.bodySmall,
                    color = OrangeColors.InkSecondary,
                )
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        showRollbackDialog = false
                        onRequestEndTrial()
                    },
                ) {
                    Text("安全回退", color = OrangeColors.Crimson, fontWeight = FontWeight.Medium)
                }
            },
            dismissButton = {
                TextButton(onClick = { showRollbackDialog = false }) {
                    Text("取消", color = OrangeColors.InkSecondary)
                }
            },
        )
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(OrangeColors.Canvas)
            .statusBarsPadding()
            .navigationBarsPadding(),
    ) {
        // Clean Monochrome Top Bar
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(OrangeColors.Canvas)
                .padding(horizontal = 8.dp, vertical = 10.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                IconButton(onClick = onBack) {
                    Icon(
                        imageVector = Icons.AutoMirrored.Rounded.ArrowBack,
                        contentDescription = "返回",
                        tint = OrangeColors.IconMono,
                    )
                }
                Text(
                    text = "实验室与工程工具",
                    style = MaterialTheme.typography.titleMedium,
                    color = OrangeColors.InkPrimary,
                )
            }

            StatusBadgePill(
                label = if (isConnected) {
                    val macTail = connectedInfo?.address?.takeLast(8) ?: "BLE"
                    "$macTail · ${if (hasLiveRssi) "${rssi}dBm" else "--"}"
                } else {
                    "未连接"
                },
                active = isConnected,
                pulsingDot = isConnected,
                modifier = Modifier.padding(end = 8.dp),
            )
        }
        HairlineDivider()

        Column(
            modifier = Modifier
                .fillMaxSize()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp),
        ) {
            // 1. Live Waveguide Preview
            SectionKicker(title = "波导实时预览 · LIVE MIRROR")
            DevWaveguidePreview(
                handoffState = handoffState,
                pausedByPhoneWake = pausedByPhoneWake,
                glassesStatus = gs,
                navDisplayMode = prefs.navDisplayMode,
                wakeAngleDeg = prefs.settingsSync.wakeAngleDeg,
                navSummary = navSummary,
                musicMeta = musicMeta,
                musicLyric = musicLyric,
                activeBook = activeBook,
                onToggleNavLite = { app.toggleNavDisplayMode() },
                onMusicTogglePlay = { app.musicCollector.togglePlayPause() },
                onMusicNext = { app.musicCollector.skipNext() },
                onPushReader = { book ->
                    uiScope.launch(Dispatchers.IO) {
                        app.bookshelf.pushLegadoBookToGlasses(book)
                    }
                },
                onResume = { app.resumePausedProjection() },
                onStop = { app.stopAllProjections(sendStopHandoff = true) },
            )

            // 2. 0xF3 Diagnostics & Telemetry Surface
            SectionKicker(title = "0xF3 硬件遥测与诊断")
            SurfaceBlock(
                cornerRadius = 22.dp,
                contentPadding = PaddingValues(16.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    DevActionPill(
                        label = "Boot 记录",
                        enabled = isConnected,
                        onClick = onQueryBootRecord,
                        modifier = Modifier.weight(1f),
                    )
                    DevActionPill(
                        label = "主板遥测",
                        enabled = isConnected,
                        onClick = onQueryTelemetry,
                        modifier = Modifier.weight(1f),
                    )
                    DevActionPill(
                        label = "RAM 日志",
                        enabled = isConnected,
                        onClick = onFetchRamLog,
                        modifier = Modifier.weight(1f),
                    )
                }

                if (parsedBootStatus != null || parsedLiveTelemetry != null) {
                    Spacer(Modifier.height(14.dp))
                    HairlineDivider()
                    FlatTelemetryTable(
                        boot = parsedBootStatus,
                        telemetry = parsedLiveTelemetry,
                    )
                }

                if (diagOutput.isNotBlank()) {
                    Spacer(Modifier.height(12.dp))
                    val hasStructured = parsedBootStatus != null || parsedLiveTelemetry != null
                    val collapsible = hasStructured &&
                        !diagOutput.startsWith("[ERR]") &&
                        (diagOutput.startsWith("Boot Record") || diagOutput.startsWith("Board Telemetry") || diagOutput.trimStart().startsWith("{"))
                    if (collapsible) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clickable { showRawDiagJson = !showRawDiagJson }
                                .padding(vertical = 6.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                text = if (showRawDiagJson) "收起原始 0xF3 JSON" else "展开原始 0xF3 JSON",
                                style = MaterialTheme.typography.labelSmall,
                                color = OrangeColors.InkTertiary,
                            )
                            Icon(
                                imageVector = if (showRawDiagJson) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore,
                                contentDescription = null,
                                tint = OrangeColors.InkTertiary,
                                modifier = Modifier.size(16.dp),
                            )
                        }
                    }
                    if (!collapsible || showRawDiagJson) {
                        MonospaceConsoleBlock(
                            text = diagOutput,
                            color = if (diagOutput.startsWith("[ERR]")) OrangeColors.Crimson else OrangeColors.Emerald,
                        )
                    }
                }

                if (ramLog.isNotBlank()) {
                    Spacer(Modifier.height(12.dp))
                    Text(
                        text = "RAM Log (0xF3 kind=4)",
                        style = MaterialTheme.typography.labelSmall,
                        color = OrangeColors.InkTertiary,
                    )
                    Spacer(Modifier.height(6.dp))
                    MonospaceConsoleBlock(
                        text = ramLog,
                        color = OrangeColors.InkPrimary,
                        maxHeightDp = 180,
                    )
                }
            }

            // 3. Firmware Flashing & Recovery Surface
            SectionKicker(
                title = "固件刷写与系统恢复",
                actionLabel = "刷新扫描",
                onAction = onInspectOtaFolders,
            )

            val fastValid = remember(fastOtaFile) {
                fastOtaFile?.let { runCatching { SafeOtaValidator.validateFastRustPayload(it) }.getOrNull() }
            }

            SurfaceBlock(
                cornerRadius = 22.dp,
                contentPadding = PaddingValues(16.dp),
            ) {
                // GitHub Cloud OTA (releases/latest/download/manifest.json)
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = "GitHub 云端更新",
                            style = MaterialTheme.typography.bodyLarge,
                            color = OrangeColors.InkPrimary,
                        )
                        val checkBadge = when (val st = otaCheckState) {
                            OtaCheckState.Idle -> "未检查"
                            OtaCheckState.Checking -> "检查中..."
                            is OtaCheckState.Available -> if (st.firmwareUpdateAvailable) "有新版 ${st.manifest.tag}" else "已最新 ${st.manifest.tag}"
                            is OtaCheckState.Error -> "检查失败"
                        }
                        Text(
                            text = checkBadge,
                            style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                            color = when (otaCheckState) {
                                is OtaCheckState.Available -> OrangeColors.Emerald
                                is OtaCheckState.Error -> OrangeColors.Crimson
                                else -> OrangeColors.InkTertiary
                            },
                        )
                    }

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        val useMirror = prefs.otaMirrorPrefix.isNotBlank()
                        DevActionPill(
                            label = if (useMirror) "镜像: ghfast.top" else "直连 GitHub",
                            enabled = !otaDownloadState.active,
                            onClick = {
                                app.settingsStore.setOtaMirrorPrefix(if (useMirror) "" else "https://ghfast.top/")
                            },
                            modifier = Modifier.weight(1f),
                        )
                        DevActionPill(
                            label = "检查云端版本",
                            enabled = otaCheckState !is OtaCheckState.Checking && !otaDownloadState.active,
                            accent = true,
                            onClick = {
                                uiScope.launch {
                                    app.checkGithubUpdates()
                                }
                            },
                            modifier = Modifier.weight(1f),
                        )
                    }

                    when (val st = otaCheckState) {
                        is OtaCheckState.Available -> {
                            val m = st.manifest
                            Text(
                                text = buildString {
                                    append("${m.tag}")
                                    if (m.changelog.isNotBlank()) append(" · ${m.changelog}")
                                },
                                style = MaterialTheme.typography.bodySmall,
                                color = OrangeColors.InkSecondary,
                            )
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                DevActionPill(
                                    label = "下载并刷入 Fast OTA",
                                    enabled = isConnected && m.fastPayload != null && !otaDownloadState.active && otaProgress == null,
                                    accent = true,
                                    onClick = {
                                        uiScope.launch {
                                            val res = app.downloadAndFlashFastOta(m)
                                            onInspectOtaFolders()
                                            Toast.makeText(
                                                context,
                                                res.fold(
                                                    onSuccess = { "Fast OTA 完成，眼镜重启中" },
                                                    onFailure = { "Fast OTA 失败: ${it.message}" },
                                                ),
                                                Toast.LENGTH_LONG,
                                            ).show()
                                        }
                                    },
                                    modifier = Modifier.weight(1f),
                                )
                                DevActionPill(
                                    label = "下载双系统包",
                                    enabled = m.dualBundle != null && !otaDownloadState.active && otaProgress == null,
                                    onClick = {
                                        uiScope.launch {
                                            val res = app.githubOta.downloadDualBundle(m, prefs.otaMirrorPrefix)
                                            onInspectOtaFolders()
                                            Toast.makeText(
                                                context,
                                                res.fold(
                                                    onSuccess = { "双系统包已下载并校验通过" },
                                                    onFailure = { "下载失败: ${it.message}" },
                                                ),
                                                Toast.LENGTH_LONG,
                                            ).show()
                                        }
                                    },
                                    modifier = Modifier.weight(1f),
                                )
                            }
                        }
                        is OtaCheckState.Error -> {
                            Text(
                                text = st.message,
                                style = MaterialTheme.typography.bodySmall,
                                color = OrangeColors.Crimson,
                            )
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
                                        .height(2.5.dp)
                                        .clip(RoundedCornerShape(2.dp)),
                                    color = OrangeColors.Emerald,
                                    trackColor = OrangeColors.SurfaceRaised,
                                )
                            }
                        }
                    }

                    DevActionPill(
                        label = "重新打开新手引导 (OOBE)",
                        enabled = otaProgress == null && !otaDownloadState.active,
                        onClick = onOpenOobe,
                        modifier = Modifier.fillMaxWidth(),
                    )
                }

                Spacer(Modifier.height(16.dp))
                HairlineDivider()
                Spacer(Modifier.height(16.dp))

                // Fast Rust OTA
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = "Fast Rust OTA (0xF3 k=10/11/12)",
                            style = MaterialTheme.typography.bodyLarge,
                            color = OrangeColors.InkPrimary,
                        )
                        Text(
                            text = if (fastValid != null) "${fastValid.bytes.size / 1024} KiB OK" else "未检测到包",
                            style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                            color = if (fastValid != null) OrangeColors.Emerald else OrangeColors.InkTertiary,
                        )
                    }

                    Text(
                        text = if (fastValid != null) {
                            "${fastValid.filePath}\nCRC32=0x%08X · SHA256=${fastValid.sha256Hex.take(16)}...".format(fastValid.crc32)
                        } else {
                            "将 orange-payload.bin 放入 /sdcard/Download/RayNeoOrange/ 或应用外部 ota/ 目录"
                        },
                        style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace, fontSize = 11.sp),
                        color = OrangeColors.InkSecondary,
                    )

                    if (otaProgress != null) {
                        val p = otaProgress!!
                        val frac = if (p.totalBytes > 0) (p.bytesSent.toFloat() / p.totalBytes).coerceIn(0f, 1f) else 0f
                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            Text(
                                text = "${p.phase}  ${(frac * 100).toInt()}% (${p.bytesSent / 1024}/${p.totalBytes / 1024} KiB" +
                                    (if (p.speedKbps > 0.1) " · %.1f KB/s".format(p.speedKbps) else "") + ")",
                                style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                                color = OrangeColors.Emerald,
                            )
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

                    DevActionPill(
                        label = "推送 Fast Rust OTA",
                        enabled = isConnected && fastValid != null && otaProgress == null,
                        accent = true,
                        onClick = onRunFastOta,
                        modifier = Modifier.fillMaxWidth(),
                    )
                }

                Spacer(Modifier.height(16.dp))
                HairlineDivider()
                Spacer(Modifier.height(16.dp))

                // Dual-Payload Mux AP-Only Trial OTA (0x09)
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Text(
                        text = "AP-Only Trial OTA (0x09 · Dual-Payload Mux)",
                        style = MaterialTheme.typography.bodyLarge,
                        color = OrangeColors.InkPrimary,
                    )
                    Text(
                        text = "仅允许 BurnMode=1 + TRIAL，SafeOtaValidator 强制拦截 OTA/BTH 分区",
                        style = MaterialTheme.typography.bodySmall,
                        color = OrangeColors.InkSecondary,
                    )

                    DevActionPill(
                        label = "运行只读 Preflight 检查 (OS/电量/存储/空闲)",
                        enabled = isConnected,
                        onClick = onRunPreflight,
                        modifier = Modifier.fillMaxWidth(),
                    )

                    MonospaceConsoleBlock(
                        text = preflightSummary,
                        color = OrangeColors.InkSecondary,
                    )

                    val reportText = validationReport?.let {
                        "目录: ${stockOtaFolder?.absolutePath ?: "--"}\n${it.formatMultiline()}"
                    } ?: "点击上方「刷新扫描」检查 OtaFileInfo.json + nuttx_ap.bin"

                    MonospaceConsoleBlock(
                        text = reportText,
                        color = if (bundleValid) OrangeColors.Emerald else OrangeColors.InkSecondary,
                    )

                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Checkbox(
                            checked = step1Checked,
                            onCheckedChange = {
                                step1Checked = it
                                if (!it) step2Unlocked = false
                            },
                            colors = CheckboxDefaults.colors(
                                checkedColor = OrangeColors.EmeraldFillLifted,
                                uncheckedColor = OrangeColors.InkTertiary,
                                checkmarkColor = OrangeColors.EmeraldInk,
                            ),
                        )
                        Text(
                            text = "Step 1: 已核验 AP-only TRIAL 校验通过",
                            style = MaterialTheme.typography.bodySmall,
                            color = OrangeColors.InkPrimary,
                        )
                    }

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = "Step 2: 解锁 Stock 0x09 刷写开关",
                            style = MaterialTheme.typography.bodySmall,
                            color = if (bundleValid && step1Checked) OrangeColors.InkPrimary else OrangeColors.InkTertiary,
                        )
                        MinimalSwitch(
                            checked = step2Unlocked,
                            enabled = bundleValid && step1Checked,
                            onCheckedChange = { step2Unlocked = it },
                        )
                    }

                    DevActionPill(
                        label = when {
                            !bundleValid -> "请先准备合规 OTA 包"
                            !step1Checked || !step2Unlocked -> "请先完成二步安全解锁"
                            !isConnected -> "请先连接眼镜"
                            else -> "推送 AP-Only Trial OTA (0x09)"
                        },
                        enabled = isConnected && bundleValid && step1Checked && step2Unlocked && otaProgress == null,
                        accent = true,
                        onClick = { showStockOtaDialog = true },
                        modifier = Modifier.fillMaxWidth(),
                    )
                }

                Spacer(Modifier.height(16.dp))
                HairlineDivider()
                Spacer(Modifier.height(16.dp))

                // Stock OS Rollback
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        text = "恢复原厂系统",
                        style = MaterialTheme.typography.bodyLarge,
                        color = OrangeColors.InkPrimary,
                    )
                    Text(
                        text = "发送 0xF3 kind=6 End Trial 指令，安全回退至出厂 Strix OS 1.0.8.13",
                        style = MaterialTheme.typography.bodySmall,
                        color = OrangeColors.InkSecondary,
                    )
                    DevActionPill(
                        label = "恢复原厂 Strix OS (End Trial k=6)",
                        enabled = isConnected,
                        destructive = true,
                        onClick = { showRollbackDialog = true },
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
            }

            // 4. ArtSeek Root Engine & Ear-Touch Sensor / RSSI Calibration Surface
            SectionKicker(
                title = "ArtSeek 引擎与贴耳 RSSI 校准",
                actionLabel = "Ping / 重连",
                onAction = {
                    uiScope.launch(Dispatchers.IO) {
                        app.artSeekClient.connectAndPing()
                    }
                },
            )

            val (artBadge, artColor) = when (val st = artStatus) {
                is ArtSeekStatus.Ready -> "在线 ${st.latencyMs}ms" to OrangeColors.Emerald
                is ArtSeekStatus.Connecting -> "连接中" to OrangeColors.InkPrimary
                is ArtSeekStatus.NoRoot -> "无 Root" to OrangeColors.Crimson
                is ArtSeekStatus.MissingBinary -> "缺少组件" to OrangeColors.InkSecondary
                is ArtSeekStatus.Error -> "错误" to OrangeColors.Crimson
                ArtSeekStatus.Idle -> "未启动" to OrangeColors.InkTertiary
            }
            val artDetail = when (val st = artStatus) {
                is ArtSeekStatus.Ready -> "NDJSON 守护进程就绪 (${st.detail}) · 导航源：$navSource"
                is ArtSeekStatus.NoRoot -> "未获取 su 权限 (${st.reason})，已自动回退通知解析"
                is ArtSeekStatus.MissingBinary -> "未检测到 ${st.path}，使用演示流或通知回退"
                is ArtSeekStatus.Error -> st.message
                ArtSeekStatus.Connecting -> "正在通过 su 启动 artseek --idle-ms 0..."
                ArtSeekStatus.Idle -> "点击右上角 Ping 检测 Root / ArtSeek 守护进程"
            }

            SurfaceBlock(
                cornerRadius = 22.dp,
                contentPadding = PaddingValues(16.dp),
            ) {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text("ArtSeek Root 采集引擎", style = MaterialTheme.typography.bodyLarge, color = OrangeColors.InkPrimary)
                        Text(
                            text = artBadge,
                            style = MaterialTheme.typography.labelMedium.copy(fontFamily = FontFamily.Monospace),
                            color = artColor,
                        )
                    }
                    Text(artDetail, style = MaterialTheme.typography.bodySmall, color = OrangeColors.InkSecondary)
                }

                Spacer(Modifier.height(14.dp))
                HairlineDivider()
                Spacer(Modifier.height(14.dp))

                // Ear-Touch live sensor state & RSSI calibration
                var rssiThresh by remember(prefs.earTouchRssiThresholdDbm) {
                    mutableFloatStateOf(prefs.earTouchRssiThresholdDbm.coerceIn(-80, -35).toFloat())
                }
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text("贴耳 BLE RSSI 阈值校准", style = MaterialTheme.typography.bodyLarge, color = OrangeColors.InkPrimary)
                        Text(
                            text = "${rssiThresh.roundToInt()} dBm",
                            style = MaterialTheme.typography.labelMedium.copy(fontFamily = FontFamily.Monospace),
                            color = OrangeColors.Emerald,
                        )
                    }

                    Text(
                        text = "距离: ${if (earTelemetry.proximityNear) "贴近" else "远离"} · " +
                            "姿态: ${if (earTelemetry.postureUpright) "竖握" else "非贴耳"} · " +
                            "融合状态: ${earTelemetry.lastRejectReason}",
                        style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace, fontSize = 11.sp),
                        color = OrangeColors.InkSecondary,
                    )

                    DevRssiBar(
                        hasLiveRssi = hasLiveRssi,
                        currentRssiDbm = rssi,
                        thresholdDbm = rssiThresh.roundToInt(),
                    )

                    WaveguideSlider(
                        value = rssiThresh,
                        onValueChange = { rssiThresh = it },
                        onValueChangeFinished = {
                            app.settingsStore.setEarTouchRssiThreshold(rssiThresh.roundToInt())
                        },
                        valueRange = -80f..-35f,
                    )

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        DevActionPill(
                            label = "记录当前 RSSI 为阈值",
                            enabled = hasLiveRssi,
                            accent = true,
                            onClick = {
                                val calibrated = EarTouchFusionEngine.calibrateRssiThreshold(rssi)
                                rssiThresh = calibrated.toFloat()
                                app.settingsStore.setEarTouchRssiThreshold(calibrated)
                                app.appendLog("[Handoff] 实测校准贴耳阈值: 当前 ${rssi} dBm -> 阈值 ${calibrated} dBm")
                                Toast.makeText(
                                    context,
                                    "已记录贴耳阈值 ${calibrated} dBm（实测 ${rssi} dBm）",
                                    Toast.LENGTH_SHORT,
                                ).show()
                            },
                            modifier = Modifier.weight(1f),
                        )
                        DevActionPill(
                            label = "测试上下文流转",
                            enabled = true,
                            onClick = {
                                app.earTouchDetector.vibrateConfirmation()
                                uiScope.launch(Dispatchers.IO) {
                                    app.performContextualHandoff(autoSleep = false)
                                }
                            },
                            modifier = Modifier.weight(1f),
                        )
                    }
                }

                Spacer(Modifier.height(10.dp))
                HairlineDivider()

                SettingToggleRow(
                    title = "Root keyevent 223 自动息屏",
                    subtitle = "贴耳触发流转后立即通过 su input keyevent 223 熄灭手机屏幕",
                    checked = prefs.earTouchAutoSleepPhone,
                    onCheckedChange = { app.settingsStore.setEarTouchAutoSleep(it) },
                )

                HairlineDivider()

                // Fine-grained numeric Parallax % slider
                var parallax by remember(prefs.settingsSync.parallaxPct) {
                    mutableFloatStateOf(prefs.settingsSync.parallaxPct.toFloat())
                }
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(top = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text("Parallax 精细微调 (0x0F)", style = MaterialTheme.typography.bodyLarge, color = OrangeColors.InkPrimary)
                        Text(
                            text = "${parallax.roundToInt()}%",
                            style = MaterialTheme.typography.labelMedium.copy(fontFamily = FontFamily.Monospace),
                            color = OrangeColors.Emerald,
                        )
                    }
                    WaveguideSlider(
                        value = parallax,
                        onValueChange = { parallax = it },
                        onValueChangeFinished = {
                            val v = parallax.roundToInt().coerceIn(0, OrangeProtocol.MAX_PARALLAX_PCT)
                            app.pushSettingsNow { it.copy(parallaxPct = v) }
                        },
                        valueRange = 0f..OrangeProtocol.MAX_PARALLAX_PCT.toFloat(),
                    )
                }
            }

            // 5. Real-time Console Logs Surface
            SectionKicker(title = "实时诊断日志 (${logs.size}) · Tag: RayNeoOrangeOS")

            SurfaceBlock(
                cornerRadius = 22.dp,
                contentPadding = PaddingValues(14.dp),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(bottom = 8.dp),
                    horizontalArrangement = Arrangement.End,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    IconButton(
                        onClick = {
                            val text = logs.joinToString("\n")
                            val cm = context.getSystemService(ClipboardManager::class.java)
                            cm?.setPrimaryClip(ClipData.newPlainText("RayNeoOrangeLog", text))
                            Toast.makeText(context, "已复制 ${logs.size} 行日志", Toast.LENGTH_SHORT).show()
                        },
                        modifier = Modifier.size(34.dp),
                    ) {
                        Icon(Icons.Rounded.ContentCopy, contentDescription = "复制", tint = OrangeColors.IconMono, modifier = Modifier.size(17.dp))
                    }
                    IconButton(
                        onClick = onSaveLogToFile,
                        modifier = Modifier.size(34.dp),
                    ) {
                        Icon(Icons.Rounded.Save, contentDescription = "保存", tint = OrangeColors.IconMono, modifier = Modifier.size(17.dp))
                    }
                    IconButton(
                        onClick = { app.clearLogs() },
                        modifier = Modifier.size(34.dp),
                    ) {
                        Icon(Icons.Rounded.DeleteSweep, contentDescription = "清空", tint = OrangeColors.InkSecondary, modifier = Modifier.size(17.dp))
                    }
                }

                val recentText = remember(logs) { logs.takeLast(80).joinToString("\n") }
                MonospaceConsoleBlock(
                    text = recentText.ifBlank { "(暂无日志)" },
                    color = OrangeColors.InkSecondary,
                    maxHeightDp = 220,
                )
            }

            Spacer(Modifier.height(36.dp))
        }
    }
}

@Composable
private fun DevActionPill(
    label: String,
    enabled: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    accent: Boolean = false,
    destructive: Boolean = false,
) {
    val bg = when {
        !enabled -> OrangeColors.SurfaceConsole
        destructive -> OrangeColors.CrimsonSoft
        accent -> OrangeColors.EmeraldFill
        else -> OrangeColors.SurfaceRaised
    }
    val txt = when {
        !enabled -> OrangeColors.InkTertiary
        destructive -> OrangeColors.Crimson
        accent -> OrangeColors.EmeraldInk
        else -> OrangeColors.InkPrimary
    }

    Box(
        modifier = modifier
            .clip(RoundedCornerShape(13.dp))
            .background(bg)
            .clickable(enabled = enabled, onClick = onClick)
            .padding(horizontal = 12.dp, vertical = 11.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = label,
            style = MaterialTheme.typography.labelMedium,
            fontWeight = FontWeight.Medium,
            color = txt,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
private fun MonospaceConsoleBlock(
    text: String,
    color: Color,
    maxHeightDp: Int? = null,
) {
    val boxMod = Modifier
        .fillMaxWidth()
        .then(
            if (maxHeightDp != null) {
                Modifier
                    .heightIn(min = 60.dp, max = maxHeightDp.dp)
                    .verticalScroll(rememberScrollState())
            } else {
                Modifier
            },
        )
        .clip(RoundedCornerShape(12.dp))
        .background(OrangeColors.SurfaceConsole)
        .horizontalScroll(rememberScrollState())
        .padding(12.dp)

    Box(modifier = boxMod) {
        Text(
            text = text,
            style = MaterialTheme.typography.bodySmall.copy(
                fontFamily = FontFamily.Monospace,
                fontSize = 10.5.sp,
                lineHeight = 15.sp,
            ),
            color = color,
        )
    }
}

@Composable
private fun FlatTelemetryTable(
    boot: ParsedBootStatus?,
    telemetry: ParsedLiveTelemetry?,
) {
    val rows = listOf(
        Triple("固件版本", boot?.os?.ifBlank { "--" } ?: "待查询", boot?.bootMetaSummary ?: "点击 Boot 记录"),
        Triple("帧率 / GPU", telemetry?.fpsHeadline ?: "待查询", telemetry?.gpuTimingBreakdown ?: "点击主板遥测"),
        Triple("中文字库 TTF", telemetry?.fontStatusLabel ?: "待查询", telemetry?.let { "焦距 ${it.distance} · 运行 ${it.uptimeFormatted}" } ?: "NAND TTF"),
        Triple("姿态 / 光照", telemetry?.poseHeadline ?: "待查询", telemetry?.let { "${it.lux} lux · ${if (it.templeOpen) "镜腿展开" else "镜腿折叠"}" } ?: "IMU"),
        Triple("双镜电池 mV", telemetry?.batteryHeadline ?: "待查询", telemetry?.let { "${it.batteryMv} mV · ${it.powerStateLabel}" } ?: "母线电压"),
        Triple("MPU / FastOTA", boot?.guardBadgeText ?: "待查询", boot?.let { "模拟 ${it.analog.ifBlank { "--" }} · 原因 ${it.lastReason}" } ?: "守护状态"),
    )

    Column(modifier = Modifier.fillMaxWidth()) {
        rows.chunked(2).forEachIndexed { rowIdx, pair ->
            if (rowIdx > 0) HairlineDivider()
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(vertical = 10.dp),
                horizontalArrangement = Arrangement.spacedBy(16.dp),
            ) {
                pair.forEach { (label, value, detail) ->
                    Column(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(2.dp),
                    ) {
                        Text(label, style = MaterialTheme.typography.labelSmall, color = OrangeColors.InkTertiary)
                        Text(
                            text = value,
                            style = MaterialTheme.typography.labelMedium.copy(fontFamily = FontFamily.Monospace),
                            color = OrangeColors.InkPrimary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = detail,
                            style = MaterialTheme.typography.labelSmall.copy(fontSize = 10.sp),
                            color = OrangeColors.InkSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun DevRssiBar(
    hasLiveRssi: Boolean,
    currentRssiDbm: Int,
    thresholdDbm: Int,
) {
    val minDbm = -95f
    val maxDbm = -35f
    val liveFrac = if (hasLiveRssi) ((currentRssiDbm - minDbm) / (maxDbm - minDbm)).coerceIn(0.03f, 1f) else 0f
    val threshFrac = ((thresholdDbm - minDbm) / (maxDbm - minDbm)).coerceIn(0f, 1f)
    val meets = hasLiveRssi && currentRssiDbm >= thresholdDbm
    val barColor = when {
        !hasLiveRssi -> OrangeColors.InkTertiary
        meets -> OrangeColors.Emerald
        else -> OrangeColors.InkSecondary
    }

    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        BoxWithConstraints(
            modifier = Modifier
                .fillMaxWidth()
                .height(14.dp),
            contentAlignment = Alignment.CenterStart,
        ) {
            val trackW = maxWidth
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(6.dp)
                    .clip(RoundedCornerShape(3.dp))
                    .background(OrangeColors.SurfaceRaised),
            ) {
                if (hasLiveRssi) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth(liveFrac)
                            .fillMaxHeight()
                            .clip(RoundedCornerShape(3.dp))
                            .background(barColor),
                    )
                }
            }
            Box(
                modifier = Modifier
                    .offset(x = (trackW - 2.dp) * threshFrac)
                    .width(2.dp)
                    .height(14.dp)
                    .clip(RoundedCornerShape(1.dp))
                    .background(OrangeColors.InkPrimary),
            )
        }
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text("-95 dBm", style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace), color = OrangeColors.InkTertiary)
            Text(
                text = if (hasLiveRssi) "实测 $currentRssiDbm dBm · ${if (meets) "已触发" else "未触发"}" else "未连接",
                style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                color = barColor,
            )
            Text("-35 dBm", style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace), color = OrangeColors.InkTertiary)
        }
    }
}

@Composable
private fun DevWaveguidePreview(
    handoffState: HandoffLifecycleState,
    pausedByPhoneWake: Boolean,
    glassesStatus: OrangeProtocol.GlassesStatus,
    navDisplayMode: OrangeProtocol.NavDisplayMode,
    wakeAngleDeg: Int,
    navSummary: OrangeProtocol.NavSummary?,
    musicMeta: OrangeProtocol.MusicMeta?,
    musicLyric: String,
    activeBook: LegadoBook?,
    onToggleNavLite: () -> Unit,
    onMusicTogglePlay: () -> Unit,
    onMusicNext: () -> Unit,
    onPushReader: (LegadoBook) -> Unit,
    onResume: () -> Unit,
    onStop: () -> Unit,
) {
    val mode = when {
        pausedByPhoneWake -> DevMirrorMode.PAUSED
        handoffState.kind == ProjectionKind.NAV_LIVE ||
            handoffState.kind == ProjectionKind.NAV_DEMO ||
            (glassesStatus.handoffActive && glassesStatus.activeApp == OrangeProtocol.APP_ID_NAV) -> DevMirrorMode.NAV
        handoffState.kind == ProjectionKind.MUSIC_LIVE ||
            handoffState.kind == ProjectionKind.MUSIC_DEMO ||
            (glassesStatus.handoffActive && glassesStatus.activeApp == OrangeProtocol.APP_ID_MUSIC) -> DevMirrorMode.MUSIC
        handoffState.kind == ProjectionKind.READER ||
            (glassesStatus.handoffActive && glassesStatus.activeApp == OrangeProtocol.APP_ID_READER) -> DevMirrorMode.READER
        else -> DevMirrorMode.IDLE
    }

    var clockText by remember { mutableStateOf(SimpleDateFormat("HH:mm", Locale.US).format(Date())) }
    LaunchedEffect(Unit) {
        while (true) {
            clockText = SimpleDateFormat("HH:mm", Locale.US).format(Date())
            delay(15_000)
        }
    }

    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Surface(
            modifier = Modifier
                .fillMaxWidth()
                .then(if (mode == DevMirrorMode.IDLE) Modifier.heightIn(min = 88.dp) else Modifier.aspectRatio(21f / 9f)),
            shape = RoundedCornerShape(20.dp),
            color = OrangeColors.EmeraldSoft,
            border = BorderStroke(0.5.dp, OrangeColors.EmeraldFill),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(horizontal = 16.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.SpaceBetween,
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text(
                        text = "WAVEGUIDE 21:9 · ${mode.name}",
                        style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace, fontSize = 10.sp),
                        color = OrangeColors.Emerald.copy(alpha = 0.65f),
                    )
                    Text(
                        text = clockText,
                        style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace, fontSize = 10.sp),
                        color = OrangeColors.Emerald.copy(alpha = 0.65f),
                    )
                }

                when (mode) {
                    DevMirrorMode.PAUSED -> {
                        Text("已因手机亮屏暂停 (PAUSE_BY_PHONE_WAKE)", style = MaterialTheme.typography.bodyMedium, color = OrangeColors.Emerald)
                    }
                    DevMirrorMode.NAV -> {
                        val s = navSummary
                        Text(
                            text = "${s?.distToTurnM ?: 185}m · ${s?.roadName?.ifBlank { "复兴中路" } ?: "复兴中路"} (${if (navDisplayMode == OrangeProtocol.NavDisplayMode.LITE) "LITE" else "3D"})",
                            style = MaterialTheme.typography.titleSmall,
                            color = OrangeColors.Emerald,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    DevMirrorMode.MUSIC -> {
                        Text(
                            text = "${musicMeta?.title ?: "晴天"} — ${musicLyric.ifBlank { "逐字歌词流" }}",
                            style = MaterialTheme.typography.titleSmall,
                            color = OrangeColors.Emerald,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    DevMirrorMode.READER -> {
                        val pct = activeBook?.let { b ->
                            if (b.totalChapterNum > 0) ((b.durChapterIndex + 1) * 100 / b.totalChapterNum).coerceIn(0, 100) else 0
                        } ?: 0
                        Text(
                            text = "${activeBook?.name ?: "Legado 阅读"} ($pct%)",
                            style = MaterialTheme.typography.titleSmall,
                            color = OrangeColors.Emerald,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    DevMirrorMode.IDLE -> {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.Bottom,
                        ) {
                            Text(
                                text = "抬头 ${wakeAngleDeg}° 唤醒 · 待机",
                                style = MaterialTheme.typography.bodySmall,
                                color = OrangeColors.Emerald.copy(alpha = 0.72f),
                            )
                            Text(
                                text = "L ${glassesStatus.batLeft}% · R ${glassesStatus.batRight}%",
                                style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                                color = OrangeColors.Emerald,
                            )
                        }
                    }
                }
            }
        }

        when (mode) {
            DevMirrorMode.NAV -> {
                Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    TonalChip(
                        label = if (navDisplayMode == OrangeProtocol.NavDisplayMode.LITE) "切换 3D" else "切换极简",
                        active = true,
                        onClick = onToggleNavLite,
                        modifier = Modifier.weight(1f),
                    )
                    TonalChip(label = "结束流转", destructive = true, onClick = onStop, modifier = Modifier.weight(1f))
                }
            }
            DevMirrorMode.MUSIC -> {
                Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    TonalChip(label = if (musicMeta?.playing != false) "暂停" else "播放", active = true, onClick = onMusicTogglePlay, modifier = Modifier.weight(1f))
                    TonalChip(label = "下一首", onClick = onMusicNext, modifier = Modifier.weight(1f))
                    TonalChip(label = "结束", destructive = true, onClick = onStop, modifier = Modifier.weight(0.8f))
                }
            }
            DevMirrorMode.READER -> {
                Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    if (activeBook != null) {
                        TonalChip(label = "同步当前页", active = true, onClick = { onPushReader(activeBook) }, modifier = Modifier.weight(1f))
                    }
                    TonalChip(label = "结束流转", destructive = true, onClick = onStop, modifier = Modifier.weight(1f))
                }
            }
            DevMirrorMode.PAUSED -> {
                Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    TonalChip(label = "恢复流转", active = true, onClick = onResume, modifier = Modifier.weight(1f))
                    TonalChip(label = "彻底结束", destructive = true, onClick = onStop, modifier = Modifier.weight(1f))
                }
            }
            DevMirrorMode.IDLE -> Unit
        }
    }
}
