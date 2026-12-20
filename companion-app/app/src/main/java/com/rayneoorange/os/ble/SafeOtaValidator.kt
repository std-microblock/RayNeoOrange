package com.rayneoorange.os.ble

import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.security.MessageDigest
import java.util.zip.CRC32

/**
 * Hard safety gate validator for:
 * 1. Stock AP-only Trial OTA bundles (`OtaFileInfo.json` + `nuttx_ap.bin`)
 * 2. Fast Rust BLE OTA payloads (`orange-payload.bin`, ~167 KiB)
 */
object SafeOtaValidator {
    const val MANIFEST_FILENAME: String = "OtaFileInfo.json"
    const val ALLOWED_AP_FILENAME: String = "nuttx_ap.bin"
    const val REQUIRED_BURN_MODE: Int = 1
    const val MIN_BATTERY_LEVEL: Int = 50
    const val MAX_CHUNK_SIZE: Int = 51_200

    private const val BES_UNCOMMITTED_MAGIC: Long = 0xFFFFFFFFL
    private const val BES_V5_MAGIC: Long = 0x00050000L
    private const val BES_FOOTER_MAGIC: Long = 0xBE57341DL
    private const val BES_AP_UNCACHED_BASE: Long = 0x30190000L

    // Dual-Payload 1.0.8.13 OrangeBootMux + BTRD Fast-OTA invariants (required for Strix OS 1.0.8.x!)
    private const val DUAL_MUX_TOTAL_SIZE: Int = 0x00A64000 // 10,895,360 B (8 KiB sector isolated)
    private const val DUAL_MUX_ENTRY_OFF: Int = 0x64
    private const val DUAL_MUX_ENTRY_ADDR: Long = 0x10A90001L
    private const val DUAL_ORANGE_MAGIC_OFF: Int = 0x00902000
    private const val DUAL_ORANGE_MAGIC: Long = 0x4F524E47L // "ORNG"
    private const val DUAL_BTRD_MAGIC_OFF: Int = 0x009C0000
    private const val DUAL_BTRD_MAGIC: Long = 0x44525442L // "BTRD"
    private const val DUAL_LATCH_OFF: Int = 0x00A60000

    // Standalone Fast Rust BLE OTA payload invariants (`orange-payload.bin`, ~167 KiB)
    const val FAST_PAYLOAD_FILENAME: String = "orange-payload.bin"
    private const val FAST_PAYLOAD_MIN_SIZE: Int = 4096
    private const val FAST_PAYLOAD_MAX_SIZE: Int = 512 * 1024
    private const val FAST_PAYLOAD_TRAMPOLINE: Long = 0x10A92015L

    data class ValidatedFastPayload(
        val filePath: String,
        val bytes: ByteArray,
        val crc32: Long,
        val sha256Hex: String,
    )

    private const val REQUIRED_CHIP_MARKER: String = "CHIP=best1700"
    private const val REQUIRED_PROFILE_MARKER: String = "PROFILE=TRIAL"

    private val FORBIDDEN_NAMES = setOf(
        "nuttx_ota.bin",
        "nuttx_bth.bin",
        "nuttx_apc1.bin",
        "ota.bin",
        "bth.bin",
        "apc1.bin",
    )

    data class CheckResult(
        val name: String,
        val passed: Boolean,
        val detail: String,
    )

    data class ManifestEntry(
        val name: String,
        val size: Int,
        val md5: String,
        val burnMode: Int,
        val burnAddr: String,
    )

    data class ValidatedOtaBundle(
        val folderPath: String,
        val manifestArray: JSONArray,
        val entry: ManifestEntry,
        val apBytes: ByteArray,
        val buildInfoText: String,
        val isDualPayloadMux10813: Boolean = false,
    )

