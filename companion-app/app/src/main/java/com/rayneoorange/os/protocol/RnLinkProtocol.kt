package com.rayneoorange.os.protocol

import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.security.MessageDigest
import java.util.UUID

/**
 * Bit-exact RNLink B81D framing, TLV, protobuf-lite envelope, and OpenRayneo Guest Registration
 * codec verified against `emulator/scripts/rnlink.py`, `emulator/scripts/ota_offer.py`, and
 * `RayNeoOrange/crates/orange-bt/src/rnlink.rs`.
 */
object RnLinkProtocol {
    val SERVICE_UUID: UUID = UUID.fromString("0000B81D-0000-1000-8000-00805F9B34FB")
    val CHAR_WRITE_UUID: UUID = UUID.fromString("EA8B70D5-2BD3-49AB-9C31-9C38B2C3C4F9")
    val CHAR_NOTIFY_UUID: UUID = UUID.fromString("7DB3E235-3608-41F3-A03C-955FCBD2EA4B")
    val CHAR_PAIR_INFO_UUID: UUID = UUID.fromString("EA8B60C5-2BD3-49AB-9C31-9D38B1C5C5F9")
    val CCCD_UUID: UUID = UUID.fromString("00002902-0000-1000-8000-00805F9B34FB")

    const val RAYNEO_MANUFACTURER_ID: Int = 0x5716

    const val BIZ_OTA: Int = 0x09
    const val BIZ_AUDIO: Int = 0x0D
    const val BIZ_RECORDER: Int = 0x0E
    const val BIZ_SYSTEM: Int = 0x0F
    const val BIZ_CONTROL: Int = 0x10
    const val BIZ_NOTIFICATION: Int = 0x15
    const val BIZ_PHONE_LENS_PAGE: Int = 0xF0
    const val BIZ_APP_DATA: Int = 0xF1
    const val BIZ_ORANGE_DIAG: Int = 0xF3

    const val CTRL_CMD_DEVICE_INFO: Int = 17
    const val CTRL_CMD_PAIR_STATE_A: Int = 22
    const val CTRL_CMD_PAIR_STATE_B: Int = 23
    const val CTRL_CMD_AUTH_CHALLENGE: Int = 24
    const val CTRL_CMD_AUTH_RESPONSE: Int = 25

    const val FLAG_ACK_REQUIRED: Int = 0x01

    private const val MAX_FRAME_BYTES: Int = 65_541 // 2 magic + 2 len + 65535 body + 2 crc
    private const val MAX_BUFFER_BYTES: Int = MAX_FRAME_BYTES * 2

    val OPENRAYNEO_GUEST_SALT: ByteArray = hexToBytes("0712c8ad27744195de5fa1ea6d025fb8")

    data class Frame(
        val isAck: Boolean,
        val sequence: Int,
        val flags: Int,
        val business: Int,
        val payload: ByteArray,
    ) {
        val requiresAck: Boolean
            get() = !isAck && ((flags and FLAG_ACK_REQUIRED) != 0)

        override fun equals(other: Any?): Boolean {
            if (this === other) return true
            if (other !is Frame) return false
            return isAck == other.isAck &&
                sequence == other.sequence &&
                flags == other.flags &&
                business == other.business &&
                payload.contentEquals(other.payload)
        }

        override fun hashCode(): Int {
            var result = isAck.hashCode()
            result = 31 * result + sequence
            result = 31 * result + flags
            result = 31 * result + business
            result = 31 * result + payload.contentHashCode()
            return result
        }
    }

