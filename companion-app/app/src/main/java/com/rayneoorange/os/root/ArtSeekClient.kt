package com.rayneoorange.os.root

import android.content.Context
import android.util.Log
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedReader
import java.io.BufferedWriter
import java.io.File
import java.io.InputStreamReader
import java.io.OutputStreamWriter
import java.util.concurrent.TimeUnit

sealed class ArtSeekStatus {
    data object Idle : ArtSeekStatus()
    data object Connecting : ArtSeekStatus()
    data class Ready(val detail: String, val latencyMs: Long) : ArtSeekStatus()
    data class NoRoot(val reason: String) : ArtSeekStatus()
    data class MissingBinary(val path: String) : ArtSeekStatus()
    data class Error(val message: String) : ArtSeekStatus()
}

/**
 * Snapshot of the top Activity & Window state for a package parsed from an `artseek` `roots` response.
 */
data class ArtSeekTopActivity(
    val packageName: String,
    val className: String,
    val resumed: Boolean,
    val hasWindowFocus: Boolean,
    val windowVisibility: Int,
)

/**
 * Protocol-level failure returned by `artseek` (`{"ok":false,"error":{"code":...,"message":...}}`).
 * Extends [IllegalStateException] so callers inspecting `Result.failure` always see an
 * `IllegalStateException` while the transport layer knows the daemon pipe is still healthy.
 */
class ArtSeekProtocolException(
    val code: String,
    val errorMessage: String,
    detail: String,
) : IllegalStateException(detail)

/**
 * Pure request builders and response envelope parsers matching the live-verified
 * `artseek v0.1.2` NDJSON wire protocol (all op parameters nested inside `"params"`).
 */
object ArtSeekWire {
    private val ANSI_ESCAPE_REGEX = Regex("""\u001B\[[0-9;?]*[ -/]*[@-~]""")

    fun buildPingRequest(): JSONObject =
        JSONObject().put("op", "ping")

    fun buildRootsRequest(pkg: String): JSONObject =
        JSONObject()
            .put("op", "roots")
            .put("pkg", pkg)

    fun buildTreeRequest(pkg: String, maxDepth: Int = 16): JSONObject =
        JSONObject()
            .put("op", "tree")
            .put("pkg", pkg)
            .put("params", JSONObject().put("maxDepth", maxDepth))

    fun buildInstancesRequest(pkg: String, typePattern: String, limit: Int = 32): JSONObject =
        JSONObject()
            .put("op", "instances")
            .put("pkg", pkg)
            .put(
                "params",
                JSONObject()
                    .put("type", typePattern)
                    .put("limit", limit),
            )

    fun buildDumpObjRequest(pkg: String, addr: String, depth: Int = 2): JSONObject =
        JSONObject()
            .put("op", "dumpobj")
            .put("pkg", pkg)
            .put(
                "params",
                JSONObject()
                    .put("addr", addr)
                    .put("depth", depth),
            )

    fun buildDumpObjRequest(pkg: String, addr: Long, depth: Int = 2): JSONObject =
        JSONObject()
            .put("op", "dumpobj")
            .put("pkg", pkg)
            .put(
                "params",
                JSONObject()
                    .put("addr", addr)
                    .put("depth", depth),
            )

    fun buildStrSearchRequest(pkg: String, needle: String, limit: Int = 16): JSONObject =
        JSONObject()
            .put("op", "strsearch")
            .put("pkg", pkg)
            .put(
                "params",
                JSONObject()
                    .put("needle", needle)
                    .put("limit", limit),
            )

    fun buildQueryRequest(pkg: String, specJson: JSONObject): JSONObject =
        JSONObject()
            .put("op", "query")
            .put("pkg", pkg)
            .put("params", JSONObject(specJson.toString()))

