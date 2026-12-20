package com.rayneoorange.os.reader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class BookshelfRepositoryTest {

    private fun sampleBook(
        url: String,
        name: String,
        chapterIndex: Int = 0,
        chapterPos: Int = 0,
        chapterTitle: String = "第一章",
        durChapterTime: Long = 1_000L,
        totalChapters: Int = 20,
    ): LegadoBook = LegadoBook(
        bookUrl = url,
        name = name,
        author = "作者",
        durChapterIndex = chapterIndex,
        durChapterPos = chapterPos,
        durChapterTitle = chapterTitle,
        durChapterTime = durChapterTime,
        totalChapterNum = totalChapters,
    )

    @Test
    fun resolveTargetBookAndActiveTitleFollowLegadoPriority() {
        val older = sampleBook("https://src/old", "旧书", durChapterTime = 1_000L)
        val latest = sampleBook("https://src/latest", "诡秘之主", durChapterTime = 5_000L)
        val explicit = sampleBook("https://src/explicit", "三体", durChapterTime = 2_000L)
        val shelf = listOf(older, explicit, latest)

        // Explicit book always wins
        assertEquals(explicit, BookshelfRepository.resolveTargetBook(shelf, explicitBook = explicit, activeBookUrl = older.bookUrl))

        // Active URL wins when no explicit book is passed
        assertEquals(older, BookshelfRepository.resolveTargetBook(shelf, explicitBook = null, activeBookUrl = older.bookUrl))
        assertEquals("旧书", BookshelfRepository.resolveActiveBookTitle(shelf, activeBookUrl = older.bookUrl))

        // Most recently read Legado book is chosen by default
        assertEquals(latest, BookshelfRepository.resolveTargetBook(shelf, explicitBook = null, activeBookUrl = null))
        assertEquals("诡秘之主", BookshelfRepository.resolveActiveBookTitle(shelf, activeBookUrl = null))

        // Empty shelf returns null cleanly (no offline TXT fallback)
        assertNull(BookshelfRepository.resolveTargetBook(emptyList()))
        assertNull(BookshelfRepository.resolveActiveBookTitle(emptyList(), activeBookUrl = null))
    }

    @Test
    fun applyProgressToBookshelfUpdatesOnlyTargetLegadoBook() {
        val bookA = sampleBook("https://src/a", "凡人修仙传", chapterIndex = 1, chapterPos = 20, chapterTitle = "第二章", durChapterTime = 1_000L)
        val bookB = sampleBook("https://src/b", "雪中悍刀行", chapterIndex = 4, chapterPos = 88, chapterTitle = "第五章", durChapterTime = 2_000L)

        val updated = BookshelfRepository.applyProgressToBookshelf(
            books = listOf(bookA, bookB),
            bookUrl = bookA.bookUrl,
            resolved = LegadoResolvedPosition(
                chapterIndex = 2,
                utf16Pos = 156,
                chapterTitle = "第三章 启程",
            ),
            nowMs = 9_999L,
        )

        val updatedA = updated.first { it.bookUrl == bookA.bookUrl }
        val untouchedB = updated.first { it.bookUrl == bookB.bookUrl }
        assertEquals(2, updatedA.durChapterIndex)
        assertEquals(156, updatedA.durChapterPos)
        assertEquals("第三章 启程", updatedA.durChapterTitle)
        assertEquals(9_999L, updatedA.durChapterTime)
        assertEquals(bookB, untouchedB)
    }

    @Test
    fun legadoStreamBufferHandlesPureLegadoMultiChapterChunkingAndResolution() {
        val book = sampleBook(
            url = "https://src/novel/99",
            name = "星海远征",
            chapterIndex = 0,
            chapterPos = 10,
            chapterTitle = "第一章 轨道",
            totalChapters = 3,
        )
        val chapters = listOf(
            LegadoChapter(0, "第一章 轨道"),
            LegadoChapter(1, "第二章 跃迁"),
            LegadoChapter(2, "第三章 抵达"),
        )
        val stream = LegadoStreamBuffer(LegadoBridge.legadoBookId(book.bookUrl), book, chapters)
        stream.appendChapter(0, "第一章 轨道", "清晨的波导镜片映出微光，远处的星舰正在缓缓离开泊位。")
        stream.appendChapter(1, "第二章 跃迁", "引擎点火的瞬间，整片星域化作无数细长的翡翠色流光。")

        assertEquals(2, stream.loadedChapterCount)
        assertEquals(1, stream.lastLoadedChapterIndex)
        assertTrue(stream.hasNextChapterAfter(1))

        val startOff = stream.computeInitialStartOffset(book.durChapterPos)
        val (aligned, text) = stream.readUtf8SafeSlice(startOff)
        assertEquals(startOff, aligned)
        assertTrue(text.isNotEmpty())

        val resolved = stream.resolvePosition(aligned)
        assertEquals(0, resolved.chapterIndex)
        assertEquals(10, resolved.utf16Pos)
        assertEquals("第一章 轨道", resolved.chapterTitle)
    }
}