    data class Envelope(
        val version: Int,
        val kind: Int,
        val jsonText: String?,
        val binary: ByteArray,
    ) {
        fun jsonObjectOrNull(): JSONObject? =
            jsonText?.trim()?.takeIf { it.startsWith("{") }?.let { runCatching { JSONObject(it) }.getOrNull() }

        fun jsonArrayOrNull(): JSONArray? =
            jsonText?.trim()?.takeIf { it.startsWith("[") }?.let { runCatching { JSONArray(it) }.getOrNull() }

        override fun equals(other: Any?): Boolean {
            if (this === other) return true
            if (other !is Envelope) return false
            return version == other.version &&
                kind == other.kind &&
                jsonText == other.jsonText &&
                binary.contentEquals(other.binary)
        }

        override fun hashCode(): Int {
            var result = version
            result = 31 * result + kind
            result = 31 * result + (jsonText?.hashCode() ?: 0)
            result = 31 * result + binary.contentHashCode()
            return result
        }
    }

    data class PairInfo(
        val glassesId: ByteArray,
        val pairState: Int,
        val boundPhoneId: ByteArray,
        val raw: ByteArray,
    ) {
        val isBound: Boolean get() = boundPhoneId.any { it != 0.toByte() }
        val glassesMac: String get() = formatMacAddress(glassesId)
        val boundPhoneHex: String get() = boundPhoneId.toHexString()

        override fun equals(other: Any?): Boolean {
            if (this === other) return true
            if (other !is PairInfo) return false
            return glassesId.contentEquals(other.glassesId) &&
                pairState == other.pairState &&
                boundPhoneId.contentEquals(other.boundPhoneId) &&
                raw.contentEquals(other.raw)
        }

        override fun hashCode(): Int {
            var result = glassesId.contentHashCode()
            result = 31 * result + pairState
            result = 31 * result + boundPhoneId.contentHashCode()
            result = 31 * result + raw.contentHashCode()
            return result
        }
    }

    /**
     * Compute CRC-16/XMODEM (poly 0x1021, init 0x0000, MSB-first, no final XOR),
     * bit-identical to Python `binascii.crc_hqx(bytes, init)`.
     */
    fun crc16Hqx(bytes: ByteArray, init: Int = 0): Int {
        var crc = init and 0xFFFF
        for (byte in bytes) {
            crc = crc xor ((byte.toInt() and 0xFF) shl 8)
            repeat(8) {
                crc = if ((crc and 0x8000) != 0) {
                    ((crc shl 1) xor 0x1021) and 0xFFFF
                } else {
                    (crc shl 1) and 0xFFFF
                }
            }
        }
        return crc
    }

    fun businessHeaderOffset(flags: Int): Int =
        3 + ((flags ushr 1) and 1) + ((flags ushr 5) and 7)

    fun encodeFrame(
        sequence: Int,
        business: Int,
        payload: ByteArray,
        ack: Boolean = false,
        flags: Int = 0,
    ): ByteArray {
        val extLen = ((flags ushr 1) and 1) + ((flags ushr 5) and 7)
        val bodyLen = 4 + extLen + payload.size
        require(bodyLen <= 0xFFFF) { "RNLink frame body too large: $bodyLen bytes" }

        val out = ByteArray(bodyLen + 6)
        if (ack) {
            out[0] = 0x55
            out[1] = 0xAA.toByte()
        } else {
            out[0] = 0xAA.toByte()
            out[1] = 0x55
        }
        out[2] = ((bodyLen ushr 8) and 0xFF).toByte()
        out[3] = (bodyLen and 0xFF).toByte()

        val seq = sequence and 0xFFFF
        out[4] = ((seq ushr 8) and 0xFF).toByte()
        out[5] = (seq and 0xFF).toByte()
        out[6] = (flags and 0xFF).toByte()
        // extLen bytes remain 0
        val bizIdx = 7 + extLen
        out[bizIdx] = (business and 0xFF).toByte()
        payload.copyInto(out, destinationOffset = bizIdx + 1)

        val body = out.copyOfRange(4, 4 + bodyLen)
        val crc = crc16Hqx(body, 0)
        out[4 + bodyLen] = ((crc ushr 8) and 0xFF).toByte()
        out[5 + bodyLen] = (crc and 0xFF).toByte()
        return out
    }