    /**
     * Builds a verified `artseek 0.1.2` `QuerySpec` for scanning instances by type pattern
     * (`root.kind = "scan"`) and dumping each hit to [dumpDepth].
     */
    fun buildScanDumpQuerySpec(
        typePattern: String,
        limit: Int = 8,
        dumpDepth: Int = 2,
        collection: Boolean = true,
    ): JSONObject = JSONObject()
        .put(
            "root",
            JSONObject()
                .put("kind", "scan")
                .put("type", typePattern)
                .put("limit", limit),
        )
        .put(
            "steps",
            JSONArray().put(
                JSONObject()
                    .put("op", "dump")
                    .put("depth", dumpDepth),
            ),
        )
        .put("collection", collection)

    /**
     * Builds a verified `artseek 0.1.2` `QuerySpec` scanning instances of [typePattern] and
     * reading a single field [fieldName] (e.g. `"mText"` on AJX3 `Label`).
     */
    fun buildFieldQuerySpec(
        typePattern: String,
        fieldName: String,
        limit: Int = 32,
        collection: Boolean = true,
    ): JSONObject = JSONObject()
        .put(
            "root",
            JSONObject()
                .put("kind", "scan")
                .put("type", typePattern)
                .put("limit", limit),
        )
        .put(
            "steps",
            JSONArray().put(
                JSONObject()
                    .put("op", "field")
                    .put("name", fieldName),
            ),
        )
        .put("collection", collection)

    /**
     * Builds a verified `artseek 0.1.2` `QuerySpec` scanning instances of [typePattern],
     * stepping into [fieldName], and dumping the target object graph to [dumpDepth].
     */
    fun buildFieldDumpQuerySpec(
        typePattern: String,
        fieldName: String,
        limit: Int = 8,
        dumpDepth: Int = 4,
        collection: Boolean = true,
    ): JSONObject = JSONObject()
        .put(
            "root",
            JSONObject()
                .put("kind", "scan")
                .put("type", typePattern)
                .put("limit", limit),
        )
        .put(
            "steps",
            JSONArray()
                .put(
                    JSONObject()
                        .put("op", "field")
                        .put("name", fieldName),
                )
                .put(
                    JSONObject()
                        .put("op", "dump")
                        .put("depth", dumpDepth),
                ),
        )
        .put("collection", collection)

    /**
     * Removes ANSI escape sequences, trailing CR/NUL bytes, and any shell prompt prefix
     * preceding a JSON object line (common under KernelSU / Magisk / BusyBox `su` wrappers).
     */
    fun sanitizeLine(rawLine: String): String {
        val noAnsi = ANSI_ESCAPE_REGEX.replace(rawLine, "")
            .replace("\r", "")
            .replace("\u0000", "")
            .trim()
        if (noAnsi.startsWith("{")) return noAnsi
        val braceIdx = noAnsi.indexOf("{\"ok\"")
        if (braceIdx > 0) return noAnsi.substring(braceIdx).trim()
        val fallbackBrace = noAnsi.indexOf('{')
        return if (fallbackBrace > 0 && noAnsi.endsWith("}")) {
            noAnsi.substring(fallbackBrace).trim()
        } else {
            noAnsi
        }
    }

    /**
     * Parses a raw NDJSON response line from `artseek 0.1.2`:
     * `{"ok":true|false,"meta":{...},"data":...,"error":null|{"code":"...","message":"..."}}`.
     */
    fun parseResponseLine(rawLine: String): Result<JSONObject> {
        val clean = sanitizeLine(rawLine)
        return runCatching {
            JSONObject(clean)
        }.fold(
            onSuccess = { parseResponseEnvelope(it) },
            onFailure = { err -> Result.failure(IllegalStateException("Invalid ArtSeek JSON: ${err.message}", err)) },
        )
    }

