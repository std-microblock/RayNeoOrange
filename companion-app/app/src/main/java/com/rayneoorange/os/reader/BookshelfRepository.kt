package com.rayneoorange.os.reader

import android.content.Context
import com.rayneoorange.os.ble.GlassesBleClient
import com.rayneoorange.os.protocol.OrangeProtocol
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * Pure Legado (`D:\legado-with-MD3` / upstream Legado) streaming & bidirectional progress engine
 * for RayNeoOrange Reader (`0xF1 / 0x03`).
 *
 * - Syncs bookshelf, TOC, and chapter bodies directly via [LegadoBridge] (WebService -> ContentProvider).
 * - Streams UTF-8 safe 360-byte chunks to glasses with automatic next-chapter prefetching.
 * - Debounces and writes glasses `ReaderProgress` back to Legado's `(durChapterIndex, durChapterPos)`.
 */
class BookshelfRepository(
    private val context: Context,
    private val bleClient: GlassesBleClient,
    private val scope: CoroutineScope,
    private val onProjectionStarted: () -> Unit = {},
    private val onLog: (String) -> Unit = {},
    private val legadoBridge: LegadoBridge = LegadoBridge(context, onLog = onLog),
) {
    companion object {
        private const val LEGADO_INITIAL_CHUNKS = 3
        private const val LEGADO_PREFETCH_REMAINING_BYTES = 1_500L
        private const val LEGADO_WRITEBACK_DEBOUNCE_MS = 2_500L

        /**
         * Selects the book to push: explicit target first, else currently active book if still on shelf,
         * else most recently read book on the Legado shelf.
         */
        fun resolveTargetBook(
            books: List<LegadoBook>,
            explicitBook: LegadoBook? = null,
            activeBookUrl: String? = null,
        ): LegadoBook? {
            if (explicitBook != null) return explicitBook
            if (!activeBookUrl.isNullOrBlank()) {
                books.firstOrNull { it.bookUrl == activeBookUrl }?.let { return it }
            }
            return books.maxByOrNull { it.durChapterTime } ?: books.firstOrNull()
        }

        fun resolveActiveBookTitle(
            books: List<LegadoBook>,
            activeBookUrl: String?,
        ): String? {
            if (!activeBookUrl.isNullOrBlank()) {
                books.firstOrNull { it.bookUrl == activeBookUrl }?.name?.takeIf { it.isNotBlank() }?.let { return it }
            }
            return (books.maxByOrNull { it.durChapterTime } ?: books.firstOrNull())?.name?.takeIf { it.isNotBlank() }
        }

        fun applyProgressToBookshelf(
            books: List<LegadoBook>,
            bookUrl: String,
            resolved: LegadoResolvedPosition,
            nowMs: Long,
        ): List<LegadoBook> = books.map { b ->
            if (b.bookUrl == bookUrl) {
                b.copy(
                    durChapterIndex = resolved.chapterIndex,
                    durChapterPos = resolved.utf16Pos,
                    durChapterTitle = resolved.chapterTitle,
                    durChapterTime = nowMs,
                )
            } else {
                b
            }
        }
    }

    private data class PendingLegadoWriteBack(
        val book: LegadoBook,
        val chapterIndex: Int,
        val utf16Pos: Int,
        val chapterTitle: String,
        val timestampMs: Long,
    )

    private val _legadoInstalledPkg = MutableStateFlow<String?>(null)
    val legadoInstalledPkg: StateFlow<String?> = _legadoInstalledPkg.asStateFlow()

    private val _legadoBooks = MutableStateFlow<List<LegadoBook>>(emptyList())
    val legadoBooks: StateFlow<List<LegadoBook>> = _legadoBooks.asStateFlow()

    private val _legadoSyncSource = MutableStateFlow(LegadoBridge.SYNC_SOURCE_NOT_INSTALLED)
    val legadoSyncSource: StateFlow<String> = _legadoSyncSource.asStateFlow()
    val legadoStatus: StateFlow<String> get() = legadoSyncSource

    private val _legadoSyncing = MutableStateFlow(false)
    val legadoSyncing: StateFlow<Boolean> = _legadoSyncing.asStateFlow()
    val isSyncing: StateFlow<Boolean> get() = legadoSyncing

    private val _activeLegadoBookUrl = MutableStateFlow<String?>(null)
    val activeLegadoBookUrl: StateFlow<String?> = _activeLegadoBookUrl.asStateFlow()

    private val _activeBookTitle = MutableStateFlow<String?>(null)
    val activeBookTitle: StateFlow<String?> = _activeBookTitle.asStateFlow()

    private val _lastProgress = MutableStateFlow<OrangeProtocol.ReaderProgress?>(null)
    val lastProgress: StateFlow<OrangeProtocol.ReaderProgress?> = _lastProgress.asStateFlow()

    private val _lastWriteBackStatus = MutableStateFlow<String?>(null)
    val lastWriteBackStatus: StateFlow<String?> = _lastWriteBackStatus.asStateFlow()

    private val legadoRefreshMutex = Mutex()
    private val legadoPrefetchMutex = Mutex()
    private val legadoWriteBackMutex = Mutex()

    @Volatile
    private var activeLegadoSession: LegadoStreamBuffer? = null
    @Volatile
    private var activeLegadoReachedEnd: Boolean = false
    @Volatile
    private var lastSentLegadoHeaderChapter: Int = -1

    private var lastWrittenBookUrl: String? = null
    private var lastWrittenChapterIndex: Int = -1
    private var lastWrittenUtf16Pos: Int = -1
    private var lastWriteBackMs: Long = 0L
    private var pendingLegadoWriteBack: PendingLegadoWriteBack? = null
    private var legadoWriteBackJob: Job? = null

    init {
        val initialPkg = legadoBridge.detectInstalledPackage()
        _legadoInstalledPkg.value = initialPkg
        if (initialPkg != null) {
            _legadoSyncSource.value = LegadoBridge.SYNC_SOURCE_EMPTY
        }

        scope.launch(Dispatchers.IO) {
            refreshLegadoBookshelf()
        }
        scope.launch(Dispatchers.IO) {
            bleClient.readerChunkRequests.collect { req ->
                handleChunkRequest(req.bookId, req.offset)
            }
        }
        scope.launch(Dispatchers.IO) {
            bleClient.readerProgressEvents.collect { prog ->
                handleLegadoProgress(prog)
            }
        }
    }

    suspend fun refreshLegadoBookshelf(): List<LegadoBook> = withContext(Dispatchers.IO) {
        legadoRefreshMutex.withLock {
            _legadoSyncing.value = true
            try {
                val res = legadoBridge.fetchBookshelf()
                _legadoInstalledPkg.value = res.installedPackage
                _legadoBooks.value = res.books
                _legadoSyncSource.value = res.sourceLabel
                if (_activeBookTitle.value.isNullOrBlank() || _activeLegadoBookUrl.value != null) {
                    _activeBookTitle.value = resolveActiveBookTitle(res.books, _activeLegadoBookUrl.value)
                }
                res.books
            } finally {
                _legadoSyncing.value = false
            }
        }
    }

    suspend fun pushLegadoBookToGlasses(book: LegadoBook? = null): Boolean = withContext(Dispatchers.IO) {
        flushPendingLegadoProgress()

        var target = resolveTargetBook(_legadoBooks.value, explicitBook = book, activeBookUrl = null)
        if (target == null) {
            refreshLegadoBookshelf()
            target = resolveTargetBook(_legadoBooks.value, explicitBook = book, activeBookUrl = null)
        }
        if (target == null) {
            onLog("[Legado] 书架为空或未检测到阅读，无法推送到眼镜")
            return@withContext false
        }

        val installedPkg = _legadoInstalledPkg.value ?: legadoBridge.detectInstalledPackage()
        val chapters = legadoBridge.fetchChapterList(target, installedPkg)
        val curIdx = target.durChapterIndex.coerceAtLeast(0)
        val curTitle = chapters.firstOrNull { it.index == curIdx }?.title?.ifBlank { null }
            ?: target.durChapterTitle.ifBlank { "第 ${curIdx + 1} 章" }

        val curBody = legadoBridge.fetchChapterContent(
            book = target,
            chapterIndex = curIdx,
            chapterTitle = curTitle,
            installedPkg = installedPkg,
        )
        if (curBody.isNullOrBlank()) {
            onLog("[WARN] 无法获取阅读章节正文: ${target.name} #${curIdx + 1} ($curTitle)")
            return@withContext false
        }

        val bookId = LegadoBridge.legadoBookId(target.bookUrl)
        val session = LegadoStreamBuffer(
            bookId = bookId,
            book = target,
            chapters = chapters,
        )
        session.appendChapter(curIdx, curTitle, curBody)

        // Prefetch durChapterIndex + 1 if available so chapter transitions are seamless.
        var reachedEnd = false
        val nextIdx = curIdx + 1
        if (session.hasNextChapterAfter(curIdx) || (target.totalChapterNum == 0 && chapters.isEmpty())) {
            val nextTitle = session.chapterTitleFor(nextIdx)
            val nextBody = runCatching {
                legadoBridge.fetchChapterContent(
                    book = target,
                    chapterIndex = nextIdx,
                    chapterTitle = nextTitle,
                    installedPkg = installedPkg,
                )
            }.getOrNull()
            if (!nextBody.isNullOrBlank()) {
                session.appendChapter(nextIdx, nextTitle, nextBody)
            } else if (!session.hasNextChapterAfter(curIdx)) {
                reachedEnd = true
            }
        } else {
            reachedEnd = true
        }

        val startOffset = session.computeInitialStartOffset(target.durChapterPos)
        val startPos = session.resolvePosition(startOffset)

        activeLegadoSession = session
        activeLegadoReachedEnd = reachedEnd
        lastSentLegadoHeaderChapter = startPos.chapterIndex
        _activeLegadoBookUrl.value = target.bookUrl
        _activeBookTitle.value = target.name
        val initPermille = if (session.totalBytes > 0L) {
            ((startOffset * 1000L) / session.totalBytes).toInt().coerceIn(0, 1000)
        } else {
            0
        }
        _lastProgress.value = OrangeProtocol.ReaderProgress(
            bookId = session.bookId,
            offset = startOffset,
            progressPermille = initPermille,
        )

        legadoWriteBackMutex.withLock {
            legadoWriteBackJob?.cancel()
            legadoWriteBackJob = null
            pendingLegadoWriteBack = null
            lastWrittenBookUrl = target.bookUrl
            lastWrittenChapterIndex = startPos.chapterIndex
            lastWrittenUtf16Pos = startPos.utf16Pos
            lastWriteBackMs = System.currentTimeMillis()
        }

        val meta = OrangeProtocol.BookMeta(
            bookId = session.bookId,
            totalBytes = session.totalBytes,
            curOffset = startOffset,
            title = OrangeProtocol.truncateUtf8(target.name, OrangeProtocol.MAX_READER_TITLE_BYTES),
            chapter = OrangeProtocol.truncateUtf8(startPos.chapterTitle, OrangeProtocol.MAX_READER_CHAPTER_BYTES),
        )
        onProjectionStarted()
        bleClient.sendHandoff(OrangeProtocol.HandoffCmd.START_READER)
        val okMeta = bleClient.sendReader(OrangeProtocol.ReaderMessage.Meta(meta))

        var cursor = startOffset
        var sentAnyChunk = false
        repeat(LEGADO_INITIAL_CHUNKS) {
            if (cursor >= session.totalBytes) return@repeat
            val (alignedOff, text) = session.readUtf8SafeSlice(cursor)
            if (text.isEmpty()) return@repeat
            val ok = bleClient.sendReader(
                OrangeProtocol.ReaderMessage.Chunk(
                    OrangeProtocol.BookTextChunk(
                        bookId = session.bookId,
                        offset = alignedOff,
                        text = text,
                    ),
                ),
            )
            if (ok) sentAnyChunk = true
            val nextCursor = alignedOff + text.toByteArray(Charsets.UTF_8).size.toLong()
            if (nextCursor <= cursor) return@repeat
            cursor = nextCursor
        }

        onLog(
            "[Legado] 推送书籍到眼镜: ${target.name} · ${startPos.chapterTitle} " +
                "@ utf16=${target.durChapterPos} -> utf8=$startOffset/${session.totalBytes}B " +
                "(chapters=${session.loadedChapterCount}, meta=$okMeta, chunk=$sentAnyChunk)",
        )
        okMeta && sentAnyChunk
    }

    suspend fun flushPendingLegadoProgress(): Boolean = withContext(Dispatchers.IO) {
        val toFlush = legadoWriteBackMutex.withLock {
            legadoWriteBackJob?.cancel()
            legadoWriteBackJob = null
            val pending = pendingLegadoWriteBack
            pendingLegadoWriteBack = null
            pending
        } ?: return@withContext false

        val alreadyWritten = legadoWriteBackMutex.withLock {
            lastWrittenBookUrl == toFlush.book.bookUrl &&
                lastWrittenChapterIndex == toFlush.chapterIndex &&
                lastWrittenUtf16Pos == toFlush.utf16Pos
        }
        if (alreadyWritten) return@withContext true

        val ok = legadoBridge.saveBookProgress(
            book = toFlush.book,
            chapterIndex = toFlush.chapterIndex,
            utf16Pos = toFlush.utf16Pos,
            chapterTitle = toFlush.chapterTitle,
            timeMs = toFlush.timestampMs,
            installedPkg = _legadoInstalledPkg.value,
        )
        legadoWriteBackMutex.withLock {
            lastWriteBackMs = System.currentTimeMillis()
            if (ok) {
                lastWrittenBookUrl = toFlush.book.bookUrl
                lastWrittenChapterIndex = toFlush.chapterIndex
                lastWrittenUtf16Pos = toFlush.utf16Pos
                _lastWriteBackStatus.value = "已回写第 ${toFlush.chapterIndex + 1} 章"
            } else {
                // Preserve unsynced progress if no newer update arrived so next pause/tick retries.
                if (pendingLegadoWriteBack == null) {
                    pendingLegadoWriteBack = toFlush
                }
                _lastWriteBackStatus.value = "进度回写失败（建议在阅读中开启 Web 服务）"
            }
        }
        ok
    }

    /**
     * Forces an immediate write-back of the current active glasses reading position to Legado.
     */
    suspend fun syncCurrentProgressNow(): Boolean = withContext(Dispatchers.IO) {
        val flushed = flushPendingLegadoProgress()
        if (flushed) return@withContext true
        val session = activeLegadoSession ?: return@withContext false
        val prog = _lastProgress.value?.takeIf { it.bookId == session.bookId } ?: return@withContext false
        val resolved = session.resolvePosition(prog.offset)
        val nowMs = System.currentTimeMillis()
        val ok = legadoBridge.saveBookProgress(
            book = session.book,
            chapterIndex = resolved.chapterIndex,
            utf16Pos = resolved.utf16Pos,
            chapterTitle = resolved.chapterTitle,
            timeMs = nowMs,
            installedPkg = _legadoInstalledPkg.value,
        )
        legadoWriteBackMutex.withLock {
            lastWriteBackMs = nowMs
            if (ok) {
                lastWrittenBookUrl = session.book.bookUrl
                lastWrittenChapterIndex = resolved.chapterIndex
                lastWrittenUtf16Pos = resolved.utf16Pos
                _lastWriteBackStatus.value = "已回写第 ${resolved.chapterIndex + 1} 章"
            } else {
                _lastWriteBackStatus.value = "进度回写失败（建议在阅读中开启 Web 服务）"
            }
        }
        ok
    }

    private suspend fun handleChunkRequest(bookId: Long, requestedOffset: Long) {
        val legadoSession = activeLegadoSession ?: return
        if (legadoSession.bookId != bookId) return
        handleLegadoChunkRequest(legadoSession, requestedOffset)
    }

    private suspend fun handleLegadoChunkRequest(session: LegadoStreamBuffer, requestedOffset: Long) {
        // If glasses already reached the exact tail of loaded chapters, load the next chapter first.
        if (requestedOffset >= session.totalBytes && !activeLegadoReachedEnd) {
            prefetchNextLegadoChapter(session, anchorOffset = requestedOffset.coerceAtMost(session.totalBytes))
        } else if (session.totalBytes - requestedOffset <= LEGADO_PREFETCH_REMAINING_BYTES && !activeLegadoReachedEnd) {
            scope.launch(Dispatchers.IO) {
                prefetchNextLegadoChapter(session, anchorOffset = requestedOffset)
            }
        }

        val (alignedOff, text) = session.readUtf8SafeSlice(requestedOffset)
        if (text.isNotEmpty()) {
            bleClient.sendReader(
                OrangeProtocol.ReaderMessage.Chunk(
                    OrangeProtocol.BookTextChunk(
                        bookId = session.bookId,
                        offset = alignedOff,
                        text = text,
                    ),
                ),
            )
        }

        val pos = session.resolvePosition(alignedOff)
        if (pos.chapterIndex != lastSentLegadoHeaderChapter) {
            lastSentLegadoHeaderChapter = pos.chapterIndex
            sendLegadoWindowMetaUpdate(session, pos.chapterTitle, alignedOff)
        }
    }

    private suspend fun prefetchNextLegadoChapter(session: LegadoStreamBuffer, anchorOffset: Long) {
        legadoPrefetchMutex.withLock {
            if (activeLegadoSession !== session || activeLegadoReachedEnd) return
            val lastIdx = session.lastLoadedChapterIndex
            if (!session.hasNextChapterAfter(lastIdx) &&
                (session.book.totalChapterNum > 0 || session.chapters.isNotEmpty())
            ) {
                activeLegadoReachedEnd = true
                return
            }
            val nextIdx = lastIdx + 1
            if (session.hasChapter(nextIdx)) return

            val nextTitle = session.chapterTitleFor(nextIdx)
            val nextBody = legadoBridge.fetchChapterContent(
                book = session.book,
                chapterIndex = nextIdx,
                chapterTitle = nextTitle,
                installedPkg = _legadoInstalledPkg.value,
            )
            if (nextBody.isNullOrBlank()) {
                activeLegadoReachedEnd = true
                return
            }
            session.appendChapter(nextIdx, nextTitle, nextBody)
            onLog("[Legado] 已自动预取下一章: ${session.book.name} #${nextIdx + 1} ($nextTitle), total=${session.totalBytes}B")
            val pos = session.resolvePosition(anchorOffset)
            sendLegadoWindowMetaUpdate(session, pos.chapterTitle, anchorOffset)
        }
    }

    private suspend fun sendLegadoWindowMetaUpdate(
        session: LegadoStreamBuffer,
        chapterTitle: String,
        anchorOffset: Long,
    ) {
        val meta = OrangeProtocol.BookMeta(
            bookId = session.bookId,
            totalBytes = session.totalBytes,
            curOffset = anchorOffset.coerceIn(0L, session.totalBytes),
            title = OrangeProtocol.truncateUtf8(session.book.name, OrangeProtocol.MAX_READER_TITLE_BYTES),
            chapter = OrangeProtocol.truncateUtf8(chapterTitle, OrangeProtocol.MAX_READER_CHAPTER_BYTES),
        )
        bleClient.sendReader(OrangeProtocol.ReaderMessage.Meta(meta))
    }

    private suspend fun handleLegadoProgress(prog: OrangeProtocol.ReaderProgress): Boolean {
        val session = activeLegadoSession ?: return false
        if (session.bookId != prog.bookId) return false

        _lastProgress.value = prog
        val nowMs = System.currentTimeMillis()
        val resolved = session.resolvePosition(prog.offset)

        // Reflect live chapter & UTF-16 position in Companion UI immediately.
        _legadoBooks.value = applyProgressToBookshelf(
            books = _legadoBooks.value,
            bookUrl = session.book.bookUrl,
            resolved = resolved,
            nowMs = nowMs,
        )

        if (resolved.chapterIndex != lastSentLegadoHeaderChapter) {
            lastSentLegadoHeaderChapter = resolved.chapterIndex
            sendLegadoWindowMetaUpdate(session, resolved.chapterTitle, prog.offset)
        }

        if (session.totalBytes - prog.offset <= LEGADO_PREFETCH_REMAINING_BYTES && !activeLegadoReachedEnd) {
            scope.launch(Dispatchers.IO) {
                prefetchNextLegadoChapter(session, anchorOffset = prog.offset)
            }
        }

        val shouldFlushImmediately = legadoWriteBackMutex.withLock {
            val posChanged = lastWrittenBookUrl != session.book.bookUrl ||
                lastWrittenChapterIndex != resolved.chapterIndex ||
                lastWrittenUtf16Pos != resolved.utf16Pos
            if (!posChanged) return@withLock false

            val chapterChanged = lastWrittenBookUrl == session.book.bookUrl &&
                lastWrittenChapterIndex >= 0 &&
                resolved.chapterIndex != lastWrittenChapterIndex

            pendingLegadoWriteBack = PendingLegadoWriteBack(
                book = session.book,
                chapterIndex = resolved.chapterIndex,
                utf16Pos = resolved.utf16Pos,
                chapterTitle = resolved.chapterTitle,
                timestampMs = nowMs,
            )

            val elapsed = nowMs - lastWriteBackMs
            if (chapterChanged || elapsed >= LEGADO_WRITEBACK_DEBOUNCE_MS) {
                legadoWriteBackJob?.cancel()
                legadoWriteBackJob = null
                true
            } else {
                val waitMs = (LEGADO_WRITEBACK_DEBOUNCE_MS - elapsed).coerceAtLeast(250L)
                legadoWriteBackJob?.cancel()
                legadoWriteBackJob = scope.launch(Dispatchers.IO) {
                    delay(waitMs)
                    flushPendingLegadoProgress()
                }
                false
            }
        }

        if (shouldFlushImmediately) {
            flushPendingLegadoProgress()
        }
        return true
    }
}