    fun encodeAck(frame: Frame): ByteArray =
        encodeFrame(frame.sequence, frame.business, ByteArray(0), ack = true, flags = 0)

    /** Encode single big-endian TLV (`tag: u8, len: u16 BE, value`). */
    fun encodeTlv(tag: Int, value: ByteArray): ByteArray {
        require(value.size <= 0xFFFF) { "TLV value too large: ${value.size}" }
        val out = ByteArray(3 + value.size)
        out[0] = (tag and 0xFF).toByte()
        out[1] = ((value.size ushr 8) and 0xFF).toByte()
        out[2] = (value.size and 0xFF).toByte()
        value.copyInto(out, destinationOffset = 3)
        return out
    }

    fun encodeTlvList(fields: List<Pair<Int, ByteArray>>): ByteArray {
        val stream = ByteArrayOutputStream()
        for ((tag, value) in fields) {
            stream.write(encodeTlv(tag, value))
        }
        return stream.toByteArray()
    }

    fun decodeTlvList(data: ByteArray): List<Pair<Int, ByteArray>> {
        val result = mutableListOf<Pair<Int, ByteArray>>()
        var offset = 0
        while (offset < data.size) {
            require(offset + 3 <= data.size) { "Truncated RNLink TLV header at offset $offset" }
            val tag = data[offset].toInt() and 0xFF
            val len = readU16Be(data, offset + 1)
            offset += 3
            require(offset + len <= data.size) {
                "Truncated RNLink TLV value for tag $tag (need $len, have ${data.size - offset})"
            }
            result += tag to data.copyOfRange(offset, offset + len)
            offset += len
        }
        return result
    }

    fun decodeTlvMap(data: ByteArray): Map<Int, ByteArray> {
        val map = LinkedHashMap<Int, ByteArray>()
        for ((tag, value) in decodeTlvList(data)) {
            map[tag] = value
        }
        return map
    }

    fun encodeControlFrame(sequence: Int, command: Int, values: List<Pair<Int, ByteArray>>): ByteArray {
        val inner = encodeTlvList(values)
        return encodeFrame(sequence, BIZ_CONTROL, encodeTlv(command, inner))
    }

    fun encodeVarint(value: Int): ByteArray {
        require(value >= 0) { "Varint value must be non-negative: $value" }
        var remaining = value
        val out = ByteArrayOutputStream(5)
        while (remaining >= 0x80) {
            out.write((remaining and 0x7F) or 0x80)
            remaining = remaining ushr 7
        }
        out.write(remaining)
        return out.toByteArray()
    }

    /**
     * Encode RNLink protobuf-lite envelope:
     * `0x08 0x01 0x10 <varint kind> 0x1A <varint json_len> <json> 0x22 <varint bin_len> <bin>`
     */
    fun encodeEnvelope(kind: Int, jsonText: String, binary: ByteArray = ByteArray(0)): ByteArray {
        val jsonBytes = jsonText.toByteArray(Charsets.UTF_8)
        val out = ByteArrayOutputStream(16 + jsonBytes.size + binary.size)
        out.write(0x08)
        out.write(0x01)
        out.write(0x10)
        out.write(encodeVarint(kind))
        out.write(0x1A)
        out.write(encodeVarint(jsonBytes.size))
        out.write(jsonBytes)
        out.write(0x22)
        out.write(encodeVarint(binary.size))
        if (binary.isNotEmpty()) {
            out.write(binary)
        }
        return out.toByteArray()
    }

    fun encodeEnvelope(kind: Int, json: JSONObject, binary: ByteArray = ByteArray(0)): ByteArray =
        encodeEnvelope(kind, json.toString(), binary)

    fun encodeEnvelope(kind: Int, json: JSONArray, binary: ByteArray = ByteArray(0)): ByteArray =
        encodeEnvelope(kind, json.toString(), binary)