    data class ValidationReport(
        val valid: Boolean,
        val checks: List<CheckResult>,
        val bundle: ValidatedOtaBundle?,
    ) {
        fun failureSummary(): String =
            checks.filterNot { it.passed }.joinToString("; ") { "${it.name}: ${it.detail}" }

        fun formatMultiline(): String = buildString {
            appendLine(if (valid) "SAFETY GATE: PASS (AP-only TRIAL verified)" else "SAFETY GATE: BLOCKED")
            for (check in checks) {
                val mark = if (check.passed) "[OK]" else "[BLOCK]"
                appendLine("  $mark ${check.name}: ${check.detail}")
            }
        }.trimEnd()
    }

    fun validateFolder(folder: File): ValidationReport {
        val manifestFile = File(folder, MANIFEST_FILENAME)
        if (!folder.exists() || !folder.isDirectory) {
            return ValidationReport(
                valid = false,
                checks = listOf(CheckResult("Folder", false, "Directory not found: ${folder.absolutePath}")),
                bundle = null,
            )
        }
        if (!manifestFile.exists() || !manifestFile.isFile || !manifestFile.canRead()) {
            return ValidationReport(
                valid = false,
                checks = listOf(CheckResult("Manifest", false, "Cannot read ${manifestFile.absolutePath}")),
                bundle = null,
            )
        }
        val manifestText = runCatching { manifestFile.readText(Charsets.UTF_8) }.getOrElse { e ->
            return ValidationReport(
                valid = false,
                checks = listOf(CheckResult("Manifest", false, "Read error: ${e.message}")),
                bundle = null,
            )
        }
        return validateManifestAndBytes(
            folderPath = folder.absolutePath,
            manifestJson = manifestText,
            fileLoader = { fileName ->
                val f = File(folder, fileName)
                if (f.exists() && f.isFile && f.canRead()) f.readBytes() else null
            },
        )
    }

