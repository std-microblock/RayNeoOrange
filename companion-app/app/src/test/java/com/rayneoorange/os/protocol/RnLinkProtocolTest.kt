package com.rayneoorange.os.protocol

import com.rayneoorange.os.protocol.RnLinkProtocol.toHexString
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RnLinkProtocolTest {

    @Test
    fun crc16HqxMatchesPythonStandardVector() {
        val crc = RnLinkProtocol.crc16Hqx("123456789".toByteArray(Charsets.US_ASCII), 0)
        assertEquals(0x31C3, crc)
    }

    @Test
    fun frameRoundTripAndFragmentedStreamReassembly() {
        val payload = RnLinkProtocol.encodeEnvelope(1, JSONObject().put("OsVersion", "Strix OS 1.0.8.13"))
        val dataFrame = RnLinkProtocol.encodeFrame(
            sequence = 0x0123,
            business = RnLinkProtocol.BIZ_OTA,
            payload = payload,
            ack = false,
            flags = RnLinkProtocol.FLAG_ACK_REQUIRED,
        )
        val ackFrame = RnLinkProtocol.encodeFrame(
            sequence = 0x0123,
            business = RnLinkProtocol.BIZ_OTA,
            payload = ByteArray(0),
            ack = true,
        )

        val stream = byteArrayOf(0x00, 0xFF.toByte(), 0xAA.toByte(), 0x00) + dataFrame + ackFrame
        val decoder = RnLinkProtocol.StreamDecoder()
        val decoded = mutableListOf<RnLinkProtocol.Frame>()
        var i = 0
        while (i < stream.size) {
            val end = minOf(i + 3, stream.size)
            decoded += decoder.append(stream.copyOfRange(i, end))
            i = end
        }

        assertEquals(2, decoded.size)
        val f0 = decoded[0]
        assertFalse(f0.isAck)
        assertTrue(f0.requiresAck)
        assertEquals(0x0123, f0.sequence)
        assertEquals(RnLinkProtocol.BIZ_OTA, f0.business)
        assertArrayEquals(payload, f0.payload)

        val env = RnLinkProtocol.decodeEnvelope(f0.payload)
        assertNotNull(env)
        assertEquals(1, env!!.version)
        assertEquals(1, env.kind)
        assertEquals("Strix OS 1.0.8.13", env.jsonObjectOrNull()?.getString("OsVersion"))

        val f1 = decoded[1]
        assertTrue(f1.isAck)
        assertFalse(f1.requiresAck)
    }

    @Test
    fun bitExactWireMatchAgainstRnlinkPy() {
        val otaFrame = RnLinkProtocol.encodeFrame(
            sequence = 0x0123,
            business = RnLinkProtocol.BIZ_OTA,
            payload = RnLinkProtocol.encodeEnvelope(1, JSONObject().put("OsVersion", "Strix OS 1.0.8.13")),
        )
        assertEquals(
            "aa55002d01230009080110011a217b224f7356657273696f6e223a225374726978204f5320312e302e382e3133227d2200d83d",
            otaFrame.toHexString(),
        )

        val phoneId = RnLinkProtocol.hexToBytes("112233445566")
        val glassesId = RnLinkProtocol.hexToBytes("aabbccddeeff")
        val challenge = RnLinkProtocol.hexToBytes("deadbeef")
        val proof = RnLinkProtocol.computeGuestProof(challenge, phoneId, glassesId)
        assertEquals(
            "00cfb14c37b09e7c1e878422ff4c6b41dd5a38991e891234b412782a099b3e3b",
            proof.toHexString(),
        )
        val ctrl24 = RnLinkProtocol.encodeControlFrame(
            sequence = 1,
            command = RnLinkProtocol.CTRL_CMD_AUTH_CHALLENGE,
            values = listOf(16 to challenge, 17 to proof),
        )
        assertEquals(
            "aa5500310001001018002a100004deadbeef11002000cfb14c37b09e7c1e878422ff4c6b41dd5a38991e891234b412782a099b3e3b8075",
            ctrl24.toHexString(),
        )
    }

    @Test
    fun envelopeSupportsJsonArrayAndBinaryPayload() {
        val rows = JSONArray().put(
            JSONObject()
                .put("Name", "nuttx_ap.bin")
                .put("Size", 1024)
                .put("BurnMode", 1),
        )
        val bin = ByteArray(256) { (it and 0xFF).toByte() }
        val encoded = RnLinkProtocol.encodeEnvelope(7, rows, bin)
        val decoded = RnLinkProtocol.decodeEnvelope(encoded)
        assertNotNull(decoded)
        assertEquals(7, decoded!!.kind)
        assertEquals(1, decoded.jsonArrayOrNull()?.length())
        assertArrayEquals(bin, decoded.binary)
    }
}