    fun decodeEnvelope(payload: ByteArray): Envelope? {
        var cursor = 0
        fun readVarint(): Int? {
            var value = 0
            for (shift in 0..28 step 7) {
                if (cursor >= payload.size) return null
                val b = payload[cursor++].toInt() and 0xFF
                value = value or ((b and 0x7F) shl shift)
                if ((b and 0x80) == 0) return value
            }
            return null
        }

        var version = 1
        var kind = -1
        var jsonText: String? = null
        var binary = ByteArray(0)

        while (cursor < payload.size) {
            val tag = readVarint() ?: return null
            val fieldNum = tag ushr 3
            when (tag and 0x07) {
                0 -> {
                    val v = readVarint() ?: return null
                    when (fieldNum) {
                        1 -> version = v
                        2 -> kind = v
                    }
                }
                2 -> {
                    val len = readVarint() ?: return null
                    if (len < 0 || cursor + len > payload.size) return null
                    when (fieldNum) {
                        3 -> jsonText = String(payload, cursor, len, Charsets.UTF_8)
                        4 -> binary = payload.copyOfRange(cursor, cursor + len)
                    }
                    cursor += len
                }
                1 -> {
                    if (cursor + 8 > payload.size) return null
                    cursor += 8
                }
                5 -> {
                    if (cursor + 4 > payload.size) return null
                    cursor += 4
                }
                else -> return null
            }
        }
        if (kind < 0 && jsonText == null) return null
        return Envelope(version = version, kind = kind, jsonText = jsonText, binary = binary)
    }

    fun parsePairInfo(bytes: ByteArray): PairInfo? {
        if (bytes.size < 13) return null
        return PairInfo(
            glassesId = bytes.copyOfRange(0, 6),
            pairState = bytes[6].toInt() and 0xFF,
            boundPhoneId = bytes.copyOfRange(7, 13),
            raw = bytes.copyOf(),
        )
    }

    fun buildGuestCmd17Fields(
        phoneId: ByteArray,
        deviceName: String,
        manufacturer: String,
        model: String,
        isRebind: Boolean,
    ): List<Pair<Int, ByteArray>> {
        require(phoneId.size == 6) { "phoneId must be 6 bytes, got ${phoneId.size}" }
        return listOf(
            16 to byteArrayOf(0x01),
            17 to phoneId,
            18 to deviceName.toByteArray(Charsets.UTF_8),
            19 to byteArrayOf(0x02),
            22 to manufacturer.toByteArray(Charsets.UTF_8),
            23 to model.toByteArray(Charsets.UTF_8),
            27 to byteArrayOf(if (isRebind) 0x02 else 0x01),
        )
    }

    fun isAccountBound(cmd17Info: Map<Int, ByteArray>): Boolean {
        if (25 in cmd17Info) return true
        val tag26 = cmd17Info[26]
        return tag26 != null && tag26.isNotEmpty() && tag26.any { it != 0.toByte() }
    }

    fun computeGuestProof(challenge: ByteArray, phoneId: ByteArray, glassesId: ByteArray): ByteArray {
        require(challenge.size == 4) { "Challenge must be 4 bytes" }
        require(phoneId.size == 6) { "phoneId must be 6 bytes" }
        require(glassesId.size == 6) { "glassesId must be 6 bytes" }
        val md = MessageDigest.getInstance("SHA-256")
        md.update(challenge)
        md.update(phoneId)
        md.update(glassesId)
        md.update(OPENRAYNEO_GUEST_SALT)
        return md.digest()
    }

    fun verifyPeerProof(
        peerChallenge: ByteArray?,
        peerProof: ByteArray?,
        phoneId: ByteArray,
        glassesId: ByteArray,
    ): Boolean {
        if (peerChallenge == null || peerProof == null || peerChallenge.size != 4 || peerProof.size != 32) {
            return false
        }
        val expected = computeGuestProof(peerChallenge, phoneId, glassesId)
        return MessageDigest.isEqual(expected, peerProof)
    }