    fun validateManifestAndBytes(
        folderPath: String,
        manifestJson: String,
        fileLoader: (String) -> ByteArray?,
    ): ValidationReport {
        val checks = mutableListOf<CheckResult>()

        val manifestArray = runCatching { JSONArray(manifestJson) }.getOrElse { e ->
            checks += CheckResult("Manifest JSON", false, "Invalid JSON array: ${e.message}")
            return ValidationReport(false, checks, null)
        }
        checks += CheckResult("Manifest JSON", true, "Parsed ${manifestArray.length()} entry(ies)")

        if (manifestArray.length() != 1) {
            val names = (0 until manifestArray.length()).mapNotNull {
                manifestArray.optJSONObject(it)?.optString("Name")
            }
            checks += CheckResult(
                "AP-Only Count",
                false,
                "Expected exactly 1 entry ($ALLOWED_AP_FILENAME), found ${manifestArray.length()} ($names)",
            )
            return ValidationReport(false, checks, null)
        }

        val rowObj: JSONObject = manifestArray.optJSONObject(0) ?: run {
            checks += CheckResult("Manifest Entry", false, "Entry 0 is not a JSON object")
            return ValidationReport(false, checks, null)
        }

        val name = rowObj.optString("Name", "")
        val size = rowObj.optInt("Size", -1)
        val md5 = rowObj.optString("Md5", "")
        val burnMode = rowObj.optInt("BurnMode", -1)
        val burnAddr = rowObj.optString("BurnAddr", "0")

        val hasTraversal = name.contains('/') || name.contains('\\') || name.contains("..")
        val isForbidden = name.lowercase() in FORBIDDEN_NAMES
        if (hasTraversal || isForbidden || name != ALLOWED_AP_FILENAME) {
            checks += CheckResult(
                "Payload Filename",
                false,
                "REJECTED '$name' (only '$ALLOWED_AP_FILENAME' allowed; forbidden: $FORBIDDEN_NAMES)",
            )
            return ValidationReport(false, checks, null)
        }
        checks += CheckResult("Payload Filename", true, "Single entry '$name' (AP-only)")

        if (burnMode != REQUIRED_BURN_MODE) {
            checks += CheckResult(
                "BurnMode",
                false,
                "REJECTED BurnMode=$burnMode (only BurnMode=$REQUIRED_BURN_MODE allowed; BurnMode 2/3 forbidden)",
            )
            return ValidationReport(false, checks, null)
        }
        checks += CheckResult("BurnMode", true, "BurnMode=$burnMode (safe AP flash mode)")

        val apBytes = fileLoader(name) ?: run {
            checks += CheckResult("Payload File", false, "Cannot read $name in $folderPath")
            return ValidationReport(false, checks, null)
        }

        if (apBytes.size < 128) {
            checks += CheckResult("Payload Size", false, "Too small: ${apBytes.size} bytes (< 128)")
            return ValidationReport(false, checks, null)
        }
        if (size <= 0 || apBytes.size != size) {
            checks += CheckResult("Payload Size", false, "Actual ${apBytes.size} B != manifest Size $size B")
            return ValidationReport(false, checks, null)
        }
        checks += CheckResult("Payload Size", true, "${apBytes.size} bytes matches manifest")

        val actualMd5 = md5Hex(apBytes)
        if (md5.isBlank() || !actualMd5.equals(md5, ignoreCase = true)) {
            checks += CheckResult("Payload MD5", false, "Actual $actualMd5 != manifest $md5")
            return ValidationReport(false, checks, null)
        }
        checks += CheckResult("Payload MD5", true, actualMd5)

        val word0 = readU32Le(apBytes, 0)
        val word1 = readU32Le(apBytes, 4)
        val trampolineOk = apBytes[17] == 0x48.toByte() && apBytes[18] == 0x00.toByte() && apBytes[19] == 0x47.toByte()
        val headerOk = word0 == BES_UNCOMMITTED_MAGIC && word1 == BES_V5_MAGIC && trampolineOk
        checks += CheckResult(
            "BES v5 Header",
            headerOk,
            "w0=0x%08X w1=0x%08X trampoline=%s".format(word0, word1, if (trampolineOk) "OK" else "BAD"),
        )

        val infoPtr = readU32Le(apBytes, 12)
        val infoOffLong = infoPtr - BES_AP_UNCACHED_BASE
        var buildInfoText = ""
        val buildInfoOk: Boolean
        if (infoOffLong < 0 || infoOffLong >= (apBytes.size - 8)) {
            checks += CheckResult(
                "Build Info",
                false,
                "Invalid build_info ptr=0x%08X (offset=%d out of range)".format(infoPtr, infoOffLong),
            )
            buildInfoOk = false
        } else {
            val infoOff = infoOffLong.toInt()
            val tailBytes = apBytes.copyOfRange(infoOff, apBytes.size - 8)
            val nullIdx = tailBytes.indexOf(0.toByte())
            val infoSlice = if (nullIdx >= 0) tailBytes.copyOfRange(0, nullIdx) else tailBytes
            val tailAscii = String(tailBytes, Charsets.ISO_8859_1)
            buildInfoText = String(infoSlice, Charsets.ISO_8859_1).trim().replace("\n", " | ")
            val hasChip = tailAscii.contains(REQUIRED_CHIP_MARKER)
            val hasTrial = tailAscii.contains(REQUIRED_PROFILE_MARKER)
            buildInfoOk = hasChip && hasTrial
            checks += CheckResult(
                "Build Info (CHIP & TRIAL)",
                buildInfoOk,
                if (buildInfoOk) {
                    buildInfoText.take(160)
                } else {
                    "Missing marker(s): CHIP=$hasChip, TRIAL=$hasTrial | '$buildInfoText'"
                },
            )
        }

        val footerMagic = readU32Le(apBytes, apBytes.size - 8)
        val footerBase = readU32Le(apBytes, apBytes.size - 4)
        val footerOk = footerMagic == BES_FOOTER_MAGIC && footerBase == BES_AP_UNCACHED_BASE
        checks += CheckResult(
            "BES Footer",
            footerOk,
            "magic=0x%08X base=0x%08X".format(footerMagic, footerBase),
        )

        val isDualMux = apBytes.size == DUAL_MUX_TOTAL_SIZE &&
            readU32Le(apBytes, DUAL_MUX_ENTRY_OFF) == DUAL_MUX_ENTRY_ADDR &&
            readU32Le(apBytes, DUAL_ORANGE_MAGIC_OFF) == DUAL_ORANGE_MAGIC &&
            readU32Le(apBytes, DUAL_BTRD_MAGIC_OFF) == DUAL_BTRD_MAGIC &&
            readU32Le(apBytes, DUAL_LATCH_OFF) == BES_UNCOMMITTED_MAGIC
        checks += CheckResult(
            "1.0.8.13 Dual-Payload Mux",
            true,
            if (isDualMux) {
                "VERIFIED (Stock 1.0.8.13 + OrangeBootMux@0x10A90000 + ORNG@0x10A92000 + BTRD@0x30B50000 + ARMED latch@0x30BF0000)"
            } else {
                "Standalone image (permitted ONLY on legacy <=1.0.7.22 Recovery; blocked on 1.0.8.x)"
            },
        )

        val allPassed = checks.all { it.passed } && buildInfoOk
        val bundle = if (allPassed) {
            ValidatedOtaBundle(
                folderPath = folderPath,
                manifestArray = manifestArray,
                entry = ManifestEntry(name, size, actualMd5, burnMode, burnAddr),
                apBytes = apBytes,
                buildInfoText = buildInfoText,
                isDualPayloadMux10813 = isDualMux,
            )
        } else {
            null
        }
        return ValidationReport(allPassed, checks, bundle)
    }