    /**
     * Validates an already-parsed `artseek 0.1.2` response envelope.
     * Returns `Result.failure(ArtSeekProtocolException)` (an [IllegalStateException]) when `ok != true`.
     */
    fun parseResponseEnvelope(response: JSONObject): Result<JSONObject> {
        if (response.optBoolean("ok", false)) {
            return Result.success(response)
        }
        val errObj = response.optJSONObject("error")
        val code = errObj?.optString("code", "")?.trim().orEmpty()
        val message = errObj?.optString("message", "")?.trim().orEmpty()
        val errMsg = when {
            code.isNotEmpty() && message.isNotEmpty() -> "$code: $message"
            message.isNotEmpty() -> message
            code.isNotEmpty() -> code
            else -> "ArtSeek error (ok=false)"
        }
        return Result.failure(ArtSeekProtocolException(code = code, errorMessage = message, detail = errMsg))
    }

    /**
     * Extracts version label (e.g. `"v0.1.2"`) from a `ping` response envelope (`data.version`).
     */
    fun parsePingVersionLabel(response: JSONObject): String {
        val data = response.optJSONObject("data")
        val ver = data?.optString("version", "")?.trim()?.takeIf { it.isNotBlank() }
        return when {
            ver == null -> "online"
            ver.startsWith("v", ignoreCase = true) -> ver
            else -> "v$ver"
        }
    }

    fun parsePingLayoutLoaded(response: JSONObject): Boolean =
        response.optJSONObject("data")?.optBoolean("layoutLoaded", false) ?: false

    /**
     * Extracts the most relevant active/top Activity from a live-verified `artseek 0.1.2`
     * `roots` response (`data.activities[]` + `data.viewRoots[]`).
     */
    fun parseTopActivity(packageName: String, rootsResponse: JSONObject): ArtSeekTopActivity? {
        if (rootsResponse.has("ok") && !rootsResponse.optBoolean("ok", false)) return null
        val data = rootsResponse.optJSONObject("data") ?: return null
        val activities = data.optJSONArray("activities")
        val viewRoots = data.optJSONArray("viewRoots")

        val focusByClass = HashMap<String, Pair<Boolean, Int>>()
        var focusedViewRootClass: String? = null
        var focusedViewRootVis = 0
        if (viewRoots != null) {
            for (i in 0 until viewRoots.length()) {
                val vr = viewRoots.optJSONObject(i) ?: continue
                val cls = vr.optString("activityClass", "").trim()
                val hasFocus = vr.optBoolean("hasWindowFocus", false)
                val winVis = vr.optInt("windowVisibility", 8)
                if (cls.isNotEmpty()) {
                    val prev = focusByClass[cls]
                    if (prev == null || hasFocus || (winVis == 0 && prev.second != 0)) {
                        focusByClass[cls] = hasFocus to winVis
                    }
                }
                if (hasFocus && cls.isNotEmpty()) {
                    focusedViewRootClass = cls
                    focusedViewRootVis = winVis
                }
            }
        }

        var resumedAct: ArtSeekTopActivity? = null
        var firstAliveAct: ArtSeekTopActivity? = null
        if (activities != null) {
            for (i in 0 until activities.length()) {
                val act = activities.optJSONObject(i) ?: continue
                val cls = act.optString("className", "").trim()
                if (cls.isEmpty()) continue
                val destroyed = act.optBoolean("destroyed", false)
                if (destroyed) continue
                val resumed = act.optBoolean("resumed", false)
                val (hasFocus, winVis) = focusByClass[cls] ?: (false to 8)
                val info = ArtSeekTopActivity(
                    packageName = packageName,
                    className = cls,
                    resumed = resumed,
                    hasWindowFocus = hasFocus,
                    windowVisibility = winVis,
                )
                if (resumed) {
                    resumedAct = info
                    if (hasFocus) return info
                }
                if (firstAliveAct == null) {
                    firstAliveAct = info
                }
            }
        }

        if (resumedAct != null) return resumedAct
        if (!focusedViewRootClass.isNullOrBlank()) {
            return ArtSeekTopActivity(
                packageName = packageName,
                className = focusedViewRootClass,
                resumed = false,
                hasWindowFocus = true,
                windowVisibility = focusedViewRootVis,
            )
        }
        return firstAliveAct
    }

