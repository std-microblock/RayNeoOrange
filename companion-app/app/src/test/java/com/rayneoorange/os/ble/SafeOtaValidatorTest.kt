package com.rayneoorange.os.ble

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.ByteBuffer
import java.nio.ByteOrder

class SafeOtaValidatorTest {

    private fun buildValidTrialApImage(
        buildInfo: String = "\nCHIP=best1700\nSW_VER=RayNeoOrange-0.2.0\nPROFILE=TRIAL 300S\n\u0000",
        word0: Int = 0xFFFFFFFF.toInt(),
        word1: Int = 0x00050000,
        footerMagic: Int = 0xBE57341D.toInt(),
        footerBase: Int = 0x30190000,
    ): ByteArray {
        val infoOff = 0x80
        val infoBytes = buildInfo.toByteArray(Charsets.ISO_8859_1)
        val rawLen = ((infoOff + infoBytes.size + 15) / 16) * 16
        val buf = ByteBuffer.allocate(rawLen + 8).order(ByteOrder.LITTLE_ENDIAN)
        buf.putInt(0, word0)
        buf.putInt(4, word1)
        buf.putInt(8, 0)
        buf.putInt(12, 0x30190000 + infoOff)
        buf.put(16, 0x14)
        buf.put(17, 0x48)
        buf.put(18, 0x00)
        buf.put(19, 0x47)
        for (i in infoBytes.indices) {
            buf.put(infoOff + i, infoBytes[i])
        }
        buf.putInt(rawLen, footerMagic)
        buf.putInt(rawLen + 4, footerBase)
        return buf.array()
    }

    private fun manifestFor(
        name: String,
        bytes: ByteArray,
        burnMode: Int = 1,
        md5Override: String? = null,
    ): String = JSONArray().put(
        JSONObject()
            .put("Name", name)
            .put("Size", bytes.size)
            .put("Md5", md5Override ?: SafeOtaValidator.md5Hex(bytes))
            .put("BurnMode", burnMode)
            .put("BurnAddr", "0"),
    ).toString()

    @Test
    fun acceptsValidApOnlyTrialBundle() {
        val bin = buildValidTrialApImage()
        val manifest = manifestFor("nuttx_ap.bin", bin, burnMode = 1)
        val report = SafeOtaValidator.validateManifestAndBytes("/test", manifest) { bin }
        assertTrue(report.formatMultiline(), report.valid)
        assertNotNull(report.bundle)
    }

    @Test
    fun rejectsForbiddenPartitionsAndBadBurnModes() {
        val bin = buildValidTrialApImage()
        for (forbidden in listOf("nuttx_ota.bin", "nuttx_bth.bin", "nuttx_apc1.bin", "../nuttx_ap.bin")) {
            assertFalse(
                SafeOtaValidator.validateManifestAndBytes("/test", manifestFor(forbidden, bin, burnMode = 1)) { bin }.valid,
            )
        }
        for (mode in listOf(0, 2, 3)) {
            assertFalse(
                SafeOtaValidator.validateManifestAndBytes("/test", manifestFor("nuttx_ap.bin", bin, burnMode = mode)) { bin }.valid,
            )
        }
    }
}