    /** Streaming reassembly buffer for fragmented BLE GATT notifications. */
    class StreamDecoder {
        private var pending = ByteArray(0)

        fun append(bytes: ByteArray): List<Frame> {
            if (bytes.isNotEmpty()) {
                val combined = ByteArray(pending.size + bytes.size)
                pending.copyInto(combined)
                bytes.copyInto(combined, destinationOffset = pending.size)
                pending = combined
            }
            val frames = mutableListOf<Frame>()
            while (pending.size >= 4) {
                val start = findMagicOffset(pending)
                if (start < 0) {
                    pending = byteArrayOf(pending.last())
                    break
                }
                if (start > 0) {
                    pending = pending.copyOfRange(start, pending.size)
                }
                if (pending.size < 4) break

                val bodyLen = readU16Be(pending, 2)
                if (bodyLen < 4 || (pending.size >= 7 && bodyLen <= businessHeaderOffset(pending[6].toInt() and 0xFF))) {
                    pending = pending.copyOfRange(1, pending.size)
                    continue
                }
                val totalLen = bodyLen + 6
                if (pending.size < totalLen) {
                    if (pending.size > MAX_FRAME_BYTES) {
                        pending = pending.copyOfRange(1, pending.size)
                        continue
                    }
                    break
                }

                val body = pending.copyOfRange(4, 4 + bodyLen)
                val expectedCrc = readU16Be(pending, 4 + bodyLen)
                if (crc16Hqx(body, 0) != expectedCrc) {
                    pending = pending.copyOfRange(1, pending.size)
                    continue
                }

                val flags = body[2].toInt() and 0xFF
                val bizOffset = businessHeaderOffset(flags)
                if (bizOffset >= body.size) {
                    pending = pending.copyOfRange(1, pending.size)
                    continue
                }

                val isAck = pending[0] == 0x55.toByte() && pending[1] == 0xAA.toByte()
                frames += Frame(
                    isAck = isAck,
                    sequence = readU16Be(body, 0),
                    flags = flags,
                    business = body[bizOffset].toInt() and 0xFF,
                    payload = body.copyOfRange(bizOffset + 1, body.size),
                )
                pending = pending.copyOfRange(totalLen, pending.size)
            }

            if (pending.size > MAX_BUFFER_BYTES) {
                pending = pending.copyOfRange(pending.size - MAX_FRAME_BYTES, pending.size)
            }
            return frames
        }

        fun reset() {
            pending = ByteArray(0)
        }

        private fun findMagicOffset(buf: ByteArray): Int {
            for (i in 0 until buf.size - 1) {
                val b0 = buf[i]
                val b1 = buf[i + 1]
                if ((b0 == 0xAA.toByte() && b1 == 0x55.toByte()) ||
                    (b0 == 0x55.toByte() && b1 == 0xAA.toByte())
                ) {
                    return i
                }
            }
            return -1
        }
    }

    fun readU16Be(bytes: ByteArray, offset: Int): Int =
        ((bytes[offset].toInt() and 0xFF) shl 8) or (bytes[offset + 1].toInt() and 0xFF)

    fun hexToBytes(hex: String): ByteArray {
        val clean = hex.replace(" ", "").replace(":", "").replace("-", "")
        require(clean.length % 2 == 0) { "Odd hex length: ${clean.length}" }
        return ByteArray(clean.length / 2) { i ->
            clean.substring(i * 2, i * 2 + 2).toInt(16).toByte()
        }
    }

    fun ByteArray.toHexString(separator: String = ""): String =
        joinToString(separator) { "%02x".format(it.toInt() and 0xFF) }

    fun formatMacAddress(bytes: ByteArray): String =
        bytes.joinToString(":") { "%02X".format(it.toInt() and 0xFF) }
}
