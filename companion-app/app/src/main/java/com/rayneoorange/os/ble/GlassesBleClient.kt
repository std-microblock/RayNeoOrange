package com.rayneoorange.os.ble

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCallback
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothGattDescriptor
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothProfile
import android.bluetooth.BluetoothStatusCodes
import android.bluetooth.le.ScanCallback
import android.bluetooth.le.ScanResult
import android.bluetooth.le.ScanSettings
import android.content.Context
import android.os.Build
import android.os.ParcelUuid
import android.provider.Settings
import android.util.Log
import com.rayneoorange.os.protocol.OrangeProtocol
import com.rayneoorange.os.protocol.RnLinkProtocol
import com.rayneoorange.os.protocol.RnLinkProtocol.toHexString
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONObject
import java.io.File
import java.security.SecureRandom
import java.util.Calendar
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

@SuppressLint("MissingPermission")
class GlassesBleClient(
    private val context: Context,
    private val onLogLine: (String) -> Unit,
) {
    companion object {
        const val LOG_TAG: String = "RayNeoOrangeOS"
        private const val REQUESTED_MTU: Int = 517
        private const val PREFS_NAME: String = "rayneoorange_os_ble_prefs"
        private const val KEY_FALLBACK_PHONE_ID: String = "fallback_phone_id"
        private const val RSSI_POLL_INTERVAL_MS: Long = 800L
        private val SERVICE_PARCEL_UUID = ParcelUuid(RnLinkProtocol.SERVICE_UUID)
    }

    enum class ConnectionState {
        DISCONNECTED,
        SCANNING,
        CONNECTING,
        CONNECTED,
        AUTHENTICATED,
        ERROR,
    }

    data class ScannedDevice(
        val device: BluetoothDevice,
        val name: String,
        val address: String,
        val rssi: Int,
        val isHighlighted: Boolean,
        val matchReason: String,
        val classicMac: String?,
        val isBonded: Boolean,
    )

    data class ConnectedDeviceInfo(
        val name: String,
        val address: String,
        val glassesMac: String?,
        val mtu: Int,
        val chunkSize: Int,
    )

    sealed class GuestAuthResult {
        data class Authenticated(
            val glassesMac: String,
            val phoneIdHex: String,
            val isRebind: Boolean,
            val cmd17Summary: String,
        ) : GuestAuthResult()

        data class AccountBound(
            val glassesMac: String,
            val detail: String,
            val cmd17Summary: String,
        ) : GuestAuthResult()
    }

    data class PreflightResult(
        val authResult: GuestAuthResult,
        val osVersion: String? = null,
        val batteryLevel: Int? = null,
        val storageOk: Boolean? = null,
        val idleOk: Boolean? = null,
        val rawResponses: Map<Int, String> = emptyMap(),
    )

    data class OtaProgress(
        val phase: String,
        val bytesSent: Int,
        val totalBytes: Int,
        val chunksSent: Int,
        val speedKbps: Double = 0.0,
        val etaSec: Int = -1,
    )

    private class IdentityGate {
        private var servicesHandled = false
        private var mtuHandled = false

        @Synchronized
        fun claimServices(): Boolean {
            if (servicesHandled) return false
            servicesHandled = true
            return true
        }

        @Synchronized
        fun claimMtu(): Boolean {
            if (!servicesHandled || mtuHandled) return false
            mtuHandled = true
            return true
        }

        @Synchronized
        fun reset() {
            servicesHandled = false
            mtuHandled = false
        }
    }

    private val bluetoothManager: BluetoothManager = context.getSystemService(BluetoothManager::class.java)
    private val adapter: BluetoothAdapter? get() = bluetoothManager.adapter
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private val _connectionState = MutableStateFlow(ConnectionState.DISCONNECTED)
    val connectionState: StateFlow<ConnectionState> = _connectionState.asStateFlow()

    private val _statusMessage = MutableStateFlow("未连接眼镜")
    val statusMessage: StateFlow<String> = _statusMessage.asStateFlow()

    private val _scannedDevices = MutableStateFlow<List<ScannedDevice>>(emptyList())
    val scannedDevices: StateFlow<List<ScannedDevice>> = _scannedDevices.asStateFlow()

    private val _connectedDevice = MutableStateFlow<ConnectedDeviceInfo?>(null)
    val connectedDevice: StateFlow<ConnectedDeviceInfo?> = _connectedDevice.asStateFlow()

    private val _rssiDbm = MutableStateFlow(-100)
    val rssiDbm: StateFlow<Int> = _rssiDbm.asStateFlow()
    val lastRssiDbm: StateFlow<Int> get() = rssiDbm

    private val _glassesStatus = MutableStateFlow(OrangeProtocol.GlassesStatus())
    val glassesStatus: StateFlow<OrangeProtocol.GlassesStatus> = _glassesStatus.asStateFlow()

    private val _glassesStatusEvents = MutableSharedFlow<OrangeProtocol.GlassesStatus>(
        extraBufferCapacity = 16,
        onBufferOverflow = BufferOverflow.DROP_OLDEST,
    )
    val glassesStatusEvents: SharedFlow<OrangeProtocol.GlassesStatus> = _glassesStatusEvents.asSharedFlow()

    private val _incomingSettingsSync = MutableSharedFlow<OrangeProtocol.SettingsSync>(
        extraBufferCapacity = 16,
        onBufferOverflow = BufferOverflow.DROP_OLDEST,
    )
    val incomingSettingsSync: SharedFlow<OrangeProtocol.SettingsSync> = _incomingSettingsSync.asSharedFlow()

    private val _musicControlEvents = MutableSharedFlow<OrangeProtocol.MusicControl>(
        extraBufferCapacity = 32,
        onBufferOverflow = BufferOverflow.DROP_OLDEST,
    )
    val musicControlEvents: SharedFlow<OrangeProtocol.MusicControl> = _musicControlEvents.asSharedFlow()

    private val _readerProgressEvents = MutableSharedFlow<OrangeProtocol.ReaderProgress>(
        extraBufferCapacity = 32,
        onBufferOverflow = BufferOverflow.DROP_OLDEST,
    )
    val readerProgressEvents: SharedFlow<OrangeProtocol.ReaderProgress> = _readerProgressEvents.asSharedFlow()

    private val _readerChunkRequests = MutableSharedFlow<OrangeProtocol.ReaderMessage.RequestChunk>(
        extraBufferCapacity = 32,
        onBufferOverflow = BufferOverflow.DROP_OLDEST,
    )
    val readerChunkRequests: SharedFlow<OrangeProtocol.ReaderMessage.RequestChunk> = _readerChunkRequests.asSharedFlow()

    private val discoveredMap = LinkedHashMap<String, ScannedDevice>()
    private var scanning = false
    private var showAllDevices = false

    private var gatt: BluetoothGatt? = null
    private var writeChar: BluetoothGattCharacteristic? = null
    private var notifyChar: BluetoothGattCharacteristic? = null
    private var pairInfoChar: BluetoothGattCharacteristic? = null
    private var connectedDeviceName: String = ""
    private var connectedDeviceAddress: String = ""

    private val identityGate = IdentityGate()
    private val sequence = AtomicInteger(0)
    private val streamDecoder = RnLinkProtocol.StreamDecoder()
    private val writeMutex = Mutex()
    private val opMutex = Mutex()
    private val otaInProgress = AtomicBoolean(false)
    private var rssiPollJob: Job? = null

    @Volatile private var chunkSize: Int = 20
    @Volatile private var latestObservedMtu: Int = 23
    @Volatile private var pairInfo: RnLinkProtocol.PairInfo? = null
    @Volatile private var guestAuth: GuestAuthResult.Authenticated? = null

    @Volatile private var connectReadyDeferred: CompletableDeferred<Unit>? = null
    @Volatile private var pendingWriteDeferred: CompletableDeferred<Int>? = null
    @Volatile private var pendingDescriptorDeferred: CompletableDeferred<Int>? = null
    @Volatile private var pendingReadDeferred: CompletableDeferred<Pair<Int, ByteArray>>? = null
    @Volatile private var pendingMtuDeferred: CompletableDeferred<Pair<Int, Int>>? = null

    private var controlChannel = Channel<Pair<Int, ByteArray>>(Channel.UNLIMITED)
    private var otaChannel = Channel<RnLinkProtocol.Envelope>(Channel.UNLIMITED)
    private var diagChannel = Channel<RnLinkProtocol.Envelope>(Channel.UNLIMITED)

    private fun log(msg: String) {
        onLogLine(msg)
    }

    private fun logWarn(msg: String) {
        onLogLine("[WARN] $msg")
    }

    private fun logError(msg: String) {
        onLogLine("[ERR] $msg")
    }

    private fun updateStatus(state: ConnectionState, message: String) {
        _connectionState.value = state
        _statusMessage.value = message
    }

    fun isBluetoothEnabled(): Boolean = adapter?.isEnabled == true

    fun isConnected(): Boolean =
        gatt != null && (_connectionState.value == ConnectionState.CONNECTED || _connectionState.value == ConnectionState.AUTHENTICATED)

    fun isOtaRunning(): Boolean = otaInProgress.get()

    fun setShowAllDevices(showAll: Boolean) {
        showAllDevices = showAll
        publishDiscoveredDevices()
    }

    fun loadBondedDevices() {
        val bt = adapter
        if (bt == null || !bt.isEnabled) {
            logWarn("Bluetooth adapter unavailable or disabled")
            return
        }
        var added = 0
        for (dev in bt.bondedDevices.orEmpty()) {
            val name = dev.name.orEmpty()
            val matches = isRayNeoName(name)
            if (matches || showAllDevices) {
                val entry = ScannedDevice(
                    device = dev,
                    name = name.ifBlank { "已配对设备" },
                    address = dev.address,
                    rssi = 0,
                    isHighlighted = matches,
                    matchReason = if (matches) "已配对 RayNeo/Orange" else "已配对",
                    classicMac = dev.address,
                    isBonded = true,
                )
                synchronized(discoveredMap) {
                    discoveredMap[dev.address] = entry
                }
                added++
            }
        }
        publishDiscoveredDevices()
        log("Loaded $added bonded device(s)")
    }

    fun startScan(includeAll: Boolean = showAllDevices) {
        showAllDevices = includeAll
        val bt = adapter
        if (bt == null || !bt.isEnabled) {
            logError("Bluetooth is disabled. Enable Bluetooth first.")
            updateStatus(ConnectionState.ERROR, "蓝牙未开启")
            return
        }
        val scanner = bt.bluetoothLeScanner
        if (scanner == null) {
            logError("BluetoothLeScanner unavailable")
            return
        }
        stopScan()
        synchronized(discoveredMap) {
            discoveredMap.clear()
        }
        loadBondedDevices()
        scanning = true
        if (!isConnected()) {
            updateStatus(ConnectionState.SCANNING, "正在扫描 RayNeo / Orange (0xB81D)...")
        }
        val settings = ScanSettings.Builder()
            .setScanMode(ScanSettings.SCAN_MODE_LOW_LATENCY)
            .build()
        scanner.startScan(null, settings, scanCallback)
        log("BLE scan started (showAll=$showAllDevices)")
    }

    fun stopScan() {
        if (!scanning) return
        scanning = false
        runCatching { adapter?.bluetoothLeScanner?.stopScan(scanCallback) }
        if (_connectionState.value == ConnectionState.SCANNING) {
            updateStatus(ConnectionState.DISCONNECTED, "扫描完成（发现 ${discoveredMap.size} 台设备）")
        }
        log("BLE scan stopped")
    }

    private val scanCallback = object : ScanCallback() {
        override fun onScanResult(callbackType: Int, result: ScanResult) {
            if (!scanning) return
            val record = result.scanRecord
            val name = record?.deviceName ?: result.device.name ?: ""
            val hasB81d = record?.serviceUuids?.any { it == SERVICE_PARCEL_UUID } == true
            val nameMatch = isRayNeoName(name)
            val mfg = record?.getManufacturerSpecificData(RnLinkProtocol.RAYNEO_MANUFACTURER_ID)
            val mfgMatch = mfg != null && mfg.size >= 7 && mfg[0] == 6.toByte()
            val highlighted = hasB81d || nameMatch || mfgMatch

            val reasons = mutableListOf<String>()
            if (hasB81d) reasons += "UUID:B81D"
            if (nameMatch) reasons += "Name"
            if (mfgMatch) reasons += "Mfg:5716"

            val classicMac = if (mfgMatch) {
                RnLinkProtocol.formatMacAddress(mfg!!.copyOfRange(1, 7))
            } else {
                null
            }

            val isNew: Boolean
            synchronized(discoveredMap) {
                isNew = !discoveredMap.containsKey(result.device.address)
                val existing = discoveredMap[result.device.address]
                discoveredMap[result.device.address] = ScannedDevice(
                    device = result.device,
                    name = name.ifBlank { existing?.name ?: "(unnamed)" },
                    address = result.device.address,
                    rssi = result.rssi,
                    isHighlighted = highlighted || (existing?.isHighlighted == true),
                    matchReason = if (reasons.isNotEmpty()) reasons.joinToString("+") else (existing?.matchReason ?: "BLE"),
                    classicMac = classicMac ?: existing?.classicMac,
                    isBonded = result.device.bondState == BluetoothDevice.BOND_BONDED,
                )
            }
            if (isNew && highlighted) {
                log("Found target BLE device: '${name.ifBlank { "(unnamed)" }}' addr=${result.device.address} rssi=${result.rssi} [${reasons.joinToString("+")}]${classicMac?.let { " classic=$it" } ?: ""}")
            }
            publishDiscoveredDevices()
        }

        override fun onScanFailed(errorCode: Int) {
            scanning = false
            logError("BLE scan failed: errorCode=$errorCode")
            updateStatus(ConnectionState.ERROR, "扫描失败 ($errorCode)")
        }
    }

    private fun publishDiscoveredDevices() {
        val list = synchronized(discoveredMap) {
            discoveredMap.values
                .filter { showAllDevices || it.isHighlighted }
                .sortedWith(
                    compareByDescending<ScannedDevice> { it.isHighlighted }
                        .thenByDescending { it.rssi == 0 && it.isBonded }
                        .thenByDescending { it.rssi },
                )
        }
        _scannedDevices.value = list
    }

    private fun isRayNeoName(name: String): Boolean {
        if (name.isBlank()) return false
        return name.contains("RayNeo", ignoreCase = true) ||
            name.contains("Orange", ignoreCase = true) ||
            name.contains("cust_bt", ignoreCase = true)
    }

    suspend fun connect(device: BluetoothDevice) {
        opMutex.withLock {
            disconnectInternal(quiet = true)
            stopScan()

            connectedDeviceName = device.name ?: "(unnamed)"
            connectedDeviceAddress = device.address
            updateStatus(ConnectionState.CONNECTING, "正在连接 $connectedDeviceName...")
            log("=== Connecting GATT: $connectedDeviceName ($connectedDeviceAddress) ===")

            resetChannels()
            identityGate.reset()
            streamDecoder.reset()
            sequence.set(0)
            pairInfo = null
            guestAuth = null
            chunkSize = 20
            latestObservedMtu = 23

            val ready = CompletableDeferred<Unit>()
            connectReadyDeferred = ready

            val connection = device.connectGatt(context, false, gattCallback, BluetoothDevice.TRANSPORT_LE)
            if (connection == null) {
                connectReadyDeferred = null
                updateStatus(ConnectionState.ERROR, "connectGatt() 返回空")
                throw IllegalStateException("connectGatt() returned null")
            }
            gatt = connection

            try {
                withTimeout(25_000) {
                    ready.await()
                }
                _connectedDevice.value = ConnectedDeviceInfo(
                    name = connectedDeviceName,
                    address = connectedDeviceAddress,
                    glassesMac = pairInfo?.glassesMac,
                    mtu = chunkSize + 3,
                    chunkSize = chunkSize,
                )
                updateStatus(
                    ConnectionState.CONNECTED,
                    "已连接 $connectedDeviceName (MTU=${chunkSize + 3})",
                )
                log("GATT link ready: $connectedDeviceName ($connectedDeviceAddress), chunk=${chunkSize}B")
                startRssiPolling()
            } catch (e: Exception) {
                logError("GATT connect failed: ${e.message}")
                disconnectInternal(quiet = true)
                updateStatus(ConnectionState.ERROR, "连接失败: ${e.message}")
                throw e
            } finally {
                connectReadyDeferred = null
            }
        }
    }

    /** Convenience connect + Guest Auth + initial clock sync. */
    suspend fun connectAndAuth(device: BluetoothDevice): GuestAuthResult? {
        connect(device)
        return runCatching {
            val auth = ensureGuestRegistered()
            if (auth is GuestAuthResult.Authenticated) {
                sendClockSyncNow()
            }
            auth
        }.onFailure {
            logWarn("Post-connect Guest Auth skipped/failed: ${it.message}")
        }.getOrNull()
    }

    suspend fun scanAndFindTarget(targetFilter: String? = null, timeoutMs: Long = 10_000): ScannedDevice? {
        startScan(includeAll = false)
        val deadline = System.currentTimeMillis() + timeoutMs
        try {
            while (System.currentTimeMillis() < deadline) {
                val match = _scannedDevices.value.firstOrNull { dev ->
                    if (targetFilter.isNullOrBlank()) {
                        dev.isHighlighted
                    } else {
                        dev.address.equals(targetFilter, ignoreCase = true) ||
                            dev.name.contains(targetFilter, ignoreCase = true) ||
                            (dev.classicMac?.equals(targetFilter, ignoreCase = true) == true)
                    }
                }
                if (match != null) {
                    stopScan()
                    return match
                }
                delay(300)
            }
        } finally {
            stopScan()
        }
        return null
    }

    fun disconnect() {
        disconnectInternal(quiet = false)
    }

    private fun startRssiPolling() {
        rssiPollJob?.cancel()
        rssiPollJob = scope.launch {
            while (isActive && isConnected()) {
                if (!otaInProgress.get()) {
                    runCatching { gatt?.readRemoteRssi() }
                }
                delay(RSSI_POLL_INTERVAL_MS)
            }
        }
    }

    private fun disconnectInternal(quiet: Boolean) {
        stopScan()
        rssiPollJob?.cancel()
        rssiPollJob = null
        val oldGatt = gatt
        gatt = null
        writeChar = null
        notifyChar = null
        pairInfoChar = null
        pairInfo = null
        guestAuth = null
        _connectedDevice.value = null
        _rssiDbm.value = -100
        identityGate.reset()
        streamDecoder.reset()

        connectReadyDeferred?.cancel()
        connectReadyDeferred = null
        pendingWriteDeferred?.cancel()
        pendingWriteDeferred = null
        pendingDescriptorDeferred?.cancel()
        pendingDescriptorDeferred = null
        pendingReadDeferred?.cancel()
        pendingReadDeferred = null
        pendingMtuDeferred?.cancel()
        pendingMtuDeferred = null

        runCatching { oldGatt?.disconnect() }
        runCatching { oldGatt?.close() }

        if (!quiet) {
            updateStatus(ConnectionState.DISCONNECTED, "未连接眼镜")
            log("Disconnected from GATT")
        }
    }

    fun close() {
        disconnectInternal(quiet = true)
        scope.cancel()
    }

    private fun resetChannels() {
        controlChannel.close()
        otaChannel.close()
        diagChannel.close()
        controlChannel = Channel(Channel.UNLIMITED)
        otaChannel = Channel(Channel.UNLIMITED)
        diagChannel = Channel(Channel.UNLIMITED)
    }

    private val gattCallback = object : BluetoothGattCallback() {
        override fun onConnectionStateChange(connection: BluetoothGatt, status: Int, newState: Int) {
            if (connection !== gatt) return
            log("GATT state change: status=$status newState=$newState")
            if (status != BluetoothGatt.GATT_SUCCESS || newState == BluetoothProfile.STATE_DISCONNECTED) {
                val reason = "GATT disconnected (status=$status, state=$newState)"
                connectReadyDeferred?.completeExceptionally(IllegalStateException(reason))
                pendingWriteDeferred?.completeExceptionally(IllegalStateException(reason))
                pendingDescriptorDeferred?.completeExceptionally(IllegalStateException(reason))
                pendingReadDeferred?.completeExceptionally(IllegalStateException(reason))
                pendingMtuDeferred?.completeExceptionally(IllegalStateException(reason))
                if (gatt === connection) {
                    rssiPollJob?.cancel()
                    rssiPollJob = null
                    gatt = null
                    writeChar = null
                    notifyChar = null
                    pairInfoChar = null
                    guestAuth = null
                    _connectedDevice.value = null
                    _rssiDbm.value = -100
                    runCatching { connection.close() }
                    updateStatus(ConnectionState.DISCONNECTED, "已断开 ($status)")
                    logWarn(reason)
                }
                return
            }
            if (newState == BluetoothProfile.STATE_CONNECTED) {
                log("GATT connected; discovering services...")
                if (!connection.discoverServices()) {
                    connectReadyDeferred?.completeExceptionally(IllegalStateException("discoverServices() failed"))
                }
            }
        }

        override fun onServicesDiscovered(connection: BluetoothGatt, status: Int) {
            if (connection !== gatt) return
            if (status != BluetoothGatt.GATT_SUCCESS) {
                connectReadyDeferred?.completeExceptionally(IllegalStateException("Service discovery failed: $status"))
                return
            }
            if (!identityGate.claimServices()) return

            val service = connection.getService(RnLinkProtocol.SERVICE_UUID)
            if (service == null) {
                val uuids = connection.services.joinToString { it.uuid.toString() }
                connectReadyDeferred?.completeExceptionally(
                    IllegalStateException("Service 0xB81D not found (found: $uuids)"),
                )
                return
            }

            val tx = service.getCharacteristic(RnLinkProtocol.CHAR_WRITE_UUID)
            val rx = service.getCharacteristic(RnLinkProtocol.CHAR_NOTIFY_UUID)
            val pi = service.getCharacteristic(RnLinkProtocol.CHAR_PAIR_INFO_UUID)

            if (tx == null || rx == null) {
                connectReadyDeferred?.completeExceptionally(
                    IllegalStateException("Missing RNLink chars (write=${tx != null}, notify=${rx != null})"),
                )
                return
            }

            writeChar = tx
            notifyChar = rx
            pairInfoChar = pi
            log(
                "Discovered 0xB81D service: writeProps=0x%02X notifyProps=0x%02X pairInfo=%s".format(
                    tx.properties,
                    rx.properties,
                    if (pi != null) "present" else "absent",
                ),
            )

            scope.launch {
                completeGattBringup(connection, rx, pi)
            }
        }

        override fun onReadRemoteRssi(connection: BluetoothGatt, rssi: Int, status: Int) {
            if (connection !== gatt) return
            if (status == BluetoothGatt.GATT_SUCCESS) {
                _rssiDbm.value = rssi
            }
        }

        override fun onPhyUpdate(connection: BluetoothGatt, txPhy: Int, rxPhy: Int, status: Int) {
            if (connection !== gatt) return
            val phyName = { p: Int -> when (p) { 1 -> "1M"; 2 -> "2M"; 3 -> "Coded"; else -> "$p" } }
            log("BLE PHY updated: tx=${phyName(txPhy)} rx=${phyName(rxPhy)} status=$status")
        }

        override fun onMtuChanged(connection: BluetoothGatt, mtu: Int, status: Int) {
            if (connection !== gatt) return
            latestObservedMtu = mtu
            log("onMtuChanged: mtu=$mtu status=$status")
            identityGate.claimMtu()
            pendingMtuDeferred?.complete(status to mtu)
        }

        override fun onCharacteristicRead(
            connection: BluetoothGatt,
            characteristic: BluetoothGattCharacteristic,
            value: ByteArray,
            status: Int,
        ) {
            if (connection !== gatt) return
            pendingReadDeferred?.complete(status to value.copyOf())
        }

        @Deprecated("Legacy API < 33 callback")
        override fun onCharacteristicRead(
            connection: BluetoothGatt,
            characteristic: BluetoothGattCharacteristic,
            status: Int,
        ) {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                if (connection !== gatt) return
                @Suppress("DEPRECATION")
                val value = characteristic.value ?: ByteArray(0)
                pendingReadDeferred?.complete(status to value.copyOf())
            }
        }

        override fun onDescriptorWrite(
            connection: BluetoothGatt,
            descriptor: BluetoothGattDescriptor,
            status: Int,
        ) {
            if (connection !== gatt) return
            pendingDescriptorDeferred?.complete(status)
        }

        override fun onCharacteristicWrite(
            connection: BluetoothGatt,
            characteristic: BluetoothGattCharacteristic,
            status: Int,
        ) {
            if (connection !== gatt) return
            pendingWriteDeferred?.complete(status)
        }

        override fun onCharacteristicChanged(
            connection: BluetoothGatt,
            characteristic: BluetoothGattCharacteristic,
            value: ByteArray,
        ) {
            if (connection !== gatt || characteristic.uuid != RnLinkProtocol.CHAR_NOTIFY_UUID) return
            handleInboundBleBytes(value)
        }

        @Deprecated("Legacy API < 33 callback")
        override fun onCharacteristicChanged(
            connection: BluetoothGatt,
            characteristic: BluetoothGattCharacteristic,
        ) {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                if (connection !== gatt || characteristic.uuid != RnLinkProtocol.CHAR_NOTIFY_UUID) return
                @Suppress("DEPRECATION")
                val value = characteristic.value ?: return
                handleInboundBleBytes(value)
            }
        }
    }

    private suspend fun completeGattBringup(
        connection: BluetoothGatt,
        rx: BluetoothGattCharacteristic,
        pi: BluetoothGattCharacteristic?,
    ) {
        try {
            val prioOk = runCatching {
                connection.requestConnectionPriority(BluetoothGatt.CONNECTION_PRIORITY_HIGH)
            }.getOrDefault(false)
            log("Requested CONNECTION_PRIORITY_HIGH -> $prioOk")
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                runCatching {
                    connection.setPreferredPhy(
                        BluetoothDevice.PHY_LE_2M_MASK,
                        BluetoothDevice.PHY_LE_2M_MASK,
                        BluetoothDevice.PHY_OPTION_NO_PREFERRED,
                    )
                }.onFailure { logWarn("setPreferredPhy(2M) skipped: ${it.message}") }
            }

            // Negotiate maximum BLE MTU (517 -> falls back cleanly to 247 or observed MTU)
            val mtuDeferred = CompletableDeferred<Pair<Int, Int>>()
            pendingMtuDeferred = mtuDeferred
            log("Requesting BLE MTU=$REQUESTED_MTU...")
            val mtuStarted = connection.requestMtu(REQUESTED_MTU)
            val negotiatedMtu = if (mtuStarted) {
                val res = withTimeoutOrNull(5_000) { mtuDeferred.await() }
                if (res != null && res.first == BluetoothGatt.GATT_SUCCESS) {
                    res.second
                } else {
                    logWarn("MTU callback status/timeout ($res), using observed MTU=$latestObservedMtu")
                    latestObservedMtu
                }
            } else {
                logWarn("requestMtu($REQUESTED_MTU) returned false; using observed MTU=$latestObservedMtu")
                latestObservedMtu
            }
            pendingMtuDeferred = null
            chunkSize = (negotiatedMtu - 3).coerceIn(20, 512)
            log("Active BLE MTU=$negotiatedMtu -> write chunkSize=${chunkSize}B")

            // Optional PAIR_INFO read (present on stock 1.0.8.13)
            if (pi != null) {
                val readDeferred = CompletableDeferred<Pair<Int, ByteArray>>()
                pendingReadDeferred = readDeferred
                if (connection.readCharacteristic(pi)) {
                    val readRes = withTimeoutOrNull(6_000) { readDeferred.await() }
                    if (readRes != null && readRes.first == BluetoothGatt.GATT_SUCCESS) {
                        val parsed = RnLinkProtocol.parsePairInfo(readRes.second)
                        pairInfo = parsed
                        if (parsed != null) {
                            log(
                                "PAIR_INFO: glassesMAC=${parsed.glassesMac} pairState=${parsed.pairState} " +
                                    "boundPhoneId=${parsed.boundPhoneHex} (isBound=${parsed.isBound})",
                            )
                        } else {
                            log("PAIR_INFO raw (${readRes.second.size}B): ${readRes.second.toHexString(" ")}")
                        }
                    } else {
                        logWarn("PAIR_INFO read failed/timed out: $readRes")
                    }
                } else {
                    logWarn("readCharacteristic(PAIR_INFO) returned false")
                }
                pendingReadDeferred = null
            } else {
                log("PAIR_INFO characteristic not present (RayNeoOrange GATT mode)")
            }

            // Subscribe to Notify characteristic (CCCD 0x2902)
            check(connection.setCharacteristicNotification(rx, true)) {
                "setCharacteristicNotification(true) failed"
            }
            val cccd = rx.getDescriptor(RnLinkProtocol.CCCD_UUID)
            if (cccd != null) {
                val enableVal = if ((rx.properties and BluetoothGattCharacteristic.PROPERTY_NOTIFY) != 0) {
                    BluetoothGattDescriptor.ENABLE_NOTIFICATION_VALUE
                } else {
                    BluetoothGattDescriptor.ENABLE_INDICATION_VALUE
                }
                val descDeferred = CompletableDeferred<Int>()
                pendingDescriptorDeferred = descDeferred
                val started = writeDescriptorCompat(connection, cccd, enableVal)
                check(started) { "writeDescriptor(CCCD) failed to initiate" }
                val descStatus = withTimeout(8_000) { descDeferred.await() }
                pendingDescriptorDeferred = null
                check(descStatus == BluetoothGatt.GATT_SUCCESS) { "CCCD write failed: status=$descStatus" }
                log("Subscribed to Notify 7DB3E235-... (CCCD=0x2902 OK)")
            } else {
                logWarn("Notify characteristic has no 0x2902 CCCD descriptor; continuing with local notify enabled")
            }

            connectReadyDeferred?.complete(Unit)
        } catch (e: Exception) {
            pendingMtuDeferred = null
            pendingReadDeferred = null
            pendingDescriptorDeferred = null
            connectReadyDeferred?.completeExceptionally(e)
        }
    }

    private fun handleInboundBleBytes(bytes: ByteArray) {
        val frames = synchronized(streamDecoder) {
            streamDecoder.append(bytes)
        }
        for (frame in frames) {
            if (frame.isAck) {
                Log.d(LOG_TAG, "RX ACK seq=${frame.sequence} biz=0x%02X".format(frame.business))
                continue
            }
            if (frame.requiresAck) {
                val ackBytes = RnLinkProtocol.encodeAck(frame)
                scope.launch {
                    runCatching { writeFrameBytes(ackBytes) }
                        .onFailure { logWarn("Auto-ACK send failed: ${it.message}") }
                }
            }
            when (frame.business) {
                RnLinkProtocol.BIZ_CONTROL -> {
                    runCatching { RnLinkProtocol.decodeTlvList(frame.payload) }
                        .onSuccess { tlvs ->
                            for ((tag, value) in tlvs) {
                                if (tag == RnLinkProtocol.CTRL_CMD_PAIR_STATE_A || tag == RnLinkProtocol.CTRL_CMD_PAIR_STATE_B) {
                                    val st = value.firstOrNull()?.toInt()?.and(0xFF)
                                    log("RX 0x10 pair_state tag=$tag state=$st raw=${value.toHexString()}")
                                }
                                controlChannel.trySend(tag to value)
                            }
                        }
                        .onFailure { logWarn("Malformed 0x10 TLV payload: ${it.message}") }
                }
                RnLinkProtocol.BIZ_OTA -> {
                    val env = RnLinkProtocol.decodeEnvelope(frame.payload)
                    if (env != null) {
                        if (env.kind == 7 || env.kind == 8) {
                            Log.d(LOG_TAG, "RX 0x09 OTA kind=${env.kind} json=${env.jsonText ?: "{}"} bin=${env.binary.size}B")
                        } else {
                            log("RX 0x09 OTA kind=${env.kind} json=${env.jsonText ?: "{}"} bin=${env.binary.size}B")
                        }
                        otaChannel.trySend(env)
                    } else {
                        logWarn("RX 0x09 non-envelope (${frame.payload.size}B): ${frame.payload.toHexString(" ")}")
                    }
                }
                RnLinkProtocol.BIZ_ORANGE_DIAG -> {
                    val env = RnLinkProtocol.decodeEnvelope(frame.payload)
                    if (env != null) {
                        if (env.kind == 11) {
                            Log.d(LOG_TAG, "RX 0xF3 DIAG kind=11 json=${env.jsonText ?: "{}"}")
                        } else {
                            log("RX 0xF3 DIAG kind=${env.kind} json=${env.jsonText ?: "{}"} bin=${env.binary.size}B")
                        }
                        if (env.kind == 5) {
                            updateStatusFromTelemetryJson(env.jsonObjectOrNull())
                        }
                        diagChannel.trySend(env)
                    } else {
                        logWarn("RX 0xF3 non-envelope (${frame.payload.size}B): ${frame.payload.toHexString(" ")}")
                    }
                }
                OrangeProtocol.CHANNEL_SYSTEM -> {
                    handleInboundSystemPayload(frame.payload)
                }
                OrangeProtocol.CHANNEL_APP -> {
                    handleInboundAppPayload(frame.payload)
                }
                else -> {
                    val env = RnLinkProtocol.decodeEnvelope(frame.payload)
                    if (env != null) {
                        log("RX biz=0x%02X seq=${frame.sequence} kind=${env.kind} json=${env.jsonText} bin=${env.binary.size}B".format(frame.business))
                    } else {
                        log("RX biz=0x%02X seq=${frame.sequence} len=${frame.payload.size}B".format(frame.business))
                    }
                }
            }
        }
    }

    private fun handleInboundSystemPayload(payload: ByteArray) {
        if (payload.isEmpty() || (payload[0].toInt() and 0xFF) != OrangeProtocol.PROTOCOL_VERSION) {
            return
        }
        runCatching { OrangeProtocol.SystemMessage.decode(payload) }
            .onSuccess { msg ->
                when (msg) {
                    is OrangeProtocol.SystemMessage.Status -> {
                        _glassesStatus.value = msg.status
                        _glassesStatusEvents.tryEmit(msg.status)
                        Log.d(
                            LOG_TAG,
                            "RX 0x0F GlassesStatus: scr=${msg.status.screenOn} app=${msg.status.activeApp} " +
                                "(${msg.status.activeAppLabel}) batL=${msg.status.batLeft}% batR=${msg.status.batRight}% " +
                                "worn=${msg.status.worn} handoff=${msg.status.handoffActive} fps=${msg.status.fpsX10 / 10.0}",
                        )
                    }
                    is OrangeProtocol.SystemMessage.Settings -> {
                        val normalized = OrangeProtocol.decodeSettingsSync(payload) ?: msg.settings
                        log(
                            "RX 0x0F SettingsSync: wake=${normalized.wakeMode} dist=${normalized.distancePreset} " +
                                "bri=${normalized.brightness}/255 (${OrangeProtocol.brightnessWireToPct(normalized.brightness)}%) " +
                                "parallax=${normalized.parallaxPct}% tap=${normalized.tapSensitivity} " +
                                "angle=${normalized.wakeAngleDeg}° lightHome=${normalized.lightHome}",
                        )
                        _incomingSettingsSync.tryEmit(normalized)
                    }
                    else -> log("RX 0x0F SystemMessage: $msg")
                }
            }
            .onFailure { logWarn("Failed decoding 0x0F SystemMessage: ${it.message}") }
    }

    private fun handleInboundAppPayload(payload: ByteArray) {
        if (payload.isEmpty() || (payload[0].toInt() and 0xFF) != OrangeProtocol.PROTOCOL_VERSION) {
            return
        }
        runCatching { OrangeProtocol.AppPayload.decode(payload) }
            .onSuccess { appMsg ->
                when (appMsg) {
                    is OrangeProtocol.AppPayload.Music -> {
                        val inner = appMsg.message
                        if (inner is OrangeProtocol.MusicMessage.Control) {
                            log("RX 0xF1 MusicControl: ${inner.control}")
                            _musicControlEvents.tryEmit(inner.control)
                        }
                    }
                    is OrangeProtocol.AppPayload.Reader -> {
                        when (val inner = appMsg.message) {
                            is OrangeProtocol.ReaderMessage.Progress -> {
                                log("RX 0xF1 ReaderProgress: book=${inner.progress.bookId} off=${inner.progress.offset} (${inner.progress.progressPermille / 10.0}%)")
                                _readerProgressEvents.tryEmit(inner.progress)
                            }
                            is OrangeProtocol.ReaderMessage.RequestChunk -> {
                                log("RX 0xF1 RequestChunk: book=${inner.bookId} off=${inner.offset}")
                                _readerChunkRequests.tryEmit(inner)
                            }
                            else -> Unit
                        }
                    }
                    is OrangeProtocol.AppPayload.Nav -> {
                        log("RX 0xF1 NavMessage: ${appMsg.message}")
                    }
                }
            }
            .onFailure { logWarn("Failed decoding 0xF1 AppPayload: ${it.message}") }
    }

    private fun updateStatusFromTelemetryJson(json: JSONObject?) {
        if (json == null) return
        val cur = _glassesStatus.value
        val batL = json.optInt("bat_l", json.optInt("bat_left", cur.batLeft))
        val batR = json.optInt("bat_r", json.optInt("bat_right", cur.batRight))
        val worn = if (json.has("worn")) isJsonFieldTruthy(json, "worn") else cur.worn
        val scr = if (json.has("screen_on")) isJsonFieldTruthy(json, "screen_on") else cur.screenOn
        _glassesStatus.value = cur.copy(
            batLeft = batL.coerceIn(0, 100),
            batRight = batR.coerceIn(0, 100),
            worn = worn,
            screenOn = scr,
        )
    }

    // -------------------------------------------------------------------------
    // Typed RayNeoOrange OS protocol send helpers (0x0F, 0x15, 0xF1)
    // -------------------------------------------------------------------------

    suspend fun sendSystem(msg: OrangeProtocol.SystemMessage): Boolean =
        sendOrangeBinary(OrangeProtocol.CHANNEL_SYSTEM, msg.encode())

    suspend fun sendNotify(msg: OrangeProtocol.NotifyMessage): Boolean =
        sendOrangeBinary(OrangeProtocol.CHANNEL_NOTIFY, msg.encode())

    suspend fun sendNav(msg: OrangeProtocol.NavMessage): Boolean =
        sendOrangeBinary(OrangeProtocol.CHANNEL_APP, msg.encode())

    suspend fun sendMusic(msg: OrangeProtocol.MusicMessage): Boolean =
        sendOrangeBinary(OrangeProtocol.CHANNEL_APP, msg.encode())

    suspend fun sendMusicStyleConfig(config: OrangeProtocol.MusicStyleConfig): Boolean {
        val ok = sendOrangeBinary(OrangeProtocol.CHANNEL_APP, OrangeProtocol.encodeMusicStyleConfig(config))
        if (ok) {
            log(
                "TX 0xF1 MusicStyleConfig: layout=${config.layoutMode} " +
                    "bold=${config.boldFont} controls=${config.showControls} header=${config.showHeader}",
            )
        }
        return ok
    }

    suspend fun sendReader(msg: OrangeProtocol.ReaderMessage): Boolean =
        sendOrangeBinary(OrangeProtocol.CHANNEL_APP, msg.encode())

    suspend fun sendClockSyncNow(): Boolean {
        val cal = Calendar.getInstance()
        // ISO weekday: Monday=1..Sunday=7 (matches Rust weekday u8)
        val dow = cal.get(Calendar.DAY_OF_WEEK)
        val weekday = if (dow == Calendar.SUNDAY) 7 else dow - 1
        val clock = OrangeProtocol.ClockSync(
            year = cal.get(Calendar.YEAR),
            month = cal.get(Calendar.MONTH) + 1,
            day = cal.get(Calendar.DAY_OF_MONTH),
            weekday = weekday,
            hour = cal.get(Calendar.HOUR_OF_DAY),
            minute = cal.get(Calendar.MINUTE),
            second = cal.get(Calendar.SECOND),
        )
        return sendSystem(OrangeProtocol.SystemMessage.Clock(clock))
    }

    suspend fun sendPhoneState(batteryPct: Int, charging: Boolean, screenOn: Boolean, rssiDbm: Int): Boolean =
        sendSystem(
            OrangeProtocol.SystemMessage.Phone(
                OrangeProtocol.PhoneState(
                    batteryPct = batteryPct.coerceIn(0, 100),
                    charging = charging,
                    screenOn = screenOn,
                    rssiDbm = rssiDbm.coerceIn(-128, 127),
                ),
            ),
        )

    suspend fun sendSettingsSync(settings: OrangeProtocol.SettingsSync): Boolean {
        val ok = sendSystem(OrangeProtocol.SystemMessage.Settings(settings))
        if (ok) {
            log(
                "TX 0x0F SettingsSync: wake=${settings.wakeMode} dist=${settings.distancePreset} " +
                    "bri=${settings.brightness}/255 (${OrangeProtocol.brightnessWireToPct(settings.brightness)}%) " +
                    "parallax=${settings.parallaxPct}% lightHome=${settings.lightHome} " +
                    "tap=${settings.tapSensitivity} angle=${settings.wakeAngleDeg}°",
            )
        }
        return ok
    }

    suspend fun sendHandoff(cmd: OrangeProtocol.HandoffCmd): Boolean {
        val ok = sendSystem(OrangeProtocol.SystemMessage.Handoff(cmd))
        if (ok) {
            log("TX 0x0F HandoffCmd: $cmd")
        }
        return ok
    }

    private suspend fun sendOrangeBinary(business: Int, payload: ByteArray): Boolean {
        if (!isConnected() || otaInProgress.get()) return false
        return runCatching {
            val frame = RnLinkProtocol.encodeFrame(
                sequence = nextSequence(),
                business = business,
                payload = payload,
                ack = false,
                flags = 0,
            )
            writeFrameBytes(frame)
            true
        }.onFailure {
            Log.w(LOG_TAG, "TX biz=0x%02X (%dB) failed: %s".format(business, payload.size, it.message))
        }.getOrDefault(false)
    }

    private fun nextSequence(): Int = sequence.incrementAndGet() and 0xFFFF

    private suspend fun writeFrameBytes(frameBytes: ByteArray) {
        writeMutex.withLock {
            val connection = gatt ?: throw IllegalStateException("Not connected")
            val tx = writeChar ?: throw IllegalStateException("Write characteristic unavailable")
            val writeType = if ((tx.properties and BluetoothGattCharacteristic.PROPERTY_WRITE_NO_RESPONSE) != 0) {
                BluetoothGattCharacteristic.WRITE_TYPE_NO_RESPONSE
            } else {
                BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT
            }

            var offset = 0
            while (offset < frameBytes.size) {
                val end = minOf(offset + chunkSize, frameBytes.size)
                val chunk = frameBytes.copyOfRange(offset, end)
                val deferred = CompletableDeferred<Int>()
                pendingWriteDeferred = deferred
                val started = writeCharacteristicCompat(connection, tx, chunk, writeType)
                if (!started) {
                    pendingWriteDeferred = null
                    throw IllegalStateException("writeCharacteristic failed at offset=$offset/${frameBytes.size}")
                }
                val status = try {
                    withTimeout(6_000) { deferred.await() }
                } finally {
                    pendingWriteDeferred = null
                }
                if (status != BluetoothGatt.GATT_SUCCESS) {
                    throw IllegalStateException("BLE write GATT error status=$status at offset=$offset")
                }
                offset = end
            }
        }
    }

    private fun writeCharacteristicCompat(
        connection: BluetoothGatt,
        characteristic: BluetoothGattCharacteristic,
        value: ByteArray,
        writeType: Int,
    ): Boolean {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            connection.writeCharacteristic(characteristic, value, writeType) == BluetoothStatusCodes.SUCCESS
        } else {
            @Suppress("DEPRECATION")
            characteristic.writeType = writeType
            @Suppress("DEPRECATION")
            characteristic.value = value
            @Suppress("DEPRECATION")
            connection.writeCharacteristic(characteristic)
        }
    }

    private fun writeDescriptorCompat(
        connection: BluetoothGatt,
        descriptor: BluetoothGattDescriptor,
        value: ByteArray,
    ): Boolean {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            connection.writeDescriptor(descriptor, value) == BluetoothStatusCodes.SUCCESS
        } else {
            @Suppress("DEPRECATION")
            descriptor.value = value
            @Suppress("DEPRECATION")
            connection.writeDescriptor(descriptor)
        }
    }

    private fun resolvePhoneId(): Pair<ByteArray, Boolean> {
        val pi = pairInfo
        if (pi != null && pi.isBound) {
            return pi.boundPhoneId.copyOf() to true
        }
        val androidId = runCatching {
            Settings.Secure.getString(context.contentResolver, Settings.Secure.ANDROID_ID)
        }.getOrNull()
        if (!androidId.isNullOrBlank() && androidId.length >= 12) {
            val hex12 = androidId.takeLast(12)
            val parsed = runCatching { RnLinkProtocol.hexToBytes(hex12) }.getOrNull()
            if (parsed != null && parsed.size == 6) {
                return parsed to false
            }
        }
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val saved = prefs.getString(KEY_FALLBACK_PHONE_ID, null)
        if (saved != null && saved.length == 12) {
            val parsed = runCatching { RnLinkProtocol.hexToBytes(saved) }.getOrNull()
            if (parsed != null && parsed.size == 6) return parsed to false
        }
        val generated = ByteArray(6).also { SecureRandom().nextBytes(it) }
        prefs.edit().putString(KEY_FALLBACK_PHONE_ID, generated.toHexString()).apply()
        return generated to false
    }

    private fun drainControlChannel() {
        while (controlChannel.tryReceive().isSuccess) { /* discard stale */ }
    }

    private fun drainOtaChannel() {
        while (otaChannel.tryReceive().isSuccess) { /* discard stale */ }
    }

    private fun drainDiagChannel() {
        while (diagChannel.tryReceive().isSuccess) { /* discard stale */ }
    }

    private suspend fun awaitControlTag(expectedTag: Int, timeoutMs: Long = 15_000): ByteArray =
        withTimeout(timeoutMs) {
            while (true) {
                val (tag, value) = controlChannel.receive()
                if (tag == expectedTag) return@withTimeout value
                log("Ignoring 0x10 tag=$tag while waiting for cmd $expectedTag")
            }
            @Suppress("UNREACHABLE_CODE")
            ByteArray(0)
        }

    /**
     * Perform OpenRayneo Guest Registration (`0x10` cmd 17 -> cmd 24 -> cmd 25).
     */
    suspend fun ensureGuestRegistered(): GuestAuthResult {
        guestAuth?.let { return it }
        check(isConnected()) { "Not connected to glasses" }

        val (phoneId, isRebind) = resolvePhoneId()
        log("Starting Guest Registration (phoneId=${phoneId.toHexString()}, mode=${if (isRebind) "rebind(2)" else "guest(1)"})...")
        drainControlChannel()

        val cmd17Fields = RnLinkProtocol.buildGuestCmd17Fields(
            phoneId = phoneId,
            deviceName = "RayNeoOrange OS",
            manufacturer = Build.MANUFACTURER ?: "Android",
            model = Build.MODEL ?: "Phone",
            isRebind = isRebind,
        )
        val cmd17Frame = RnLinkProtocol.encodeControlFrame(nextSequence(), RnLinkProtocol.CTRL_CMD_DEVICE_INFO, cmd17Fields)
        writeFrameBytes(cmd17Frame)
        log("TX 0x10 cmd=17 (${cmd17Frame.size}B)")

        val cmd17Payload = awaitControlTag(RnLinkProtocol.CTRL_CMD_DEVICE_INFO, timeoutMs = 15_000)
        val info = RnLinkProtocol.decodeTlvMap(cmd17Payload)
        val summary = formatTlvSummary(info)
        log("RX 0x10 cmd=17 reply: $summary")

        val replyGlassesId = info[17]
        val pi = pairInfo
        val glassesId = when {
            pi != null && replyGlassesId != null -> {
                if (!replyGlassesId.contentEquals(pi.glassesId)) {
                    throw IllegalStateException(
                        "RNLink identity mismatch: cmd17=${RnLinkProtocol.formatMacAddress(replyGlassesId)} != PAIR_INFO=${pi.glassesMac}",
                    )
                }
                pi.glassesId
            }
            pi != null -> pi.glassesId
            replyGlassesId != null && replyGlassesId.size == 6 -> replyGlassesId
            else -> throw IllegalStateException("cmd 17 reply missing 6-byte glasses identity (tag 17)")
        }
        val glassesMac = RnLinkProtocol.formatMacAddress(glassesId)

        if (RnLinkProtocol.isAccountBound(info)) {
            val detail = "Account-bound registration detected (ECDH tag 25/26 present). " +
                "Guest mode requires an unbound device or official companion."
            logWarn(detail)
            return GuestAuthResult.AccountBound(
                glassesMac = glassesMac,
                detail = detail,
                cmd17Summary = summary,
            )
        }

        val challenge = ByteArray(4).also { SecureRandom().nextBytes(it) }
        val proof = RnLinkProtocol.computeGuestProof(challenge, phoneId, glassesId)
        val cmd24Frame = RnLinkProtocol.encodeControlFrame(
            nextSequence(),
            RnLinkProtocol.CTRL_CMD_AUTH_CHALLENGE,
            listOf(16 to challenge, 17 to proof),
        )
        writeFrameBytes(cmd24Frame)
        log("TX 0x10 cmd=24 challenge=${challenge.toHexString()} (${cmd24Frame.size}B)")

        val cmd25Payload = awaitControlTag(RnLinkProtocol.CTRL_CMD_AUTH_RESPONSE, timeoutMs = 15_000)
        val resp = RnLinkProtocol.decodeTlvMap(cmd25Payload)
        val peerChallenge = resp[16]
        val peerProof = resp[17]
        if (!RnLinkProtocol.verifyPeerProof(peerChallenge, peerProof, phoneId, glassesId)) {
            throw SecurityException(
                "RNLink peer SHA-256 proof mismatch (peer=${peerChallenge?.toHexString()}, proof=${peerProof?.toHexString()})",
            )
        }

        val result = GuestAuthResult.Authenticated(
            glassesMac = glassesMac,
            phoneIdHex = phoneId.toHexString(),
            isRebind = isRebind,
            cmd17Summary = summary,
        )
        guestAuth = result
        _connectedDevice.value = _connectedDevice.value?.copy(glassesMac = glassesMac)
        updateStatus(ConnectionState.AUTHENTICATED, "已认证 $connectedDeviceName ($glassesMac)")
        log("Guest Registration AUTHENTICATED! glassesMAC=$glassesMac peerChallenge=${peerChallenge?.toHexString()}")
        return result
    }

    private suspend fun sendOtaEnvelope(kind: Int, jsonText: String, binary: ByteArray = ByteArray(0)) {
        val env = RnLinkProtocol.encodeEnvelope(kind, jsonText, binary)
        val frame = RnLinkProtocol.encodeFrame(nextSequence(), RnLinkProtocol.BIZ_OTA, env)
        if (kind != 7) {
            log("TX 0x09 OTA kind=$kind json=$jsonText bin=${binary.size}B")
        }
        writeFrameBytes(frame)
    }

    private suspend fun queryOtaPreflight(kind: Int, meta: JSONObject, timeoutMs: Long = 12_000): RnLinkProtocol.Envelope {
        sendOtaEnvelope(kind, meta.toString())
        return withTimeout(timeoutMs) {
            while (true) {
                val env = otaChannel.receive()
                if (env.kind == kind) return@withTimeout env
                logWarn("Received unexpected 0x09 kind=${env.kind} while waiting for kind=$kind")
            }
            @Suppress("UNREACHABLE_CODE")
            throw IllegalStateException("Unreachable")
        }
    }

    suspend fun runReadOnlyPreflight(dryCheckSizeBytes: Int = 102_400): PreflightResult = opMutex.withLock {
        check(isConnected()) { "Not connected to glasses" }
        log("=== Running Read-Only Stock Preflight Probe (drySize=${dryCheckSizeBytes}B) ===")

        val auth = ensureGuestRegistered()
        if (auth is GuestAuthResult.AccountBound) {
            logWarn("Read-only preflight stopped after cmd 17 because glasses are account-bound.")
            return@withLock PreflightResult(authResult = auth)
        }

        drainOtaChannel()
        val raw = LinkedHashMap<Int, String>()

        val k1 = queryOtaPreflight(1, JSONObject())
        raw[1] = k1.jsonText ?: "{}"
        val osVersion = k1.jsonObjectOrNull()?.optString("OsVersion")?.takeIf { it.isNotBlank() }
        log("Preflight kind=1 OsVersion=$osVersion | raw=${raw[1]}")

        val k2 = queryOtaPreflight(2, JSONObject())
        raw[2] = k2.jsonText ?: "{}"
        val battery = k2.jsonObjectOrNull()?.let { if (it.has("BatteryLevel")) it.optInt("BatteryLevel", -1) else null }
        log("Preflight kind=2 BatteryLevel=$battery% | raw=${raw[2]}")

        val k3 = queryOtaPreflight(3, JSONObject().put("OtaSize", dryCheckSizeBytes))
        raw[3] = k3.jsonText ?: "{}"
        val storageOk = isJsonResultTruthy(k3.jsonObjectOrNull())
        log("Preflight kind=3 StorageCheck(${dryCheckSizeBytes}B)=$storageOk | raw=${raw[3]}")

        val k11 = queryOtaPreflight(11, JSONObject())
        raw[11] = k11.jsonText ?: "{}"
        val idleOk = isJsonResultTruthy(k11.jsonObjectOrNull())
        log("Preflight kind=11 Idle=$idleOk | raw=${raw[11]}")

        log("=== Read-Only Preflight COMPLETE: OS=$osVersion Bat=$battery% Storage=$storageOk Idle=$idleOk ===")
        PreflightResult(
            authResult = auth,
            osVersion = osVersion,
            batteryLevel = battery,
            storageOk = storageOk,
            idleOk = idleOk,
            rawResponses = raw,
        )
    }

    private suspend fun sendDiagEnvelope(kind: Int, meta: JSONObject = JSONObject()) {
        val env = RnLinkProtocol.encodeEnvelope(kind, meta)
        val frame = RnLinkProtocol.encodeFrame(nextSequence(), RnLinkProtocol.BIZ_ORANGE_DIAG, env)
        log("TX 0xF3 DIAG kind=$kind json=$meta")
        writeFrameBytes(frame)
    }

    private suspend fun queryDiag(kind: Int, meta: JSONObject = JSONObject(), timeoutMs: Long = 8_000): RnLinkProtocol.Envelope {
        drainDiagChannel()
        sendDiagEnvelope(kind, meta)
        return withTimeout(timeoutMs) {
            while (true) {
                val env = diagChannel.receive()
                if (env.kind == kind) return@withTimeout env
                log("Ignoring 0xF3 kind=${env.kind} while waiting for kind=$kind")
            }
            @Suppress("UNREACHABLE_CODE")
            throw IllegalStateException("Unreachable")
        }
    }

    suspend fun queryBootRecord(): String = opMutex.withLock {
        check(isConnected()) { "Not connected to glasses" }
        log("=== 0xF3 Query Boot Record (kind=3) ===")
        val env = queryDiag(3, JSONObject())
        val text = env.jsonText ?: "{}"
        log("BootRecord: $text")
        text
    }

    suspend fun fetchRamLog(): String = opMutex.withLock {
        check(isConnected()) { "Not connected to glasses" }
        log("=== 0xF3 Fetch RAM Log (kind=4) ===")
        val fullLog = StringBuilder()
        var from = 0
        var pages = 0

        while (pages < 256) {
            val env = queryDiag(4, JSONObject().put("from", from), timeoutMs = 8_000)
            val json = env.jsonObjectOrNull() ?: JSONObject()
            val chunkText = when {
                env.binary.isNotEmpty() -> String(env.binary, Charsets.UTF_8)
                json.has("data") -> json.optString("data", "")
                json.has("log") -> json.optString("log", "")
                json.has("text") -> json.optString("text", "")
                json.has("chunk") -> json.optString("chunk", "")
                else -> ""
            }
            if (chunkText.isNotEmpty()) {
                fullLog.append(chunkText)
            }
            pages++
            val more = isJsonFieldTruthy(json, "more")
            val nextOffset = json.optInt("next", -1)
            val byteStep = if (env.binary.isNotEmpty()) env.binary.size else chunkText.toByteArray(Charsets.UTF_8).size
            log("RAM log page #$pages: from=$from chunk=${byteStep}B next=$nextOffset more=$more")

            if (!more) break
            val advanced = if (nextOffset > from) nextOffset else from + byteStep
            if (advanced <= from) {
                logWarn("RAM log offset did not advance (from=$from); stopping loop")
                break
            }
            from = advanced
        }

        val assembled = fullLog.toString()
        log("=== RAM Log fetched ($pages page(s), ${assembled.length} chars) ===")
        if (assembled.isNotBlank()) {
            for (line in assembled.lines()) {
                log("[RAMLOG] $line")
            }
        }
        assembled
    }

    suspend fun queryBoardTelemetry(): String = opMutex.withLock {
        check(isConnected()) { "Not connected to glasses" }
        log("=== 0xF3 Query Board Telemetry (kind=5) ===")
        val env = queryDiag(5, JSONObject())
        val text = env.jsonText ?: "{}"
        log("BoardTelemetry: $text")
        text
    }

    suspend fun requestEndTrial(): String = opMutex.withLock {
        check(isConnected()) { "Not connected to glasses" }
        log("=== 0xF3 Request End Trial / Rollback (kind=6) ===")
        drainDiagChannel()
        sendDiagEnvelope(6, JSONObject().put("end", 1))
        val reply = try {
            withTimeoutOrNull(3_000) {
                while (true) {
                    val env = diagChannel.receive()
                    if (env.kind == 6) return@withTimeoutOrNull env
                }
                @Suppress("UNREACHABLE_CODE")
                null
            }
        } catch (_: Exception) {
            null
        }
        val summary = reply?.jsonText ?: "(no reply before rollback reset — expected)"
        log("End Trial sent -> $summary")
        summary
    }

    suspend fun pushFastRustOta(
        payloadFile: File,
        onProgress: (OtaProgress) -> Unit = {},
    ): String = opMutex.withLock {
        check(isConnected()) { "Not connected to glasses" }
        otaInProgress.set(true)
        try {
            val payload = SafeOtaValidator.validateFastRustPayload(payloadFile)
            val total = payload.bytes.size
            log(
                "=== Starting Fast Rust BLE OTA: %s (%d B, CRC32=0x%08X, SHA256=%s) ===".format(
                    payload.filePath,
                    total,
                    payload.crc32,
                    payload.sha256Hex.take(16),
                ),
            )

            onProgress(OtaProgress("Fast OTA: 正在认证...", 0, total, 0))
            val auth = ensureGuestRegistered()
            if (auth !is GuestAuthResult.Authenticated) {
                throw IllegalStateException("Fast OTA requires Guest Auth on RayNeoOrange")
            }

            gatt?.let { conn ->
                runCatching { conn.requestConnectionPriority(BluetoothGatt.CONNECTION_PRIORITY_HIGH) }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    runCatching {
                        conn.setPreferredPhy(
                            BluetoothDevice.PHY_LE_2M_MASK,
                            BluetoothDevice.PHY_LE_2M_MASK,
                            BluetoothDevice.PHY_OPTION_NO_PREFERRED,
                        )
                    }
                }
            }

            onProgress(OtaProgress("Fast OTA: 握手中...", 0, total, 0))
            val beginMeta = JSONObject()
                .put("size", total)
                .put("crc32", payload.crc32)
                .put("sha256", payload.sha256Hex)
            val beginRsp = queryDiag(10, beginMeta, timeoutMs = 8_000)
            val beginJson = beginRsp.jsonObjectOrNull() ?: JSONObject()
            if (!isJsonFieldTruthy(beginJson, "ok")) {
                throw IllegalStateException("Fast OTA Begin rejected: ${beginRsp.jsonText}")
            }
            val negotiatedChunk = beginJson.optInt("chunk", 200).coerceIn(64, maxOf(64, chunkSize - 38))
            val winSize = beginJson.optInt("win", 8).coerceIn(1, 16)
            log("Fast OTA Begin OK: chunk=${negotiatedChunk}B win=$winSize (mtuChunk=${chunkSize}B)")

            val t0 = System.currentTimeMillis()
            var offset = 0
            var chunksSent = 0
            var retries = 0
            var lastLoggedPct = -1
            drainDiagChannel()

            while (offset < total) {
                val burstStart = offset
                var sentInWin = 0
                while (sentInWin < winSize && offset < total) {
                    val len = minOf(negotiatedChunk, total - offset)
                    val isLastOfWin = (sentInWin + 1 == winSize) || (offset + len >= total)
                    val metaJson = if (isLastOfWin) "{\"o\":$offset,\"a\":1}" else "{\"o\":$offset}"
                    val slice = payload.bytes.copyOfRange(offset, offset + len)
                    val env = RnLinkProtocol.encodeEnvelope(11, metaJson, slice)
                    val frame = RnLinkProtocol.encodeFrame(
                        nextSequence(),
                        RnLinkProtocol.BIZ_ORANGE_DIAG,
                        env,
                        ack = false,
                        flags = 0,
                    )
                    writeFrameBytes(frame)
                    offset += len
                    chunksSent++
                    sentInWin++
                }

                val ackEnv = withTimeoutOrNull(4_000) {
                    while (true) {
                        val env = diagChannel.receive()
                        if (env.kind == 11) return@withTimeoutOrNull env
                    }
                    @Suppress("UNREACHABLE_CODE")
                    null
                }
                if (ackEnv == null) {
                    retries++
                    if (retries > 12) {
                        throw IllegalStateException("Fast OTA timed out waiting for window ACK at offset=$burstStart/$total")
                    }
                    logWarn("Fast OTA window ACK timeout at offset=$burstStart -> rewinding (retry $retries/12)")
                    offset = burstStart
                    drainDiagChannel()
                    continue
                }
                val ackJson = ackEnv.jsonObjectOrNull() ?: JSONObject()
                val ackOk = isJsonFieldTruthy(ackJson, "ok")
                val nextOff = ackJson.optInt("next", -1)
                if (nextOff < 0 || nextOff > total) {
                    throw IllegalStateException("Fast OTA invalid ACK: ${ackEnv.jsonText}")
                }
                if (!ackOk || nextOff < offset) {
                    retries++
                    if (retries > 20) {
                        throw IllegalStateException("Fast OTA too many packet retries ($retries) at offset=$nextOff/$total")
                    }
                    logWarn("Fast OTA rewind $offset -> $nextOff (ok=$ackOk, retry $retries/20)")
                    offset = nextOff
                    drainDiagChannel()
                    continue
                }
                offset = nextOff
                drainDiagChannel()

                val elapsedSec = maxOf(0.05, (System.currentTimeMillis() - t0) / 1000.0)
                val speedKbps = (offset / 1024.0) / elapsedSec
                val pct = ((offset.toLong() * 100L) / total).toInt().coerceIn(0, 100)
                if (pct / 20 > lastLoggedPct / 20 || offset == total) {
                    lastLoggedPct = pct
                    log("FAST_OTA_PROGRESS %d%% (%d/%d B, %.1f KB/s)".format(pct, offset, total, speedKbps))
                }
                onProgress(OtaProgress("Fast Rust OTA 传输中...", offset, total, chunksSent, speedKbps, 0))
            }

            onProgress(OtaProgress("Fast OTA: 校验并写入 NOR...", total, total, chunksSent))
            val commitRsp = queryDiag(12, JSONObject().put("commit", 1), timeoutMs = 10_000)
            val commitJson = commitRsp.jsonObjectOrNull() ?: JSONObject()
            if (!isJsonFieldTruthy(commitJson, "ok")) {
                throw IllegalStateException("Fast OTA Commit rejected: ${commitRsp.jsonText}")
            }
            val elapsedSec = maxOf(0.05, (System.currentTimeMillis() - t0) / 1000.0)
            val avgKbps = (total / 1024.0) / elapsedSec
            val msg = "Fast Rust OTA committed! bytes=$total chunks=$chunksSent retries=$retries elapsed=%.2fs avg=%.1fKB/s".format(
                elapsedSec,
                avgKbps,
            )
            log("=== $msg ===")
            onProgress(OtaProgress("Fast OTA 完成，眼镜正在重启", total, total, chunksSent, avgKbps, 0))
            msg
        } finally {
            otaInProgress.set(false)
        }
    }

    suspend fun pushApOnlyTrialOta(
        folder: File,
        safetyUnlocked: Boolean,
        onProgress: (OtaProgress) -> Unit = {},
    ): String = opMutex.withLock {
        require(safetyUnlocked) { "Safety gate blocked: two-step UI unlock switch is not armed!" }
        check(isConnected()) { "Not connected to glasses" }
        otaInProgress.set(true)
        try {
            log("=== Starting Safe AP-Only Trial OTA from ${folder.absolutePath} ===")
            val report = SafeOtaValidator.validateFolder(folder)
            log(report.formatMultiline())
            val bundle = report.bundle
                ?: throw SecurityException("OTA HARD SAFETY GATE BLOCKED: ${report.failureSummary()}")

            onProgress(OtaProgress("认证中...", 0, bundle.apBytes.size, 0))
            val auth = ensureGuestRegistered()
            if (auth !is GuestAuthResult.Authenticated) {
                throw IllegalStateException("Cannot push OTA: glasses are account-bound (Guest Auth required)")
            }

            drainOtaChannel()

            onProgress(OtaProgress("Preflight: OS 版本检查...", 0, bundle.apBytes.size, 0))
            val k1 = queryOtaPreflight(1, JSONObject())
            val osVersion = k1.jsonObjectOrNull()?.optString("OsVersion")?.takeIf { it.isNotBlank() }
                ?: throw IllegalStateException("OTA preflight kind=1 missing OsVersion (${k1.jsonText})")
            log("OTA Preflight OS Version: $osVersion (dualMux10813=${bundle.isDualPayloadMux10813})")
            if (osVersion.contains("1.0.8") && !bundle.isDualPayloadMux10813) {
                throw SecurityException(
                    "OTA HARD SAFETY GATE BLOCKED: Target runs $osVersion whose Recovery removed post-boot rollback! " +
                        "Only a verified Dual-Payload 1.0.8.13 OrangeBootMux bundle may be flashed.",
                )
            }

            onProgress(OtaProgress("Preflight: 电量检查...", 0, bundle.apBytes.size, 0))
            val k2 = queryOtaPreflight(2, JSONObject())
            val battery = k2.jsonObjectOrNull()?.optInt("BatteryLevel", -1) ?: -1
            if (battery < SafeOtaValidator.MIN_BATTERY_LEVEL) {
                throw SecurityException(
                    "OTA SAFETY GATE BLOCKED: BatteryLevel=$battery% < ${SafeOtaValidator.MIN_BATTERY_LEVEL}%",
                )
            }
            log("OTA Preflight Battery OK: $battery%")

            onProgress(OtaProgress("Preflight: 存储空间检查...", 0, bundle.apBytes.size, 0))
            val k3 = queryOtaPreflight(3, JSONObject().put("OtaSize", bundle.apBytes.size))
            if (!isJsonResultTruthy(k3.jsonObjectOrNull())) {
                throw IllegalStateException("OTA preflight storage check failed: ${k3.jsonText}")
            }
            log("OTA Preflight Storage OK (${bundle.apBytes.size}B)")

            onProgress(OtaProgress("Preflight: 等待眼镜空闲...", 0, bundle.apBytes.size, 0))
            var idle = false
            for (attempt in 1..15) {
                val k11 = queryOtaPreflight(11, JSONObject())
                if (isJsonResultTruthy(k11.jsonObjectOrNull())) {
                    idle = true
                    break
                }
                log("Glasses busy (idle attempt $attempt/15), waiting 1s...")
                delay(1_000)
            }
            if (!idle) {
                throw IllegalStateException("OTA SAFETY GATE BLOCKED: Glasses did not become idle")
            }
            log("OTA Preflight Idle OK — entering Mode 2 transfer")

            gatt?.let { conn ->
                runCatching { conn.requestConnectionPriority(BluetoothGatt.CONNECTION_PRIORITY_HIGH) }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    runCatching {
                        conn.setPreferredPhy(
                            BluetoothDevice.PHY_LE_2M_MASK,
                            BluetoothDevice.PHY_LE_2M_MASK,
                            BluetoothDevice.PHY_OPTION_NO_PREFERRED,
                        )
                    }
                }
            }

            onProgress(OtaProgress("进入 OTA Mode 2...", 0, bundle.apBytes.size, 0))
            sendOtaEnvelope(4, JSONObject().put("Mode", 2).toString())

            val transferStartMs = System.currentTimeMillis()
            var offeredBytes = 0
            var chunksSent = 0
            var lastLoggedPct = -1
            var completionMessage: String? = null
            while (completionMessage == null) {
                val incoming = try {
                    withTimeout(30_000) { otaChannel.receive() }
                } catch (e: TimeoutCancellationException) {
                    throw IllegalStateException("Timed out waiting for glasses OTA request (sent $offeredBytes/${bundle.apBytes.size}B)", e)
                }
                val meta = incoming.jsonObjectOrNull() ?: JSONObject()

                when (incoming.kind) {
                    5 -> {
                        val reply = JSONObject().put("OtaVersion", osVersion)
                        sendOtaEnvelope(5, reply.toString())
                        onProgress(OtaProgress("已发送 OtaVersion ($osVersion)", offeredBytes, bundle.apBytes.size, chunksSent))
                    }
                    6 -> {
                        sendOtaEnvelope(6, bundle.manifestArray.toString())
                        onProgress(OtaProgress("已发送 AP-only OtaFileInfo.json", offeredBytes, bundle.apBytes.size, chunksSent))
                    }
                    7 -> {
                        val reqName = meta.optString("Name", "")
                        val start = meta.optInt("Start", -1)
                        val size = meta.optInt("Size", -1)
                        if (reqName != SafeOtaValidator.ALLOWED_AP_FILENAME ||
                            start < 0 ||
                            size <= 0 ||
                            size > SafeOtaValidator.MAX_CHUNK_SIZE ||
                            start + size > bundle.apBytes.size
                        ) {
                            throw SecurityException("Rejected invalid OTA chunk request from glasses: $meta")
                        }
                        val slice = bundle.apBytes.copyOfRange(start, start + size)
                        sendOtaEnvelope(7, incoming.jsonText ?: meta.toString(), slice)
                        offeredBytes += size
                        chunksSent++
                        val elapsedSec = maxOf(0.05, (System.currentTimeMillis() - transferStartMs) / 1000.0)
                        val speedKbps = (offeredBytes / 1024.0) / elapsedSec
                        val remainBytes = maxOf(0, bundle.apBytes.size - offeredBytes)
                        val etaSec = if (speedKbps > 0.1) ((remainBytes / 1024.0) / speedKbps).toInt() else -1
                        val pct = ((offeredBytes.toLong() * 100L) / bundle.apBytes.size).toInt().coerceIn(0, 100)
                        if (chunksSent == 1 || pct / 5 > lastLoggedPct / 5 || start + size == bundle.apBytes.size) {
                            lastLoggedPct = pct
                            log(
                                "OTA_PROGRESS %d%% (%d/%d B, chunk #%d, %.1f KB/s, ETA %ds)".format(
                                    pct,
                                    offeredBytes,
                                    bundle.apBytes.size,
                                    chunksSent,
                                    speedKbps,
                                    maxOf(0, etaSec),
                                ),
                            )
                        }
                        onProgress(OtaProgress("传输 nuttx_ap.bin...", offeredBytes, bundle.apBytes.size, chunksSent, speedKbps, etaSec))
                    }
                    8 -> {
                        val pct = meta.optInt("Progress", -1)
                        if (pct % 10 == 0 || pct >= 99) {
                            log("Glasses OTA progress (kind=8): $pct%")
                        }
                    }
                    9 -> {
                        val elapsedSec = maxOf(0.1, (System.currentTimeMillis() - transferStartMs) / 1000.0)
                        val avgKbps = (offeredBytes / 1024.0) / elapsedSec
                        val msg = "OTA install requested by glasses! bytes=$offeredBytes chunks=$chunksSent elapsed=%.1fs avg=%.1fKB/s".format(elapsedSec, avgKbps)
                        log("=== $msg ===")
                        onProgress(OtaProgress("眼镜正在安装固件", bundle.apBytes.size, bundle.apBytes.size, chunksSent, avgKbps, 0))
                        completionMessage = msg
                    }
                    10 -> {
                        throw IllegalStateException("Glasses rejected OTA (kind=10): ${incoming.jsonText}")
                    }
                    else -> {
                        logWarn("Ignoring unexpected OTA kind=${incoming.kind} during transfer: ${incoming.jsonText}")
                    }
                }
            }
            completionMessage
        } finally {
            otaInProgress.set(false)
        }
    }

    private fun isJsonResultTruthy(obj: JSONObject?): Boolean = isJsonFieldTruthy(obj, "Result")

    private fun isJsonFieldTruthy(obj: JSONObject?, key: String): Boolean {
        if (obj == null || !obj.has(key)) return false
        val value = obj.opt(key)
        return when (value) {
            is Boolean -> value
            is Number -> value.toInt() != 0
            is String -> value.equals("true", ignoreCase = true) || value == "1"
            else -> false
        }
    }

    private fun formatTlvSummary(tlvs: Map<Int, ByteArray>): String =
        tlvs.entries.joinToString(", ") { (tag, bytes) ->
            val printable = bytes.isNotEmpty() && bytes.all { b -> val c = b.toInt() and 0xFF; c in 0x20..0x7E }
            if (printable && bytes.size >= 3) {
                "t$tag=\"${String(bytes, Charsets.US_ASCII)}\""
            } else {
                "t$tag=${bytes.toHexString()}"
            }
        }
}
