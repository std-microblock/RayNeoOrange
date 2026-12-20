package com.rayneoorange.os

import com.rayneoorange.os.reader.LegadoBook
import com.rayneoorange.os.reader.LegadoBridge
import com.rayneoorange.os.reader.LegadoChapter
import com.rayneoorange.os.reader.LegadoStreamBuffer
import com.rayneoorange.os.root.RootPowerController
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class LegadoBridgeTest {

    @Test
    fun utf16AndUtf8CoordinateConversionRoundtripsAcrossAsciiCjkAndEmojiSurrogates() {
        // ASCII ('A'=1B/1u16), 2-byte ('é'=2B/1u16), 3-byte CJK ('汉'=3B/1u16, '字'=3B/1u16),
        // 4-byte emoji surrogate pair ('😀'=4B/2u16, '🚀'=4B/2u16), ASCII ('!'=1B/1u16)
        val sample = "Aé汉字😀🚀!"
        val rawUtf8 = sample.toByteArray(Charsets.UTF_8)
        assertEquals(1 + 2 + 3 + 3 + 4 + 4 + 1, rawUtf8.size)
        assertEquals(1 + 1 + 1 + 1 + 2 + 2 + 1, sample.length)

        // Exact expected boundary pairs: (utf16Pos, utf8ByteOffset)
        val expectedBoundaries = listOf(
            0 to 0,   // before 'A'
            1 to 1,   // before 'é'
            2 to 3,   // before '汉'
            3 to 6,   // before '字'
            4 to 9,   // before '😀' (high surrogate at 4, low surrogate at 5)
            6 to 13,  // before '🚀' (high surrogate at 6, low surrogate at 7)
            8 to 17,  // before '!'
            9 to 18,  // end of string
        )
        for ((u16, u8) in expectedBoundaries) {
            assertEquals("utf16->utf8 mismatch at u16=$u16", u8, LegadoBridge.utf16PosToUtf8Offset(sample, u16))
            assertEquals("utf8->utf16 mismatch at u8=$u8", u16, LegadoBridge.utf8OffsetToUtf16Pos(sample, u8))
        }

        // Mid-surrogate-pair UTF-16 indices (5 is inside '😀', 7 is inside '🚀') clamp cleanly to char start.
        assertEquals(9, LegadoBridge.utf16PosToUtf8Offset(sample, 5))
        assertEquals(13, LegadoBridge.utf16PosToUtf8Offset(sample, 7))

        // Mid-codepoint UTF-8 byte offsets clamp cleanly down to the start of the code point.
        assertEquals(1, LegadoBridge.utf8OffsetToUtf16Pos(sample, 2))   // mid 'é' -> start of 'é' (u16=1)
        assertEquals(2, LegadoBridge.utf8OffsetToUtf16Pos(sample, 4))   // mid '汉' -> start of '汉' (u16=2)
        assertEquals(2, LegadoBridge.utf8OffsetToUtf16Pos(sample, 5))   // mid '汉' -> start of '汉' (u16=2)
        assertEquals(4, LegadoBridge.utf8OffsetToUtf16Pos(sample, 10))  // mid '😀' -> start of '😀' (u16=4)
        assertEquals(4, LegadoBridge.utf8OffsetToUtf16Pos(sample, 11))  // mid '😀' -> start of '😀' (u16=4)
        assertEquals(4, LegadoBridge.utf8OffsetToUtf16Pos(sample, 12))  // mid '😀' -> start of '😀' (u16=4)
        assertEquals(6, LegadoBridge.utf8OffsetToUtf16Pos(sample, 14))  // mid '🚀' -> start of '🚀' (u16=6)
        assertEquals(6, LegadoBridge.utf8OffsetToUtf16Pos(sample, 16))  // mid '🚀' -> start of '🚀' (u16=6)

        // Every UTF-8 offset in 0..rawUtf8.size maps to a valid UTF-16 boundary whose UTF-8 offset <= input.
        for (byteOff in 0..rawUtf8.size) {
            val u16 = LegadoBridge.utf8OffsetToUtf16Pos(sample, byteOff)
            val backUtf8 = LegadoBridge.utf16PosToUtf8Offset(sample, u16)
            assertTrue("Clamped byte offset must not exceed $byteOff (got $backUtf8)", backUtf8 <= byteOff)
            if (backUtf8 < rawUtf8.size) {
                assertNotEquals(
                    "Offset $backUtf8 must not be a UTF-8 continuation byte",
                    0x80,
                    rawUtf8[backUtf8].toInt() and 0xC0,
                )
            }
        }

        // Negative, empty, and past-end bounds clamping
        assertEquals(0, LegadoBridge.utf16PosToUtf8Offset("", 5))
        assertEquals(0, LegadoBridge.utf8OffsetToUtf16Pos("", 5))
        assertEquals(0, LegadoBridge.utf16PosToUtf8Offset(sample, -10))
        assertEquals(0, LegadoBridge.utf8OffsetToUtf16Pos(sample, -10))
        assertEquals(rawUtf8.size, LegadoBridge.utf16PosToUtf8Offset(sample, 999))
        assertEquals(sample.length, LegadoBridge.utf8OffsetToUtf16Pos(sample, 999))
    }

    @Test
    fun parseBookshelfReturnDataSortsByDurChapterTimeDescAndFiltersNonTextTypes() {
        val json = """
            {
              "isSuccess": true,
              "errorMsg": "",
              "data": [
                {
                  "bookUrl": "https://src/old-text",
                  "name": "旧小说",
                  "author": "甲",
                  "durChapterIndex": 3,
                  "durChapterPos": 120,
                  "durChapterTitle": "第四章",
                  "durChapterTime": 1000,
                  "totalChapterNum": 100,
                  "origin": "https://src",
                  "originName": "测试源",
                  "charset": null,
                  "type": 8
                },
                {
                  "bookUrl": "https://src/manga",
                  "name": "测试漫画",
                  "author": "漫",
                  "durChapterIndex": 1,
                  "durChapterPos": 0,
                  "durChapterTitle": "第1话",
                  "durChapterTime": 9999,
                  "totalChapterNum": 50,
                  "type": 64
                },
                {
                  "bookUrl": "file:///local/manga.cbz",
                  "name": "本地漫画",
                  "author": "漫2",
                  "durChapterIndex": 0,
                  "durChapterPos": 0,
                  "durChapterTime": 9500,
                  "totalChapterNum": 10,
                  "type": 320
                },
                {
                  "bookUrl": "https://src/audio",
                  "name": "有声书",
                  "author": "播",
                  "durChapterIndex": 0,
                  "durChapterPos": 0,
                  "durChapterTime": 9000,
                  "totalChapterNum": 20,
                  "type": 32
                },
                {
                  "bookUrl": "https://src/video",
                  "name": "视频书",
                  "author": "视",
                  "durChapterIndex": 0,
                  "durChapterPos": 0,
                  "durChapterTime": 8500,
                  "totalChapterNum": 10,
                  "type": 4
                },
                {
                  "bookUrl": "/sdcard/Books/local.txt",
                  "name": "本地TXT",
                  "author": "乙",
                  "durChapterIndex": 12,
                  "durChapterPos": 456,
                  "durChapterTitle": null,
                  "durChapterTime": 5000,
                  "totalChapterNum": 200,
                  "origin": "loc_book",
                  "originName": "local.txt",
                  "charset": "GB18030",
                  "type": 264
                },
                {
                  "bookUrl": "https://src/latest-text",
                  "name": "正在读的小说",
                  "author": "丙",
                  "durChapterIndex": 88,
                  "durChapterPos": 789,
                  "durChapterTitle": "第八十九章 星海",
                  "durChapterTime": 8000,
                  "totalChapterNum": 500,
                  "type": 24
                }
              ]
            }
        """.trimIndent()

        val books = LegadoBridge.parseBookshelfReturnData(json)
        assertEquals(3, books.size)
        // Sorted by durChapterTime DESC
        assertEquals("https://src/latest-text", books[0].bookUrl)
        assertEquals("正在读的小说", books[0].name)
        assertEquals(88, books[0].durChapterIndex)
        assertEquals(789, books[0].durChapterPos)
        assertEquals("第八十九章 星海", books[0].durChapterTitle)

        assertEquals("/sdcard/Books/local.txt", books[1].bookUrl)
        assertEquals("GB18030", books[1].charset)
        // Explicit JSON null must NOT turn into literal "null"
        assertEquals("", books[1].durChapterTitle)

        assertEquals("https://src/old-text", books[2].bookUrl)
        assertEquals("UTF-8", books[2].charset)

        // Error / empty responses return empty list
        assertTrue(LegadoBridge.parseBookshelfReturnData("""{"isSuccess":false,"errorMsg":"还没有添加小说"}""").isEmpty())
        assertTrue(LegadoBridge.parseBookshelfReturnData("not json").isEmpty())
    }

    @Test
    fun parseChapterListAndContentReturnDataSupportPlainStringAndSemanticJsonFormats() {
        val tocJson = """
            {
              "isSuccess": true,
              "data": [
                {"index": 2, "title": "第三章 启航", "url": "https://src/c2"},
                {"index": 0, "title": "第一章 序幕", "url": "https://src/c0"},
                {"index": 1, "title": null, "url": "https://src/c1"}
              ]
            }
        """.trimIndent()
        val chapters = LegadoBridge.parseChapterListReturnData(tocJson)
        assertEquals(3, chapters.size)
        assertEquals(LegadoChapter(0, "第一章 序幕", "https://src/c0"), chapters[0])
        assertEquals(LegadoChapter(1, "第 2 章", "https://src/c1"), chapters[1])
        assertEquals(LegadoChapter(2, "第三章 启航", "https://src/c2"), chapters[2])
        assertTrue(LegadoBridge.parseChapterListReturnData("""{"isSuccess":false,"errorMsg":"err"}""").isEmpty())

        // 1. Plain string data (normalizes CRLF + BOM)
        val plainJson = """{"isSuccess":true,"data":"\uFEFF第一段内容。\r\n第二段内容。"}"""
        assertEquals("第一段内容。\n第二段内容。", LegadoBridge.parseContentReturnData(plainJson))

        // 2. Semantic JSON object with `semanticContent`
        val semanticFieldJson = """
            {
              "isSuccess": true,
              "data": {
                "title": "第一章",
                "semanticContent": "语义正文第一段。\r\n语义正文第二段。"
              }
            }
        """.trimIndent()
        assertEquals("语义正文第一段。\n语义正文第二段。", LegadoBridge.parseContentReturnData(semanticFieldJson))

        // 3. Semantic JSON object with `content`
        val contentFieldJson = """
            {
              "isSuccess": true,
              "data": {
                "content": "标准内容对象文本。"
              }
            }
        """.trimIndent()
        assertEquals("标准内容对象文本。", LegadoBridge.parseContentReturnData(contentFieldJson))

        // 4. Legado-MD3 ReaderWebChapter JSON object with `paragraphs`
        val md3SemanticJson = """
            {
              "isSuccess": true,
              "data": {
                "title": "第一章 轨外微光",
                "characterCount": 36,
                "paragraphs": [
                  {"html": "　　星光&amp;微尘 &lt;A&gt; &amp;lt;原样&quot;引语&quot;&#39;单&#39;", "start": 0, "endExclusive": 20},
                  {"html": "　　第二段<img src=\"https://img/a.png\"/>结尾&#x2014;续<br/>换行&nbsp;空格", "start": 21, "endExclusive": 36}
                ]
              }
            }
        """.trimIndent()
        assertEquals(
            "　　星光&微尘 <A> &lt;原样\"引语\"'单'\n　　第二段结尾—续\n换行 空格",
            LegadoBridge.parseContentReturnData(md3SemanticJson),
        )

        // Failure & empty cases
        assertNull(LegadoBridge.parseContentReturnData("""{"isSuccess":false,"errorMsg":"未找到"}"""))
        assertNull(LegadoBridge.parseContentReturnData("""{"isSuccess":true,"data":"   "}"""))
        assertNull(LegadoBridge.parseContentReturnData("invalid"))
    }

    @Test
    fun streamBufferMapsStartOffsetSlicesAndMultiChapterProgressLosslessly() {
        val book = LegadoBook(
            bookUrl = "https://example.com/novel/42",
            name = "星海漂流",
            author = "陈砚",
            durChapterIndex = 5,
            durChapterPos = 0,
            durChapterTitle = "第六章 轨道黎明",
            durChapterTime = 1700000000000L,
            totalChapterNum = 20,
        )
        val chapters = listOf(
            LegadoChapter(5, "第六章 轨道黎明", "c5"),
            LegadoChapter(6, "第七章 静默空间", "c6"),
        )
        val body5 = "第一段测试中文🚀与英文混合。\n第二段继续向深空航行，波导镜片微微发亮。"
        val body6 = "第七章的正文开始于黎明之前的最后一分钟。"

        val stream = LegadoStreamBuffer(LegadoBridge.legadoBookId(book.bookUrl), book, chapters)
        val seg5 = stream.appendChapter(5, "第六章 轨道黎明", body5)
        val seg6 = stream.appendChapter(6, "第七章 静默空间", body6)

        // durChapterPos = 0 starts at byte 0 so chapter header is shown
        assertEquals(0L, stream.computeInitialStartOffset(0))

        // Mid-chapter UTF-16 offset right after emoji surrogate pair ('🚀' occupies UTF-16 indices 7..8)
        val targetUtf16Pos = body5.indexOf("与英文")
        val startUtf8 = stream.computeInitialStartOffset(targetUtf16Pos)
        assertTrue(startUtf8 > seg5.bodyStartByteOffset)
        val roundtrip = stream.resolvePosition(startUtf8)
        assertEquals(5, roundtrip.chapterIndex)
        assertEquals(targetUtf16Pos, roundtrip.utf16Pos)
        assertEquals("第六章 轨道黎明", roundtrip.chapterTitle)

        // Check sliced text at startUtf8 actually begins with "与英文"
        val (aligned, slice) = stream.readUtf8SafeSlice(startUtf8, maxBytes = 64)
        assertEquals(startUtf8, aligned)
        assertTrue("Slice should start right at resumed position, got: $slice", slice.startsWith("与英文"))

        // Crossing into prefetched chapter 6 maps cleanly back to (chapterIndex=6, utf16Pos)
        val ch6Utf16 = body6.indexOf("黎明之前")
        val ch6StreamOff = seg6.bodyStartByteOffset + LegadoBridge.utf16PosToUtf8Offset(body6, ch6Utf16).toLong()
        val resolved6 = stream.resolvePosition(ch6StreamOff)
        assertEquals(6, resolved6.chapterIndex)
        assertEquals(ch6Utf16, resolved6.utf16Pos)
        assertEquals("第七章 静默空间", resolved6.chapterTitle)
    }

    @Test
    fun progressPayloadsSqlEscapingBookIdAndLegadoPackagesAreValid() {
        assertEquals(
            listOf(
                "io.legato.kazusa",
                "io.legato.kazusa.debug",
                "io.legado.app.release",
                "io.legado.app.debug",
                "io.legado.app",
                "io.legado.app.beta",
                "com.gedoor.monkeybook",
            ),
            RootPowerController.LEGADO_PACKAGES.toList(),
        )
        assertTrue(RootPowerController.isLegadoPackage("io.legato.kazusa"))
        assertTrue(RootPowerController.isLegadoPackage("io.legado.app.release"))
        assertFalse(RootPowerController.isLegadoPackage("com.tencent.mm"))

        val book = LegadoBook(
            bookUrl = "https://example.com/book?name=O'Reilly",
            name = "测试书籍",
            author = "作者",
            durChapterIndex = 10,
            durChapterPos = 321,
            durChapterTitle = "第11章 '引语'",
            durChapterTime = 1700000123456L,
            totalChapterNum = 50,
        )

        val id1 = LegadoBridge.legadoBookId(book.bookUrl)
        val id2 = LegadoBridge.legadoBookId(book.bookUrl)
        assertEquals(id1, id2)
        assertTrue("Legado bookId must stay in high u32 range (>= 0x80000000)", id1 >= 0x80000000L)
        assertTrue("Legado bookId must fit u32", id1 <= 0xFFFFFFFFL)
        assertFalse(LegadoBridge.isReadableTextBookType(64))
        assertFalse(LegadoBridge.isReadableTextBookType(32))
        assertFalse(LegadoBridge.isReadableTextBookType(4))
        assertTrue(LegadoBridge.isReadableTextBookType(8))
        assertTrue(LegadoBridge.isReadableTextBookType(264))

        val postJson = JSONObject(
            LegadoBridge.buildSaveProgressJson(
                book = book,
                chapterIndex = 10,
                utf16Pos = 321,
                chapterTitle = "第11章 '引语'",
                timeMs = 1700000123456L,
            ),
        )
        assertEquals(book.bookUrl, postJson.getString("url"))
        assertEquals("测试书籍", postJson.getString("name"))
        assertEquals("作者", postJson.getString("author"))
        assertEquals(10, postJson.getInt("durChapterIndex"))
        assertEquals(321, postJson.getInt("durChapterPos"))
        assertEquals(1700000123456L, postJson.getLong("durChapterTime"))
        assertEquals("第11章 '引语'", postJson.getString("durChapterTitle"))
    }

    @Test
    fun providerBookInsertPatchPreservesAllBookFieldsAndUpdatesProgress() {
        val shelfJson = """
            {
              "isSuccess": true,
              "data": [
                {
                  "bookUrl": "https://example.com/book/42",
                  "tocUrl": "https://example.com/book/42/toc",
                  "origin": "https://src.example.com",
                  "originName": "测试书源",
                  "name": "诡秘之主",
                  "author": "爱潜水的乌贼",
                  "durChapterIndex": 12,
                  "durChapterPos": 150,
                  "durChapterTitle": "第13章 旧进度",
                  "durChapterTime": 1700000000000,
                  "totalChapterNum": 1432,
                  "group": 4,
                  "type": 8,
                  "customIntro": "保留自定义简介"
                }
              ]
            }
        """.trimIndent()

        val parsed = LegadoBridge.parseBookshelfReturnData(shelfJson)
        assertEquals(1, parsed.size)
        assertNotNull(parsed[0].rawBookJson)

        val extracted = LegadoBridge.extractRawBookJsonFromShelf(shelfJson, "https://example.com/book/42")
        assertNotNull(extracted)

        val patched = LegadoBridge.patchBookJsonProgress(
            rawBookJson = extracted!!,
            chapterIndex = 13,
            utf16Pos = 987,
            chapterTitle = "第14章 新进度",
            timeMs = 1700000999999L,
        )
        assertNotNull(patched)
        val obj = JSONObject(patched!!)
        assertEquals("https://example.com/book/42", obj.getString("bookUrl"))
        assertEquals("https://example.com/book/42/toc", obj.getString("tocUrl"))
        assertEquals(4, obj.getInt("group"))
        assertEquals("保留自定义简介", obj.getString("customIntro"))
        assertEquals(13, obj.getInt("durChapterIndex"))
        assertEquals(987, obj.getInt("durChapterPos"))
        assertEquals("第14章 新进度", obj.getString("durChapterTitle"))
        assertEquals(1700000999999L, obj.getLong("durChapterTime"))
    }
}
