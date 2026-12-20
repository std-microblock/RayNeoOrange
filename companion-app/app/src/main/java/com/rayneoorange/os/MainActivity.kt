package com.rayneoorange.os

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.view.WindowManager
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.ContextCompat
import androidx.lifecycle.lifecycleScope
import com.rayneoorange.os.ble.GlassesBleClient
import com.rayneoorange.os.ble.OrangeCompanionService
import com.rayneoorange.os.ble.SafeOtaValidator
import com.rayneoorange.os.ui.OrangeAppRoot
import com.rayneoorange.os.ui.theme.OrangeTheme
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

class MainActivity : ComponentActivity() {

    private lateinit var app: OrangeApplication

    private var hasBlePermsState by mutableStateOf(false)
    private var fastOtaFileState by mutableStateOf<File?>(null)
    private var stockOtaFolderState by mutableStateOf<File?>(null)

    private val blePermissions: Array<String>
        get() = buildList {
            add(Manifest.permission.BLUETOOTH_SCAN)
            add(Manifest.permission.BLUETOOTH_CONNECT)
            add(Manifest.permission.ACCESS_FINE_LOCATION)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                add(Manifest.permission.POST_NOTIFICATIONS)
            }
        }.toTypedArray()

    private val permissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions(),
    ) { results ->
        val summary = results.entries.joinToString { "${it.key.substringAfterLast('.')}=${it.value}" }
        app.appendLog("Permissions result: $summary")
        refreshPermissions()
        if (hasAnyBleFgsPermission()) {
            OrangeCompanionService.refreshForegroundType(this)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        app = application as OrangeApplication
        refreshPermissions()
        OrangeCompanionService.start(this)
        inspectOtaFolders(autoLog = false)

        setContent {
            OrangeTheme {
                OrangeAppRoot(
                    app = app,
                    hasBlePermissions = hasBlePermsState,
                    fastOtaFile = fastOtaFileState,
                    stockOtaFolder = stockOtaFolderState,
                    onRequestPermissions = { permissionLauncher.launch(blePermissions) },
                    onInspectOtaFolders = { inspectOtaFolders(autoLog = true) },
                    onRunFastOta = { launchFastRustOtaUi() },
                    onRunPreflight = { runReadOnlyPreflightAction() },
                    onRunStockSafeOta = {
                        val folder = stockOtaFolderState
                        if (folder != null) launchSafeOtaPush(folder, automated = true)
                    },
                    onQueryBootRecord = {
                        runDiagAction("Boot Record (0xF3 k=3)") { app.queryBootRecordAndUpdate() }
                    },
                    onQueryTelemetry = {
                        runDiagAction("Board Telemetry (0xF3 k=5)") { app.queryBoardTelemetryAndUpdate() }
                    },
                    onFetchRamLog = {
                        runDiagAction("RAM Log (0xF3 k=4)") {
                            val text = app.bleClient.fetchRamLog()
                            app.setLastRamLog(text)
                            "已拉取 RAM Log (${text.length} chars)"
                        }
                    },
                    onRequestEndTrial = {
                        runDiagAction("End Trial (0xF3 k=6)") { app.bleClient.requestEndTrial() }
                    },
                    onSaveLogToFile = { saveLogToFile() },
                )
            }
        }

        handleAutomationIntent(intent)
    }

    override fun onResume() {
        super.onResume()
        refreshPermissions()
        if (hasAnyBleFgsPermission()) {
            OrangeCompanionService.refreshForegroundType(this)
        }
    }

    private fun hasAnyBleFgsPermission(): Boolean =
        ContextCompat.checkSelfPermission(this, Manifest.permission.BLUETOOTH_CONNECT) == PackageManager.PERMISSION_GRANTED ||
            ContextCompat.checkSelfPermission(this, Manifest.permission.BLUETOOTH_SCAN) == PackageManager.PERMISSION_GRANTED

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleAutomationIntent(intent)
    }

    private fun refreshPermissions() {
        val core = listOf(
            Manifest.permission.BLUETOOTH_SCAN,
            Manifest.permission.BLUETOOTH_CONNECT,
            Manifest.permission.ACCESS_FINE_LOCATION,
        )
        hasBlePermsState = core.all {
            ContextCompat.checkSelfPermission(this, it) == PackageManager.PERMISSION_GRANTED
        }
    }

    private fun candidateOtaFolders(): List<File> {
        val downloadDir = File(
            Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS),
            "RayNeoOrange",
        )
        val appExternalOtaDir = File(getExternalFilesDir(null), "ota").apply { mkdirs() }
        return listOf(downloadDir, appExternalOtaDir)
    }

    private fun inspectOtaFolders(autoLog: Boolean) {
        val candidates = candidateOtaFolders()
        lifecycleScope.launch {
            val (fastFile, chosenFolder, report) = withContext(Dispatchers.IO) {
                val foundFast = candidates
                    .map { File(it, SafeOtaValidator.FAST_PAYLOAD_FILENAME) }
                    .firstOrNull { it.exists() && it.canRead() }
                val foundStock = candidates.firstOrNull { dir ->
                    File(dir, SafeOtaValidator.MANIFEST_FILENAME).let { it.exists() && it.canRead() }
                } ?: candidates.last()
                Triple(foundFast, foundStock, SafeOtaValidator.validateFolder(foundStock))
            }
            fastOtaFileState = fastFile
            stockOtaFolderState = chosenFolder
            app.setLastOtaValidation(report)
            if (autoLog) {
                app.appendLog("OTA Folder Check (${chosenFolder.absolutePath}):\n${report.formatMultiline()}")
                if (fastFile != null) {
                    app.appendLog("Found Fast Rust OTA payload: ${fastFile.absolutePath} (${fastFile.length()} B)")
                }
            }
        }
    }

    private fun launchFastRustOtaUi() {
        val file = fastOtaFileState ?: return
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        lifecycleScope.launch {
            try {
                val result = app.bleClient.pushFastRustOta(file) { p ->
                    app.setOtaProgress(p)
                }
                app.appendLog("FAST_OTA_RESULT: SUCCESS | $result")
                Toast.makeText(this@MainActivity, "Fast OTA 完成，眼镜重启中", Toast.LENGTH_LONG).show()
            } catch (e: Exception) {
                app.appendLog("[ERR] Fast OTA failed: ${e.message}")
                app.appendLog("FAST_OTA_RESULT: FAIL | ${e.message}")
                Toast.makeText(this@MainActivity, "Fast OTA 失败: ${e.message}", Toast.LENGTH_LONG).show()
            } finally {
                app.setOtaProgress(null)
                window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            }
        }
    }

    private fun launchSafeOtaPush(folder: File, automated: Boolean) {
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        lifecycleScope.launch {
            try {
                val result = app.bleClient.pushApOnlyTrialOta(folder, safetyUnlocked = automated) { p ->
                    app.setOtaProgress(p)
                }
                app.appendLog("OTA_RESULT: SUCCESS | $result")
                Toast.makeText(this@MainActivity, "AP-Only OTA 传输完成", Toast.LENGTH_LONG).show()
            } catch (e: Exception) {
                app.appendLog("[ERR] Safe OTA aborted: ${e.message}")
                app.appendLog("OTA_RESULT: FAIL | ${e.message}")
                Toast.makeText(this@MainActivity, "OTA 中止: ${e.message}", Toast.LENGTH_LONG).show()
            } finally {
                app.setOtaProgress(null)
                window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            }
        }
    }

    private suspend fun executeReadOnlyPreflight(): String {
        val drySize = app.lastOtaValidation.value?.bundle?.apBytes?.size ?: 102_400
        app.setLastPreflightSummary("正在运行只读 Preflight 检查...")
        val res = app.bleClient.runReadOnlyPreflight(dryCheckSizeBytes = drySize)
        val authLine = when (val a = res.authResult) {
            is GlassesBleClient.GuestAuthResult.Authenticated ->
                "Auth: GUEST OK (${a.glassesMac}, rebind=${a.isRebind})"
            is GlassesBleClient.GuestAuthResult.AccountBound ->
                "Auth: ACCOUNT-BOUND (${a.glassesMac}) — ${a.detail}"
        }
        val summary = buildString {
            appendLine(authLine)
            if (res.osVersion != null || res.batteryLevel != null) {
                appendLine("OS Version : ${res.osVersion ?: "N/A"}")
                appendLine("Battery    : ${res.batteryLevel?.let { "$it%" } ?: "N/A"}")
                appendLine("Storage OK : ${res.storageOk ?: "N/A"} (checked ${drySize}B)")
                append("Idle OK    : ${res.idleOk ?: "N/A"}")
            }
        }.trimEnd()
        app.setLastPreflightSummary(summary)
        return summary
    }

    private fun runReadOnlyPreflightAction() {
        if (!app.bleClient.isConnected()) {
            app.appendLog("[WARN] Connect to a RayNeo device first before running preflight")
            return
        }
        lifecycleScope.launch {
            try {
                executeReadOnlyPreflight()
            } catch (e: Exception) {
                val err = "Preflight failed: ${e.message}"
                app.appendLog("[ERR] $err")
                app.setLastPreflightSummary(err)
            }
        }
    }

    private fun runDiagAction(label: String, block: suspend () -> String) {
        if (!app.bleClient.isConnected()) {
            app.appendLog("[WARN] Connect to glasses first before running $label")
            return
        }
        lifecycleScope.launch {
            try {
                val out = block()
                app.setLastDiagOutput("$label:\n$out")
            } catch (e: Exception) {
                val msg = "[ERR] $label failed: ${e.message}"
                app.appendLog(msg)
                app.setLastDiagOutput(msg)
            }
        }
    }

    private fun saveLogToFile() {
        val text = app.logs.value.joinToString("\n")
        val logsDir = File(getExternalFilesDir(null), "logs").apply { mkdirs() }
        val stamp = SimpleDateFormat("yyyyMMdd-HHmmss", Locale.US).format(Date())
        val outFile = File(logsDir, "rayneoorange-os-$stamp.log")
        runCatching {
            outFile.writeText(text + "\n", Charsets.UTF_8)
        }.onSuccess {
            app.appendLog("Saved log to ${outFile.absolutePath}")
            Toast.makeText(this, "已保存: ${outFile.name}", Toast.LENGTH_SHORT).show()
        }.onFailure { e ->
            app.appendLog("[ERR] Failed to save log: ${e.message}")
        }
    }

    /**
     * Full ADB automation compatibility on `com.rayneoorange.os/.MainActivity`:
     * `adb shell am start -n com.rayneoorange.os/.MainActivity --es action <cmd> [--es target <MAC/NAME>] [--es file <path>]`
     * Supported: `fast_ota`, `flash_ota`, `watch_orange`, `diag_boot`, `diag_log`, `diag_telemetry`,
     * `end_trial`, `probe`, `scan`, `verify_ota`, `demo_nav`, `demo_music`, `stop_proj`.
     */
    private fun handleAutomationIntent(intent: Intent?) {
        val action = intent?.getStringExtra("action")?.trim()?.lowercase(Locale.US) ?: return
        val target = intent.getStringExtra("target")?.trim()?.takeIf { it.isNotBlank() }
        app.appendLog("ADB Intent received: action='$action' target='${target ?: "*"}'")

        when (action) {
            "verify_ota" -> {
                inspectOtaFolders(autoLog = true)
                return
            }
            "demo_nav" -> {
                app.navCollector.startDemoStream()
                return
            }
            "demo_music" -> {
                app.musicCollector.startDemoStream()
                return
            }
            "stop_proj" -> {
                app.stopAllProjections(sendStopHandoff = true)
                return
            }
        }

        if (!hasBlePermsState) {
            app.appendLog("[WARN] Cannot run intent '$action' until BLE permissions are granted")
            when (action) {
                "fast_ota" -> app.appendLog("FAST_OTA_RESULT: FAIL | Missing BLE permissions")
                "flash_ota" -> app.appendLog("OTA_RESULT: FAIL | Missing BLE permissions")
                "watch_orange" -> app.appendLog("WATCH_ORANGE_RESULT: FAIL | Missing BLE permissions")
                "probe" -> app.appendLog("PROBE_RESULT: FAIL | Missing BLE permissions")
            }
            permissionLauncher.launch(blePermissions)
            return
        }

        when (action) {
            "scan" -> app.bleClient.startScan(includeAll = false)
            "probe", "diag_boot", "diag_log", "diag_telemetry", "end_trial", "watch_orange", "flash_ota", "fast_ota" -> {
                lifecycleScope.launch {
                    if (action == "fast_ota") {
                        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                    }
                    try {
                        if (action == "fast_ota") {
                            val explicitPath = intent.getStringExtra("file")?.trim()
                            val payloadFile = withContext(Dispatchers.IO) {
                                val candidate = if (!explicitPath.isNullOrBlank()) {
                                    File(explicitPath)
                                } else {
                                    candidateOtaFolders()
                                        .map { File(it, SafeOtaValidator.FAST_PAYLOAD_FILENAME) }
                                        .firstOrNull { it.exists() && it.canRead() }
                                        ?: File(candidateOtaFolders().last(), SafeOtaValidator.FAST_PAYLOAD_FILENAME)
                                }
                                SafeOtaValidator.validateFastRustPayload(candidate)
                                candidate
                            }
                            if (app.bleClient.isConnected()) {
                                app.bleClient.disconnect()
                            }
                            val filter = target ?: "RayNeoOrange"
                            app.appendLog("Fast OTA: scanning for '$filter'...")
                            val foundDev = app.bleClient.scanAndFindTarget(targetFilter = filter, timeoutMs = 15_000)
                                ?: throw IllegalStateException("No matching '$filter' BLE device found within 15s")
                            app.appendLog("Fast OTA: connecting to ${foundDev.name} (${foundDev.address})...")
                            app.bleClient.connect(foundDev.device)
                            val result = app.bleClient.pushFastRustOta(payloadFile) { p ->
                                app.setOtaProgress(p)
                            }
                            app.setOtaProgress(null)
                            app.appendLog("FAST_OTA_RESULT: SUCCESS | $result")
                            return@launch
                        }

                        if (action == "flash_ota") {
                            val candidates = candidateOtaFolders()
                            val (chosenFolder, report) = withContext(Dispatchers.IO) {
                                val found = candidates.firstOrNull { dir ->
                                    File(dir, SafeOtaValidator.MANIFEST_FILENAME).let { it.exists() && it.canRead() }
                                } ?: candidates.last()
                                found to SafeOtaValidator.validateFolder(found)
                            }
                            stockOtaFolderState = chosenFolder
                            app.setLastOtaValidation(report)
                            app.appendLog("OTA Folder Check (${chosenFolder.absolutePath}):\n${report.formatMultiline()}")
                            if (!report.valid) {
                                app.appendLog("OTA_RESULT: FAIL | ${report.failureSummary()}")
                                return@launch
                            }
                            if (!app.bleClient.isConnected()) {
                                app.appendLog("Auto-scanning for target='${target ?: "RayNeo/Orange/0xB81D"}'...")
                                val foundDev = app.bleClient.scanAndFindTarget(targetFilter = target, timeoutMs = 15_000)
                                    ?: throw IllegalStateException("No matching RayNeo/Orange BLE device found within 15s")
                                app.appendLog("Auto-connecting to ${foundDev.name} (${foundDev.address})...")
                                app.bleClient.connect(foundDev.device)
                            }
                            launchSafeOtaPush(chosenFolder, automated = true)
                            return@launch
                        }

                        if (!app.bleClient.isConnected() || action == "watch_orange") {
                            if (action == "watch_orange" && app.bleClient.isConnected()) {
                                app.bleClient.disconnect()
                            }
                            val filter = if (action == "watch_orange") (target ?: "RayNeoOrange") else target
                            val timeout = if (action == "watch_orange") 90_000L else 15_000L
                            app.appendLog("Auto-scanning for target='${filter ?: "RayNeo/Orange/0xB81D"}' (timeout=${timeout / 1000}s)...")
                            val found = app.bleClient.scanAndFindTarget(targetFilter = filter, timeoutMs = timeout)
                                ?: throw IllegalStateException("No matching BLE device '${filter ?: "*"}' found within ${timeout / 1000}s")
                            app.appendLog("Auto-connecting to ${found.name} (${found.address})...")
                            app.bleClient.connect(found.device)
                        }
                        when (action) {
                            "probe" -> {
                                val summary = executeReadOnlyPreflight()
                                app.appendLog("PROBE_RESULT: SUCCESS | ${summary.replace('\n', ' ')}")
                            }
                            "diag_boot" -> app.setLastDiagOutput(app.queryBootRecordAndUpdate())
                            "diag_log" -> app.setLastRamLog(app.bleClient.fetchRamLog())
                            "diag_telemetry" -> app.setLastDiagOutput(app.queryBoardTelemetryAndUpdate())
                            "end_trial" -> app.setLastDiagOutput(app.bleClient.requestEndTrial())
                            "watch_orange" -> {
                                app.bleClient.ensureGuestRegistered()
                                app.setLastDiagOutput(app.queryBootRecordAndUpdate())
                                app.queryBoardTelemetryAndUpdate()
                                app.setLastRamLog(app.bleClient.fetchRamLog())
                                app.appendLog("WATCH_ORANGE_RESULT: SUCCESS")
                            }
                        }
                    } catch (e: Exception) {
                        app.setOtaProgress(null)
                        app.appendLog("[ERR] Intent '$action' failed: ${e.message}")
                        when (action) {
                            "flash_ota" -> app.appendLog("OTA_RESULT: FAIL | ${e.message}")
                            "fast_ota" -> app.appendLog("FAST_OTA_RESULT: FAIL | ${e.message}")
                            "watch_orange" -> app.appendLog("WATCH_ORANGE_RESULT: FAIL | ${e.message}")
                            "probe" -> app.appendLog("PROBE_RESULT: FAIL | ${e.message}")
                        }
                    } finally {
                        if (action == "fast_ota") {
                            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                        }
                    }
                }
            }
            else -> app.appendLog("[WARN] Unknown intent action: '$action'")
        }
    }
}