    fun validateFastRustPayload(file: File): ValidatedFastPayload {
        require(file.exists() && file.isFile && file.canRead()) {
            "Fast OTA payload not found: ${file.absolutePath}"
        }
        val bytes = file.readBytes()
        require(bytes.size in FAST_PAYLOAD_MIN_SIZE..FAST_PAYLOAD_MAX_SIZE && (bytes.size and 3) == 0) {
            "Invalid Fast OTA payload size: ${bytes.size} B (expected 4 KiB..512 KiB, 4B aligned)"
        }
        val magic = readU32Le(bytes, 0)
        require(magic == DUAL_ORANGE_MAGIC) {
            "Invalid Fast OTA magic: 0x%08X (expected 'ORNG')".format(magic)
        }
        val hdrLen = readU32Le(bytes, 8)
        require(hdrLen == bytes.size.toLong()) {
            "Fast OTA header length $hdrLen != actual ${bytes.size}"
        }
        val tramp = readU32Le(bytes, 0x64)
        require(tramp == FAST_PAYLOAD_TRAMPOLINE) {
            "Fast OTA trampoline 0x%08X != 0x%08X".format(tramp, FAST_PAYLOAD_TRAMPOLINE)
        }
        val expectedCrc = readU32Le(bytes, 0x20)
        val crc = CRC32()
        crc.update(bytes, 0, 0x20)
        crc.update(bytes, 0x24, bytes.size - 0x24)
        val actualCrc = crc.value and 0xFFFFFFFFL
        require(actualCrc == expectedCrc) {
            "Fast OTA CRC-32 mismatch: actual=0x%08X expected=0x%08X".format(actualCrc, expectedCrc)
        }
        val sha256Hex = sha256Hex(bytes)
        return ValidatedFastPayload(file.absolutePath, bytes, actualCrc, sha256Hex)
    }

    fun md5Hex(bytes: ByteArray): String =
        MessageDigest.getInstance("MD5").digest(bytes).joinToString("") { "%02x".format(it.toInt() and 0xFF) }

    fun sha256Hex(bytes: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it.toInt() and 0xFF) }

    fun readU32Le(bytes: ByteArray, offset: Int): Long =
        (bytes[offset].toLong() and 0xFFL) or
            ((bytes[offset + 1].toLong() and 0xFFL) shl 8) or
            ((bytes[offset + 2].toLong() and 0xFFL) shl 16) or
            ((bytes[offset + 3].toLong() and 0xFFL) shl 24)
}
