package com.rayneoorange.os.ota

import com.rayneoorange.os.protocol.ParsedBootStatus
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class GithubOtaManagerTest {

    @Test
    fun parseManifest_readsAllArtifactsAndChecksums() {
        val raw = """
            {
              "version": "0.1.0",
              "tag": "v0.1.0",
              "publishedAt": "2026-12-20T18:30:00Z",
              "changelog": "Initial release",
              "minMuxVersion": 1,
              "fastPayload": {
                "fileName": "orange-payload.bin",
                "url": "https://github.com/std-microblock/RayNeoOrange/releases/download/v0.1.0/orange-payload.bin",
                "size": 473424,
                "crc32": "0x1234ABCD",
                "sha256": "deadbeef"
              },
              "dualBundle": {
                "fileName": "nuttx_ap.bin",
                "url": "https://github.com/std-microblock/RayNeoOrange/releases/download/v0.1.0/nuttx_ap.bin",
                "size": 10895360,
                "md5": "0123456789abcdef0123456789abcdef",
                "otaInfoUrl": "https://github.com/std-microblock/RayNeoOrange/releases/download/v0.1.0/OtaFileInfo.json"
              },
              "companionApk": {
                "fileName": "RayNeoOrange-companion.apk",
                "url": "https://github.com/std-microblock/RayNeoOrange/releases/download/v0.1.0/RayNeoOrange-companion.apk",
                "size": 12345678,
                "sha256": "cafebabe"
              }
            }
        """.trimIndent()

        val m = ReleaseManifestParser.parse(raw)
        assertEquals("0.1.0", m.version)
        assertEquals("v0.1.0", m.tag)
        assertEquals(1, m.minMuxVersion)
        assertNotNull(m.fastPayload)
        assertEquals(473424L, m.fastPayload!!.size)
        assertEquals(0x1234ABCDL, m.fastPayload!!.crc32)
        assertNotNull(m.dualBundle)
        assertEquals(10895360L, m.dualBundle!!.size)
        assertNotNull(m.companionApk)
    }

    @Test
    fun versionComparator_comparesSemverCorrectly() {
        assertTrue(OtaVersionComparator.isNewer("0.1.0", "0.1.1"))
        assertTrue(OtaVersionComparator.isNewer("RayNeoOrange 0.1.0", "v0.2.0"))
        assertFalse(OtaVersionComparator.isNewer("0.2.0-orange-os", "0.1.0"))
        assertFalse(OtaVersionComparator.isNewer("v0.1.0", "0.1.0"))
        assertTrue(OtaVersionComparator.isNewer(null, "0.1.0"))
        assertTrue(OtaVersionComparator.isNewer("dev-build", "0.1.0"))
    }

    @Test
    fun mirrorUrl_prefixesGithubUrlsOnly() {
        val url = "https://github.com/std-microblock/RayNeoOrange/releases/latest/download/manifest.json"
        assertEquals(url, ReleaseManifestParser.applyMirror(url, ""))
        assertEquals(
            "https://ghfast.top/$url",
            ReleaseManifestParser.applyMirror(url, "https://ghfast.top"),
        )
        assertEquals(
            "https://example.com/file.bin",
            ReleaseManifestParser.applyMirror("https://example.com/file.bin", "https://ghfast.top/"),
        )
    }

    @Test
    fun osDetector_distinguishesOrangeVsStock() {
        val boot = ParsedBootStatus(
            os = "RayNeoOrange 0.1.0",
            profile = "UNLIMITED",
            mpu = true,
            fastOta = true,
            analog = "OK",
            nowBoot = 5,
            nowStage = 9,
            lastReason = 0,
        )
        assertEquals(GlassesOsKind.RAYNEO_ORANGE, GlassesOsDetector.classify("RayNeo X3", boot, null))
        assertEquals(GlassesOsKind.RAYNEO_ORANGE, GlassesOsDetector.classify("RayNeoOrange", null, null))
        assertEquals(GlassesOsKind.STOCK_STRIX, GlassesOsDetector.classify("RayNeo X3", null, "1.0.8.13"))
        assertEquals(GlassesOsKind.UNKNOWN, GlassesOsDetector.classify(null, null, null))
    }
}