    /**
     * Parses `instances` response (`data.items[]`) into `(addr, className)` pairs.
     */
    fun parseInstanceEntries(instancesResponse: JSONObject): List<Pair<String, String>> {
        if (instancesResponse.has("ok") && !instancesResponse.optBoolean("ok", false)) return emptyList()
        val items = instancesResponse.optJSONObject("data")?.optJSONArray("items") ?: return emptyList()
        val out = ArrayList<Pair<String, String>>(items.length())
        for (i in 0 until items.length()) {
            val item = items.optJSONObject(i) ?: continue
            val addr = item.optString("addr", "").trim()
            val cls = item.optString("className", "").trim()
            if (addr.isNotEmpty()) {
                out += addr to cls
            }
        }
        return out
    }
}

/**
 * Native Root NDJSON IPC client wrapping the bundled `libartseek_exec.so` binary (under
 * `nativeLibraryDir`, with fallback to `/data/local/tmp/.artseek/artseek`) via `su`.
 * Maintains a persistent child process (`--idle-ms 0`) with auto-connect, throttled retry,
 * KernelSU output sanitization, and single-flight synchronized JSON line framing conforming
 * to live-verified `artseek v0.1.2`.
 */
class ArtSeekClient(
    private val bundledBinaryPath: String? = null,
    private val defaultCacheDir: String = CACHE_DIR,
    private val onLog: (String) -> Unit = { Log.i(TAG, it) },
) {
    constructor(
        context: Context,
        onLog: (String) -> Unit = { Log.i(TAG, it) },
    ) : this(
        bundledBinaryPath = File(context.applicationInfo.nativeLibraryDir, BUNDLED_LIB_NAME).absolutePath,
        defaultCacheDir = File(context.noBackupFilesDir, "artseek").absolutePath,
        onLog = onLog,
    )

    companion object {
        private const val TAG = "RayNeoOrangeOS"
        const val BUNDLED_LIB_NAME = "libartseek_exec.so"
        const val BINARY_PATH = "/data/local/tmp/.artseek/artseek"
        const val CACHE_DIR = "/data/local/tmp/.artseek"
        const val DEFAULT_RETRY_INTERVAL_MS: Long = 10_000L
        private const val DEFAULT_REQUEST_TIMEOUT_MS: Long = 6_000L

        val FALLBACK_BINARY_PATHS = listOf(
            BINARY_PATH,
            "/data/local/tmp/artseek",
            "/data/adb/artseek/artseek",
            "/system/bin/artseek",
        )
    }

    private val _status = MutableStateFlow<ArtSeekStatus>(ArtSeekStatus.Idle)
    val status: StateFlow<ArtSeekStatus> = _status.asStateFlow()

    private val _lastPingMs = MutableStateFlow<Long?>(null)
    val lastPingMs: StateFlow<Long?> = _lastPingMs.asStateFlow()

    private val ioMutex = Mutex()

    @Volatile private var process: Process? = null
    private var stdinWriter: BufferedWriter? = null
    private var stdoutReader: BufferedReader? = null
    private var stderrDrainer: Thread? = null
    @Volatile private var lastFailedAttemptMs: Long = 0L
    @Volatile private var resolvedBinaryPath: String = BINARY_PATH
    @Volatile private var resolvedCacheDir: String = CACHE_DIR

    private fun log(msg: String) {
        onLog("[ArtSeek] $msg")
    }

    /** Fast non-blocking readiness check (true only when Ready and daemon process is alive). */
    fun isReady(): Boolean = _status.value is ArtSeekStatus.Ready && process?.isAlive == true

    /**
     * Ensures the persistent ArtSeek root daemon is connected and ready.
     * - Immediately returns `true` when already Ready & alive (lock-free fast path).
     * - Automatically connects on first call from `Idle`.
     * - Throttles retries after failure (default once every 10s) so high-frequency collector
     *   loops never stall or spam `su` when Root/binary is unavailable.
     */
    suspend fun ensureConnected(minRetryIntervalMs: Long = DEFAULT_RETRY_INTERVAL_MS): Boolean {
        if (isReady()) return true
        return ioMutex.withLock {
            if (isReady()) return@withLock true
            val current = _status.value
            val now = System.currentTimeMillis()
            if (current !is ArtSeekStatus.Idle &&
                lastFailedAttemptMs > 0L &&
                (now - lastFailedAttemptMs) < minRetryIntervalMs
            ) {
                return@withLock false
            }
            val next = ensureConnectedLocked(verifyWithPing = true)
            if (next is ArtSeekStatus.Ready) {
                lastFailedAttemptMs = 0L
                true
            } else {
                lastFailedAttemptMs = System.currentTimeMillis()
                false
            }
        }
    }

    /** Forces an immediate connection check / reconnect + live latency ping. */
    suspend fun connectAndPing(): ArtSeekStatus = ioMutex.withLock {
        lastFailedAttemptMs = 0L
        val st = ensureConnectedLocked(verifyWithPing = true)
        if (st !is ArtSeekStatus.Ready) {
            lastFailedAttemptMs = System.currentTimeMillis()
        }
        st
    }

    suspend fun ping(): Result<JSONObject> =
        sendRequest(ArtSeekWire.buildPingRequest())

    suspend fun roots(pkg: String): Result<JSONObject> =
        sendRequest(ArtSeekWire.buildRootsRequest(pkg))

    suspend fun tree(pkg: String, maxDepth: Int = 16): Result<JSONObject> =
        sendRequest(ArtSeekWire.buildTreeRequest(pkg, maxDepth))

    suspend fun queryViewTree(packageName: String, maxDepth: Int = 24): Result<JSONObject> =
        tree(packageName, maxDepth)

    suspend fun queryTopActivity(packageName: String): ArtSeekTopActivity? {
        val res = roots(packageName).getOrNull() ?: return null
        return ArtSeekWire.parseTopActivity(packageName, res)
    }

    suspend fun instances(pkg: String, typePattern: String, limit: Int = 32): Result<JSONObject> =
        sendRequest(ArtSeekWire.buildInstancesRequest(pkg, typePattern, limit))

    suspend fun searchClasses(
        packageName: String,
        typePattern: String,
        limit: Int = 32,
    ): Result<JSONObject> = instances(packageName, typePattern, limit)

    suspend fun dumpobj(pkg: String, addr: String, depth: Int = 2): Result<JSONObject> =
        sendRequest(ArtSeekWire.buildDumpObjRequest(pkg, addr, depth))

    suspend fun dumpobj(pkg: String, addr: Long, depth: Int = 2): Result<JSONObject> =
        sendRequest(ArtSeekWire.buildDumpObjRequest(pkg, addr, depth))

    suspend fun strsearch(pkg: String, needle: String, limit: Int = 16): Result<JSONObject> =
        sendRequest(ArtSeekWire.buildStrSearchRequest(pkg, needle, limit))

    suspend fun query(pkg: String, specJson: JSONObject): Result<JSONObject> =
        sendRequest(ArtSeekWire.buildQueryRequest(pkg, specJson))

    fun disconnect() {
        closeProcessLocked()
        lastFailedAttemptMs = 0L
        _status.value = ArtSeekStatus.Idle
    }

    private suspend fun sendRequest(request: JSONObject): Result<JSONObject> = ioMutex.withLock {
        val st = ensureConnectedLocked(verifyWithPing = false)
        if (st !is ArtSeekStatus.Ready) {
            lastFailedAttemptMs = System.currentTimeMillis()
            val errMsg = when (st) {
                is ArtSeekStatus.NoRoot -> "无 Root 权限: ${st.reason}"
                is ArtSeekStatus.MissingBinary -> "未找到 ArtSeek: ${st.path}"
                is ArtSeekStatus.Error -> st.message
                else -> "ArtSeek 未就绪 ($st)"
            }
            return@withLock Result.failure(IllegalStateException(errMsg))
        }

        val firstTry = executeLineLocked(request)
        if (firstTry.isSuccess) return@withLock firstTry

        // Clean protocol errors (ok=false, e.g. TARGET_NOT_FOUND) mean the daemon pipe is healthy.
        if (firstTry.exceptionOrNull() is ArtSeekProtocolException) {
            return@withLock firstTry
        }

        // Auto-reconnect once on broken pipe / process exit / IO timeout
        log("Pipe interrupted (${firstTry.exceptionOrNull()?.message}); attempting auto-reconnect...")
        closeProcessLocked()
        val reconnected = ensureConnectedLocked(verifyWithPing = true)
        if (reconnected !is ArtSeekStatus.Ready) {
            lastFailedAttemptMs = System.currentTimeMillis()
            return@withLock Result.failure(
                firstTry.exceptionOrNull() ?: IllegalStateException("ArtSeek reconnect failed"),
            )
        }
        executeLineLocked(request)
    }

    private suspend fun ensureConnectedLocked(verifyWithPing: Boolean): ArtSeekStatus = withContext(Dispatchers.IO) {
        if (process?.isAlive == true && stdinWriter != null && stdoutReader != null) {
            val current = _status.value
            if (!verifyWithPing && current is ArtSeekStatus.Ready) {
                return@withContext current
            }
            val t0 = System.currentTimeMillis()
            val pingRes = executeLineLocked(ArtSeekWire.buildPingRequest())
            if (pingRes.isSuccess) {
                val dt = System.currentTimeMillis() - t0
                _lastPingMs.value = dt
                val json = pingRes.getOrNull()
                val label = json?.let { ArtSeekWire.parsePingVersionLabel(it) } ?: "online"
                val ready = ArtSeekStatus.Ready(label, dt)
                _status.value = ready
                return@withContext ready
            }
            closeProcessLocked()
        }

        _status.value = ArtSeekStatus.Connecting

        // 1. Verify root availability (KernelSU / Magisk / standard su)
        val rootCheck = runShellCheck("su", "-c", "id")?.let { ArtSeekWire.sanitizeLine(it) }
        if (rootCheck == null || !rootCheck.contains("uid=0")) {
            val st = ArtSeekStatus.NoRoot(rootCheck?.takeIf { it.isNotBlank() } ?: "su 不可用或未授权")
            _status.value = st
            log("Root unavailable: ${st.reason}")
            return@withContext st
        }

        // 2. Discover executable artseek binary (bundled APK jniLibs first, then fallback paths)
        val candidatePaths = buildList {
            bundledBinaryPath?.takeIf { it.isNotBlank() }?.let { add(it) }
            addAll(FALLBACK_BINARY_PATHS)
        }.distinct()
        val probeScript = candidatePaths.joinToString(" ; ") { p ->
            "if [ -x \"$p\" ]; then echo \"FOUND:$p\"; exit 0; fi"
        } + " ; echo MISSING"
        val binCheck = runShellCheck("su", "-c", probeScript)?.let { ArtSeekWire.sanitizeLine(it) }
        val foundPath = binCheck
            ?.lineSequence()
            ?.map { it.trim() }
            ?.firstOrNull { it.startsWith("FOUND:") }
            ?.removePrefix("FOUND:")
            ?.trim()
            ?.takeIf { it.isNotEmpty() }

        if (foundPath == null) {
            val expectedPath = bundledBinaryPath ?: BINARY_PATH
            val st = ArtSeekStatus.MissingBinary(expectedPath)
            _status.value = st
            log("Binary missing or not executable: $expectedPath")
            return@withContext st
        }

        resolvedBinaryPath = foundPath
        resolvedCacheDir = when {
            foundPath == bundledBinaryPath -> defaultCacheDir
            foundPath == BINARY_PATH -> CACHE_DIR
            else -> foundPath.substringBeforeLast('/', defaultCacheDir).ifBlank { defaultCacheDir }
        }
        val launchCmd = "mkdir -p \"$resolvedCacheDir\" && exec \"$resolvedBinaryPath\" --cache-dir \"$resolvedCacheDir\" --idle-ms 0"

        // 3. Spawn persistent NDJSON daemon
        try {
            val proc = ProcessBuilder("su", "-c", launchCmd)
                .redirectErrorStream(false)
                .start()
            process = proc
            stdinWriter = BufferedWriter(OutputStreamWriter(proc.outputStream, Charsets.UTF_8))
            stdoutReader = BufferedReader(InputStreamReader(proc.inputStream, Charsets.UTF_8))
            stderrDrainer = Thread {
                runCatching {
                    BufferedReader(InputStreamReader(proc.errorStream, Charsets.UTF_8)).use { err ->
                        while (true) {
                            val line = err.readLine() ?: break
                            val clean = ArtSeekWire.sanitizeLine(line)
                            if (clean.isNotBlank()) {
                                Log.d(TAG, "[ArtSeek stderr] $clean")
                            }
                        }
                    }
                }
            }.apply {
                isDaemon = true
                name = "artseek-stderr"
                start()
            }

            val t0 = System.currentTimeMillis()
            val pingRes = executeLineLocked(ArtSeekWire.buildPingRequest())
            if (pingRes.isSuccess) {
                val dt = System.currentTimeMillis() - t0
                _lastPingMs.value = dt
                val json = pingRes.getOrNull()!!
                val label = ArtSeekWire.parsePingVersionLabel(json)
                val layoutLoaded = ArtSeekWire.parsePingLayoutLoaded(json)
                val ready = ArtSeekStatus.Ready(label, dt)
                _status.value = ready
                log("Connected & Ping OK ($label, bin=$resolvedBinaryPath, layoutLoaded=$layoutLoaded, ${dt}ms)")
                ready
            } else {
                val err = pingRes.exceptionOrNull()?.message ?: "ping failed"
                closeProcessLocked()
                val st = ArtSeekStatus.Error("Ping 失败: $err")
                _status.value = st
                log("Ping failed: $err")
                st
            }
        } catch (e: Exception) {
            closeProcessLocked()
            val st = ArtSeekStatus.Error("启动失败: ${e.message}")
            _status.value = st
            log("Spawn failed: ${e.message}")
            st
        }
    }

    private suspend fun executeLineLocked(
        request: JSONObject,
        timeoutMs: Long = DEFAULT_REQUEST_TIMEOUT_MS,
    ): Result<JSONObject> = withContext(Dispatchers.IO) {
        val writer = stdinWriter ?: return@withContext Result.failure(IllegalStateException("stdin closed"))
        val reader = stdoutReader ?: return@withContext Result.failure(IllegalStateException("stdout closed"))
        try {
            val rawLine = withTimeout(timeoutMs) {
                writer.write(request.toString())
                writer.newLine()
                writer.flush()

                var jsonLine: String? = null
                while (jsonLine == null) {
                    val line = reader.readLine()
                        ?: throw IllegalStateException("ArtSeek EOF")
                    val clean = ArtSeekWire.sanitizeLine(line)
                    if (clean.startsWith("{")) {
                        jsonLine = clean
                    }
                }
                jsonLine
            }
            ArtSeekWire.parseResponseLine(rawLine)
        } catch (e: Exception) {
            Result.failure(e)
        }
    }

    private fun runShellCheck(vararg cmd: String): String? = runCatching {
        val p = ProcessBuilder(*cmd).redirectErrorStream(true).start()
        val finished = p.waitFor(3, TimeUnit.SECONDS)
        if (!finished) {
            p.destroyForcibly()
            return null
        }
        p.inputStream.bufferedReader().use { it.readText().trim() }
    }.getOrNull()

    private fun closeProcessLocked() {
        runCatching { stdinWriter?.close() }
        runCatching { stdoutReader?.close() }
        runCatching { process?.destroy() }
        runCatching { stderrDrainer?.interrupt() }
        stdinWriter = null
        stdoutReader = null
        process = null
        stderrDrainer = null
    }
}
