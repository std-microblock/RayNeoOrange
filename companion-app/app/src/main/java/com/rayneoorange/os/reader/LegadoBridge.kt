package com.rayneoorange.os.reader

import android.content.ContentValues
import android.content.Context
import android.net.Uri
import com.rayneoorange.os.protocol.OrangeProtocol
import com.rayneoorange.os.root.RootPowerController
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.net.HttpURLConnection
import java.net.InetSocketAddress
import java.net.Socket
import java.net.URI
import java.net.URL
import java.net.URLEncoder
import java.security.MessageDigest

data class LegadoBook(
    val bookUrl: String,
    val name: String,
    val author: String,
    val durChapterIndex: Int,
    val durChapterPos: Int,
    val durChapterTitle: String,
    val durChapterTime: Long,
    val totalChapterNum: Int,
    val origin: String = "",
    val originName: String = "",
    val charset: String = "UTF-8",
    val type: Int = 8,
    val rawBookJson: String? = null,
)

data class LegadoChapter(
    val index: Int,
    val title: String,
    val url: String = "",
)

enum class LegadoSyncTier(val label: String) {
    WEB_SERVICE(LegadoBridge.SYNC_SOURCE_WEB_SERVICE),
    CONTENT_PROVIDER(LegadoBridge.SYNC_SOURCE_CONTENT_PROVIDER),
    NOT_INSTALLED(LegadoBridge.SYNC_SOURCE_NOT_INSTALLED),
    EMPTY(LegadoBridge.SYNC_SOURCE_EMPTY),
}

data class LegadoShelfResult(
    val installedPackage: String?,
    val books: List<LegadoBook>,
    val sourceLabel: String,
    val tier: LegadoSyncTier,
)

data class LegadoChapterSegment(
    val chapterIndex: Int,
    val chapterTitle: String,
    val bodyText: String,
    val segmentStartByteOffset: Long,
    val bodyStartByteOffset: Long,
    val bodyEndByteOffset: Long,
    val segmentEndByteOffset: Long,
)

data class LegadoResolvedPosition(
    val chapterIndex: Int,
    val utf16Pos: Int,
    val chapterTitle: String,
)

/**
 * In-memory multi-chapter UTF-8 streaming buffer for an active Legado reading session.
 * Maintains exact byte boundaries per chapter so glasses UTF-8 byte offsets map losslessly
 * to and from Legado's `(durChapterIndex, durChapterPos)` UTF-16 coordinates.
 */
class LegadoStreamBuffer(
    val bookId: Long,
    val book: LegadoBook,
    val chapters: List<LegadoChapter>,
) {
    private val lock = Any()
    private val streamOut = ByteArrayOutputStream(8192)
    private var cachedBytes: ByteArray = ByteArray(0)
    private val segments = mutableListOf<LegadoChapterSegment>()

    val totalBytes: Long
        get() = synchronized(lock) { cachedBytes.size.toLong() }

    val loadedChapterCount: Int
        get() = synchronized(lock) { segments.size }

    val lastLoadedChapterIndex: Int
        get() = synchronized(lock) { segments.lastOrNull()?.chapterIndex ?: book.durChapterIndex }

    fun hasChapter(chapterIndex: Int): Boolean = synchronized(lock) {
        segments.any { it.chapterIndex == chapterIndex }
    }

    fun appendChapter(chapterIndex: Int, chapterTitle: String, bodyText: String): LegadoChapterSegment =
        synchronized(lock) {
            val existing = segments.firstOrNull { it.chapterIndex == chapterIndex }
            if (existing != null) return existing

            val cleanTitle = chapterTitle.trim().ifBlank { "第 ${chapterIndex + 1} 章" }
            val normalizedBody = LegadoBridge.normalizeChapterBody(bodyText)
            val segStart = streamOut.size().toLong()
            val headerText = if (segments.isEmpty()) {
                "$cleanTitle\n\n"
            } else {
                "\n\n$cleanTitle\n\n"
            }
            val headerBytes = headerText.toByteArray(Charsets.UTF_8)
            val bodyBytes = normalizedBody.toByteArray(Charsets.UTF_8)

            streamOut.write(headerBytes)
            val bodyStart = segStart + headerBytes.size.toLong()
            streamOut.write(bodyBytes)
            val bodyEnd = bodyStart + bodyBytes.size.toLong()

            cachedBytes = streamOut.toByteArray()
            val segment = LegadoChapterSegment(
                chapterIndex = chapterIndex,
                chapterTitle = cleanTitle,
                bodyText = normalizedBody,
                segmentStartByteOffset = segStart,
                bodyStartByteOffset = bodyStart,
                bodyEndByteOffset = bodyEnd,
                segmentEndByteOffset = bodyEnd,
            )
            segments.add(segment)
            segment
        }

    /**
     * Computes the exact initial UTF-8 byte offset in this stream for Legado's [durChapterPos].
     * When [durChapterPos] <= 0, starts at `0L` so the chapter header is visible at the top.
     */
    fun computeInitialStartOffset(durChapterPos: Int): Long = synchronized(lock) {
        val first = segments.firstOrNull() ?: return 0L
        if (durChapterPos <= 0) return first.segmentStartByteOffset
        val bodyByteOff = LegadoBridge.utf16PosToUtf8Offset(first.bodyText, durChapterPos).toLong()
        val bodyLen = first.bodyEndByteOffset - first.bodyStartByteOffset
        if (bodyLen <= 0L) return first.segmentStartByteOffset
        if (bodyByteOff >= bodyLen) {
            // If user already reached the end of the chapter and next chapter is prefetched, start there.
            val nextSeg = segments.getOrNull(1)
            if (nextSeg != null) return nextSeg.segmentStartByteOffset
            // Otherwise step back slightly onto a valid char boundary so the glasses don't open on an empty tail.
            val backUtf16 = (first.bodyText.length - 1).coerceAtLeast(0)
            return first.bodyStartByteOffset + LegadoBridge.utf16PosToUtf8Offset(first.bodyText, backUtf16).toLong()
        }
        first.bodyStartByteOffset + bodyByteOff
    }

    /**
     * Reads up to [maxBytes] UTF-8 bytes starting at or aligned to [byteOffset] without splitting
     * any multi-byte UTF-8 sequence.
     */
    fun readUtf8SafeSlice(
        byteOffset: Long,
        maxBytes: Int = OrangeProtocol.MAX_READER_CHUNK_BYTES,
    ): Pair<Long, String> = synchronized(lock) {
        val all = cachedBytes
        if (all.isEmpty()) return 0L to ""
        if (byteOffset >= all.size.toLong()) return all.size.toLong() to ""

        var start = byteOffset.toInt().coerceIn(0, all.size - 1)
        while (start < all.size && (all[start].toInt() and 0xC0) == 0x80) {
            start++
        }
        if (start >= all.size) return all.size.toLong() to ""

        var end = (start + maxBytes).coerceAtMost(all.size)
        if (end < all.size) {
            while (end > start && (all[end].toInt() and 0xC0) == 0x80) {
                end--
            }
        }
        val slice = String(all, start, (end - start).coerceAtLeast(0), Charsets.UTF_8)
        start.toLong() to OrangeProtocol.truncateUtf8(slice, maxBytes)
    }

    /**
     * Maps a glasses stream UTF-8 byte offset back to Legado's `(chapterIndex, utf16Pos, chapterTitle)`.
     */
    fun resolvePosition(streamByteOffset: Long): LegadoResolvedPosition = synchronized(lock) {
        val seg = segments.lastOrNull { it.segmentStartByteOffset <= streamByteOffset }
            ?: segments.firstOrNull()
            ?: return LegadoResolvedPosition(
                chapterIndex = book.durChapterIndex,
                utf16Pos = book.durChapterPos,
                chapterTitle = book.durChapterTitle.ifBlank { "第 ${book.durChapterIndex + 1} 章" },
            )
        val bodyByteLen = (seg.bodyEndByteOffset - seg.bodyStartByteOffset).coerceAtLeast(0L)
        val relBytes = (streamByteOffset - seg.bodyStartByteOffset).coerceIn(0L, bodyByteLen).toInt()
        val utf16Pos = LegadoBridge.utf8OffsetToUtf16Pos(seg.bodyText, relBytes)
        LegadoResolvedPosition(
            chapterIndex = seg.chapterIndex,
            utf16Pos = utf16Pos,
            chapterTitle = seg.chapterTitle,
        )
    }

    fun chapterTitleFor(chapterIndex: Int): String {
        val fromLoaded = synchronized(lock) {
            segments.firstOrNull { it.chapterIndex == chapterIndex }?.chapterTitle
        }
        if (!fromLoaded.isNullOrBlank()) return fromLoaded
        return chapters.firstOrNull { it.index == chapterIndex }?.title?.ifBlank { null }
            ?: if (chapterIndex == book.durChapterIndex && book.durChapterTitle.isNotBlank()) {
                book.durChapterTitle
            } else {
                "第 ${chapterIndex + 1} 章"
            }
    }

    fun hasNextChapterAfter(chapterIndex: Int): Boolean {
        val maxKnown = maxOf(book.totalChapterNum, chapters.size)
        if (chapters.any { it.index == chapterIndex + 1 }) return true
        return maxKnown > 0 && chapterIndex + 1 < maxKnown
    }
}

/**
 * 2-Tier bridge to Legado (`D:\legado-with-MD3` / upstream Legado) supporting:
 * - **Tier A**: Built-in WebService (`http://127.0.0.1:1122`) for read + live `ReadBook.webBookProgress` write-back.
 * - **Tier B**: Exported `ReaderProvider` ContentProvider (`content://<pkg>.readerProvider/...`) — zero-config,
 *   no Root, no WebService, safe Room DB read + `book/insert` progress write-back.
 */
class LegadoBridge(
    private val context: Context,
    private val webBaseUrl: String = DEFAULT_WEB_BASE_URL,
    private val onLog: (String) -> Unit = {},
) {
    companion object {
        const val DEFAULT_WEB_HOST = "127.0.0.1"
        const val DEFAULT_WEB_PORT = 1122
        const val DEFAULT_WEB_BASE_URL = "http://127.0.0.1:1122"

        /** Bitmask skipping video (4) | audio (32) | image/manga (64) = 100, matching Legado `BookType`. */
        const val NON_TEXT_BOOK_TYPE_MASK = 4 or 32 or 64

        const val WEB_PROBE_TIMEOUT_MS = 350
        private const val WEB_READ_TIMEOUT_MS = 2_500
        private const val WEB_CONTENT_READ_TIMEOUT_MS = 8_000

        const val SYNC_SOURCE_WEB_SERVICE = "阅读 WebService"
        const val SYNC_SOURCE_CONTENT_PROVIDER = "阅读 ContentProvider"
        const val SYNC_SOURCE_NOT_INSTALLED = "未检测到阅读"
        const val SYNC_SOURCE_EMPTY = "阅读暂无书籍"

        private val HTML_BR_REGEX = Regex("""<br\s*/?>""", RegexOption.IGNORE_CASE)
        private val HTML_TAG_REGEX = Regex("""<[^>]+>""")
        private val HTML_ENTITY_REGEX = Regex("""&(#x[0-9a-fA-F]+|#\d+|[a-zA-Z]+);""")

        /**
         * Converts a Legado UTF-16 character index ([utf16Pos]) inside [text] into an exact UTF-8
         * byte offset for the glasses reader protocol, clamping cleanly to a valid UTF-8 character
         * boundary if [utf16Pos] lands inside a surrogate pair or outside bounds.
         */
        fun utf16PosToUtf8Offset(text: String, utf16Pos: Int): Int {
            if (text.isEmpty() || utf16Pos <= 0) return 0
            val target = utf16Pos.coerceAtMost(text.length)
            var i = 0
            var utf8 = 0
            while (i < target) {
                val cp = text.codePointAt(i)
                val charCount = Character.charCount(cp)
                if (i + charCount > target) {
                    break
                }
                utf8 += utf8ByteLength(cp)
                i += charCount
            }
            return utf8
        }

        /**
         * Converts a glasses UTF-8 byte offset ([utf8Offset]) inside [text] back into an exact
         * Legado UTF-16 character index, clamping cleanly down to the start of a code point if
         * [utf8Offset] lands inside a multi-byte UTF-8 sequence.
         */
        fun utf8OffsetToUtf16Pos(text: String, utf8Offset: Int): Int {
            if (text.isEmpty() || utf8Offset <= 0) return 0
            var i = 0
            var utf8 = 0
            while (i < text.length) {
                val cp = text.codePointAt(i)
                val byteLen = utf8ByteLength(cp)
                if (utf8 + byteLen > utf8Offset) {
                    break
                }
                utf8 += byteLen
                i += Character.charCount(cp)
            }
            return i
        }

        private fun utf8ByteLength(codePoint: Int): Int = when {
            codePoint <= 0x7F -> 1
            codePoint <= 0x7FF -> 2
            codePoint in 0xD800..0xDFFF -> 1 // Unpaired surrogate encodes as '?' in Java UTF-8
            codePoint <= 0xFFFF -> 3
            else -> 4
        }

        /**
         * Deterministic u32 book ID (`>= 0x8000_0000`) for a Legado `bookUrl` so it never collides
         * with local Companion `BookItem.bookId` values (`<= 0x7FFF_FFFF`).
         */
        fun legadoBookId(bookUrl: String): Long {
            val digest = MessageDigest.getInstance("MD5").digest(bookUrl.toByteArray(Charsets.UTF_8))
            val raw32 = ((digest[0].toLong() and 0xFFL) shl 24) or
                ((digest[1].toLong() and 0xFFL) shl 16) or
                ((digest[2].toLong() and 0xFFL) shl 8) or
                (digest[3].toLong() and 0xFFL)
            return raw32 or 0x80000000L
        }

        fun isReadableTextBookType(type: Int): Boolean = (type and NON_TEXT_BOOK_TYPE_MASK) == 0

        /**
         * Parses Legado `ReturnData` JSON from `/getBookshelf` or `content://<auth>/books/query`.
         * Filters out manga/audio/video (`type & 100 != 0`) and sorts by `durChapterTime DESC`.
         */
        fun parseBookshelfReturnData(json: String): List<LegadoBook> {
            if (json.isBlank()) return emptyList()
            return runCatching {
                val root = JSONObject(json)
                if (!root.optBoolean("isSuccess", false)) return emptyList()
                val arr = root.optJSONArray("data") ?: return emptyList()
                parseBooksJsonArray(arr)
            }.getOrDefault(emptyList())
        }

        private fun parseBooksJsonArray(arr: JSONArray): List<LegadoBook> {
            val result = ArrayList<LegadoBook>(arr.length())
            for (i in 0 until arr.length()) {
                val o = arr.optJSONObject(i) ?: continue
                val bookUrl = o.optStringOrEmpty("bookUrl").trim()
                if (bookUrl.isEmpty()) continue
                val type = o.optInt("type", 8)
                if (!isReadableTextBookType(type)) continue
                result.add(
                    LegadoBook(
                        bookUrl = bookUrl,
                        name = o.optStringOrEmpty("name").ifBlank { "未命名书籍" },
                        author = o.optStringOrEmpty("author"),
                        durChapterIndex = o.optInt("durChapterIndex", 0).coerceAtLeast(0),
                        durChapterPos = o.optInt("durChapterPos", 0).coerceAtLeast(0),
                        durChapterTitle = o.optStringOrEmpty("durChapterTitle"),
                        durChapterTime = o.optLong("durChapterTime", 0L),
                        totalChapterNum = o.optInt("totalChapterNum", 0).coerceAtLeast(0),
                        origin = o.optStringOrEmpty("origin"),
                        originName = o.optStringOrEmpty("originName"),
                        charset = o.optStringOrEmpty("charset", "UTF-8").ifBlank { "UTF-8" },
                        type = type,
                        rawBookJson = o.toString(),
                    ),
                )
            }
            return result.sortedByDescending { it.durChapterTime }
        }

        /**
         * Parses Legado `ReturnData` JSON from `/getChapterList` or `content://<auth>/book/chapter/query`.
         */
        fun parseChapterListReturnData(json: String): List<LegadoChapter> {
            if (json.isBlank()) return emptyList()
            return runCatching {
                val root = JSONObject(json)
                if (!root.optBoolean("isSuccess", false)) return emptyList()
                val arr = root.optJSONArray("data") ?: return emptyList()
                val result = ArrayList<LegadoChapter>(arr.length())
                for (i in 0 until arr.length()) {
                    val o = arr.optJSONObject(i) ?: continue
                    val idx = o.optInt("index", i).coerceAtLeast(0)
                    val title = o.optStringOrEmpty("title").ifBlank { "第 ${idx + 1} 章" }
                    val url = o.optStringOrEmpty("url")
                    result.add(LegadoChapter(index = idx, title = title, url = url))
                }
                result.sortedBy { it.index }
            }.getOrDefault(emptyList())
        }

        /**
         * Parses Legado `ReturnData` JSON from `/getBookContent` or `content://<auth>/book/content/query`.
         * Supports plain string `data`, JSONObject `{semanticContent / content}`, and Legado-MD3's
         * `ReaderWebChapter` JSONObject `{title, characterCount, paragraphs: [{html, start, endExclusive}]}`.
         */
        fun parseContentReturnData(json: String): String? {
            if (json.isBlank()) return null
            return runCatching {
                val root = JSONObject(json)
                if (!root.optBoolean("isSuccess", false) || root.isNull("data")) return null
                when (val data = root.opt("data")) {
                    is String -> normalizeChapterBody(data).takeIf { it.isNotBlank() }
                    is JSONObject -> {
                        val semantic = data.optStringOrEmpty("semanticContent")
                        if (semantic.isNotBlank()) return normalizeChapterBody(semantic)

                        val directContent = data.optStringOrEmpty("content")
                        if (directContent.isNotBlank()) return normalizeChapterBody(directContent)

                        val paragraphs = data.optJSONArray("paragraphs")
                        if (paragraphs != null && paragraphs.length() > 0) {
                            val lines = ArrayList<String>(paragraphs.length())
                            for (i in 0 until paragraphs.length()) {
                                val item = paragraphs.opt(i)
                                val rawParagraph = when (item) {
                                    is JSONObject -> {
                                        val html = item.optStringOrEmpty("html")
                                        if (html.isNotEmpty()) stripHtmlToPlainText(html)
                                        else item.optStringOrEmpty("text")
                                    }
                                    is String -> item
                                    else -> ""
                                }
                                if (rawParagraph.isNotEmpty()) {
                                    lines.add(rawParagraph)
                                }
                            }
                            if (lines.isNotEmpty()) {
                                return normalizeChapterBody(lines.joinToString("\n")).takeIf { it.isNotBlank() }
                            }
                        }
                        null
                    }
                    else -> null
                }
            }.getOrNull()
        }

        internal fun normalizeChapterBody(raw: String): String =
            raw.removePrefix("\uFEFF")
                .replace("\r\n", "\n")
                .replace("\r", "\n")

        internal fun stripHtmlToPlainText(html: String): String {
            val withNewlines = HTML_BR_REGEX.replace(html, "\n")
            val stripped = HTML_TAG_REGEX.replace(withNewlines, "")
            return unescapeHtmlEntities(stripped)
        }

        private fun unescapeHtmlEntities(input: String): String {
            if (!input.contains('&')) return input
            return HTML_ENTITY_REGEX.replace(input) { match ->
                val entity = match.groupValues[1]
                when {
                    entity.equals("nbsp", ignoreCase = true) -> " "
                    entity.equals("amp", ignoreCase = true) -> "&"
                    entity.equals("lt", ignoreCase = true) -> "<"
                    entity.equals("gt", ignoreCase = true) -> ">"
                    entity.equals("quot", ignoreCase = true) -> "\""
                    entity.equals("apos", ignoreCase = true) -> "'"
                    entity.startsWith("#x", ignoreCase = true) -> {
                        val cp = entity.substring(2).toIntOrNull(16)
                        if (cp != null && Character.isValidCodePoint(cp)) String(Character.toChars(cp))
                        else match.value
                    }
                    entity.startsWith("#") -> {
                        val cp = entity.substring(1).toIntOrNull(10)
                        if (cp != null && Character.isValidCodePoint(cp)) String(Character.toChars(cp))
                        else match.value
                    }
                    else -> match.value
                }
            }
        }

        fun buildSaveProgressJson(
            book: LegadoBook,
            chapterIndex: Int,
            utf16Pos: Int,
            chapterTitle: String,
            timeMs: Long,
        ): String = JSONObject()
            .put("url", book.bookUrl)
            .put("name", book.name)
            .put("author", book.author)
            .put("durChapterIndex", chapterIndex.coerceAtLeast(0))
            .put("durChapterPos", utf16Pos.coerceAtLeast(0))
            .put("durChapterTime", timeMs)
            .put("durChapterTitle", chapterTitle)
            .toString()

        /**
         * Updates only the 4 reading-progress fields inside a full Legado `Book` JSON object
         * (from `books/query` or `/getBookshelf`) so it can be written back losslessly via
         * `ReaderProvider` `content://<pkg>.readerProvider/book/insert` (`BookController.saveBook`).
         */
        fun patchBookJsonProgress(
            rawBookJson: String,
            chapterIndex: Int,
            utf16Pos: Int,
            chapterTitle: String,
            timeMs: Long,
        ): String? {
            if (rawBookJson.isBlank()) return null
            return runCatching {
                val obj = JSONObject(rawBookJson)
                if (obj.optStringOrEmpty("bookUrl").isBlank()) return null
                obj.put("durChapterIndex", chapterIndex.coerceAtLeast(0))
                obj.put("durChapterPos", utf16Pos.coerceAtLeast(0))
                obj.put("durChapterTitle", chapterTitle)
                obj.put("durChapterTime", timeMs)
                obj.toString()
            }.getOrNull()
        }

        /**
         * Finds and returns the raw JSON object string for [bookUrl] inside a Legado
         * `ReturnData` bookshelf JSON payload.
         */
        fun extractRawBookJsonFromShelf(shelfReturnDataJson: String, bookUrl: String): String? {
            if (shelfReturnDataJson.isBlank() || bookUrl.isBlank()) return null
            return runCatching {
                val root = JSONObject(shelfReturnDataJson)
                if (!root.optBoolean("isSuccess", false)) return null
                val arr = root.optJSONArray("data") ?: return null
                for (i in 0 until arr.length()) {
                    val o = arr.optJSONObject(i) ?: continue
                    if (o.optStringOrEmpty("bookUrl").trim() == bookUrl) {
                        return o.toString()
                    }
                }
                null
            }.getOrNull()
        }

        private fun JSONObject.optStringOrEmpty(key: String, fallback: String = ""): String =
            if (isNull(key)) fallback else optString(key, fallback)
    }

    private val webHostPort: Pair<String, Int> by lazy {
        runCatching {
            val uri = URI(webBaseUrl)
            val host = uri.host?.ifBlank { DEFAULT_WEB_HOST } ?: DEFAULT_WEB_HOST
            val port = if (uri.port > 0) uri.port else DEFAULT_WEB_PORT
            host to port
        }.getOrDefault(DEFAULT_WEB_HOST to DEFAULT_WEB_PORT)
    }

    /**
     * Detects the first installed Legado package in priority order from [RootPowerController.LEGADO_PACKAGES].
     */
    fun detectInstalledPackage(): String? {
        val pm = context.packageManager
        for (pkg in RootPowerController.LEGADO_PACKAGES) {
            val installed = runCatching {
                pm.getPackageInfo(pkg, 0)
                true
            }.getOrDefault(false)
            if (installed) return pkg
            val providerInfo = runCatching {
                pm.resolveContentProvider("$pkg.readerProvider", 0)
            }.getOrNull()
            if (providerInfo != null) return pkg
        }
        return null
    }

    /** Fast loopback TCP check (~1-5ms on refused port, bounded to [timeoutMs]). */
    fun isWebServiceReachable(timeoutMs: Int = WEB_PROBE_TIMEOUT_MS): Boolean {
        val (host, port) = webHostPort
        return runCatching {
            Socket().use { socket ->
                socket.connect(InetSocketAddress(host, port), timeoutMs)
            }
            true
        }.getOrDefault(false)
    }

    /**
     * Loads the user's Legado bookshelf using the 3-tier fallback pipeline:
     * Tier A (WebService) -> Tier B (ReaderProvider ContentProvider) -> Tier C (Root SQLite).
     */
    suspend fun fetchBookshelf(): LegadoShelfResult = withContext(Dispatchers.IO) {
        val installedPkg = detectInstalledPackage()

        // Tier A: Built-in WebService (http://127.0.0.1:1122)
        var tierRespondedEmpty = false
        if (isWebServiceReachable()) {
            val raw = httpGet("$webBaseUrl/getBookshelf", readTimeoutMs = WEB_READ_TIMEOUT_MS)
            if (raw != null) {
                val books = parseBookshelfReturnData(raw)
                if (books.isNotEmpty()) {
                    onLog("[Legado] WebService 同步书架成功 (${books.size} 本)")
                    return@withContext LegadoShelfResult(
                        installedPackage = installedPkg,
                        books = books,
                        sourceLabel = SYNC_SOURCE_WEB_SERVICE,
                        tier = LegadoSyncTier.WEB_SERVICE,
                    )
                }
                if (isLegadoEmptyShelfResponse(raw)) {
                    tierRespondedEmpty = true
                }
            }
        }

        if (installedPkg == null) {
            return@withContext if (tierRespondedEmpty) {
                LegadoShelfResult(null, emptyList(), SYNC_SOURCE_EMPTY, LegadoSyncTier.EMPTY)
            } else {
                LegadoShelfResult(null, emptyList(), SYNC_SOURCE_NOT_INSTALLED, LegadoSyncTier.NOT_INSTALLED)
            }
        }

        // Tier B: Exported ReaderProvider ContentProvider (zero-config, no Root, no WebService)
        val providerRaw = queryProviderBookshelf(installedPkg)
        if (providerRaw != null) {
            val books = parseBookshelfReturnData(providerRaw)
            if (books.isNotEmpty()) {
                onLog("[Legado] ContentProvider ($installedPkg) 同步书架成功 (${books.size} 本)")
                return@withContext LegadoShelfResult(
                    installedPackage = installedPkg,
                    books = books,
                    sourceLabel = SYNC_SOURCE_CONTENT_PROVIDER,
                    tier = LegadoSyncTier.CONTENT_PROVIDER,
                )
            }
            if (isLegadoEmptyShelfResponse(providerRaw)) {
                return@withContext LegadoShelfResult(
                    installedPackage = installedPkg,
                    books = emptyList(),
                    sourceLabel = SYNC_SOURCE_EMPTY,
                    tier = LegadoSyncTier.EMPTY,
                )
            }
        }

        LegadoShelfResult(
            installedPackage = installedPkg,
            books = emptyList(),
            sourceLabel = SYNC_SOURCE_EMPTY,
            tier = LegadoSyncTier.EMPTY,
        )
    }

    /**
     * Loads the chapter table of contents for [book] via Tier A -> Tier B.
     */
    suspend fun fetchChapterList(
        book: LegadoBook,
        installedPkg: String? = null,
    ): List<LegadoChapter> = withContext(Dispatchers.IO) {
        val pkg = installedPkg ?: detectInstalledPackage()

        // Tier A: WebService
        if (isWebServiceReachable()) {
            val encodedUrl = URLEncoder.encode(book.bookUrl, "UTF-8")
            val raw = httpGet(
                "$webBaseUrl/getChapterList?url=$encodedUrl",
                readTimeoutMs = WEB_CONTENT_READ_TIMEOUT_MS,
            )
            if (raw != null) {
                val parsed = parseChapterListReturnData(raw)
                if (parsed.isNotEmpty()) return@withContext parsed
            }
        }

        if (pkg == null) return@withContext emptyList()

        // Tier B: ContentProvider
        val providerRaw = queryProviderChapterList(pkg, book.bookUrl)
        if (providerRaw != null) {
            val parsed = parseChapterListReturnData(providerRaw)
            if (parsed.isNotEmpty()) return@withContext parsed
        }

        emptyList()
    }

    /**
     * Loads the plain body text of [chapterIndex] for [book] via:
     * Tier A (`format=semantic` with plain-string fallback) -> Tier B (ReaderProvider).
     */
    suspend fun fetchChapterContent(
        book: LegadoBook,
        chapterIndex: Int,
        chapterTitle: String = "",
        installedPkg: String? = null,
    ): String? = withContext(Dispatchers.IO) {
        val pkg = installedPkg ?: detectInstalledPackage()

        // Tier A: WebService (try format=semantic first, then plain string fallback)
        if (isWebServiceReachable()) {
            val encodedUrl = URLEncoder.encode(book.bookUrl, "UTF-8")
            val semanticRaw = httpGet(
                "$webBaseUrl/getBookContent?url=$encodedUrl&index=$chapterIndex&format=semantic",
                readTimeoutMs = WEB_CONTENT_READ_TIMEOUT_MS,
            )
            val semanticParsed = semanticRaw?.let { parseContentReturnData(it) }
            if (!semanticParsed.isNullOrBlank()) {
                return@withContext semanticParsed
            }
            val plainRaw = httpGet(
                "$webBaseUrl/getBookContent?url=$encodedUrl&index=$chapterIndex",
                readTimeoutMs = WEB_CONTENT_READ_TIMEOUT_MS,
            )
            val plainParsed = plainRaw?.let { parseContentReturnData(it) }
            if (!plainParsed.isNullOrBlank()) {
                return@withContext plainParsed
            }
        }

        if (pkg == null) return@withContext null

        // Tier B: ContentProvider
        val providerRaw = queryProviderBookContent(pkg, book.bookUrl, chapterIndex)
        providerRaw?.let { parseContentReturnData(it) }?.takeIf { it.isNotBlank() }
    }

    /**
     * Writes reading progress back to Legado using a 2-tier pipeline:
     * 1. **Tier A**: WebService `POST /saveBookProgress` (updates Room DB, WebDAV, AND live `ReadBook.webBookProgress`).
     * 2. **Tier B**: Exported `ReaderProvider` ContentProvider (`book/progress/insert` + `book/insert` with full
     *    patched `Book` JSON -> `BookController.saveBook()`, updating Room DB + WebDAV with zero Root/WebService).
     */
    suspend fun saveBookProgress(
        book: LegadoBook,
        chapterIndex: Int,
        utf16Pos: Int,
        chapterTitle: String,
        timeMs: Long = System.currentTimeMillis(),
        installedPkg: String? = null,
    ): Boolean = withContext(Dispatchers.IO) {
        val safeTitle = chapterTitle.ifBlank { book.durChapterTitle.ifBlank { "第 ${chapterIndex + 1} 章" } }
        val safeChapterIdx = chapterIndex.coerceAtLeast(0)
        val safeUtf16Pos = utf16Pos.coerceAtLeast(0)

        // Tier A: WebService POST /saveBookProgress (also sets live ReadBook.webBookProgress)
        if (isWebServiceReachable()) {
            val payload = buildSaveProgressJson(book, safeChapterIdx, safeUtf16Pos, safeTitle, timeMs)
            val resp = httpPostJson("$webBaseUrl/saveBookProgress", payload)
            val ok = resp != null && runCatching { JSONObject(resp).optBoolean("isSuccess", false) }.getOrDefault(false)
            if (ok) {
                onLog("[Legado] 进度已回写 WebService: ${book.name} #${safeChapterIdx + 1} pos=$safeUtf16Pos")
                return@withContext true
            }
        }

        val pkg = installedPkg ?: detectInstalledPackage()
        if (pkg == null) {
            onLog("[WARN] [Legado] 进度回写失败: 未检测到阅读应用")
            return@withContext false
        }

        // Tier B: Exported ReaderProvider ContentProvider (zero-config, no Root, no WebService)
        val okProvider = writeProviderProgress(
            pkg = pkg,
            book = book,
            chapterIndex = safeChapterIdx,
            utf16Pos = safeUtf16Pos,
            chapterTitle = safeTitle,
            timeMs = timeMs,
        )
        if (okProvider) {
            onLog("[Legado] 进度已回写 ContentProvider ($pkg): ${book.name} #${safeChapterIdx + 1} pos=$safeUtf16Pos")
        } else {
            onLog("[WARN] [Legado] 进度回写失败 ($pkg): ${book.name} #${safeChapterIdx + 1} pos=$safeUtf16Pos")
        }
        okProvider
    }

    // -------------------------------------------------------------------------
    // Tier A — Loopback HTTP helpers
    // -------------------------------------------------------------------------

    private fun httpGet(urlStr: String, readTimeoutMs: Int): String? = runCatching {
        val conn = (URL(urlStr).openConnection() as HttpURLConnection).apply {
            requestMethod = "GET"
            connectTimeout = WEB_PROBE_TIMEOUT_MS
            readTimeout = readTimeoutMs
            useCaches = false
        }
        try {
            if (conn.responseCode in 200..299) {
                conn.inputStream.bufferedReader(Charsets.UTF_8).use { it.readText() }
            } else {
                null
            }
        } finally {
            conn.disconnect()
        }
    }.getOrNull()

    private fun httpPostJson(urlStr: String, jsonBody: String): String? = runCatching {
        val conn = (URL(urlStr).openConnection() as HttpURLConnection).apply {
            requestMethod = "POST"
            connectTimeout = WEB_PROBE_TIMEOUT_MS
            readTimeout = WEB_READ_TIMEOUT_MS
            doOutput = true
            useCaches = false
            setRequestProperty("Content-Type", "application/json; charset=utf-8")
        }
        try {
            conn.outputStream.use { out ->
                out.write(jsonBody.toByteArray(Charsets.UTF_8))
                out.flush()
            }
            if (conn.responseCode in 200..299) {
                conn.inputStream.bufferedReader(Charsets.UTF_8).use { it.readText() }
            } else {
                null
            }
        } finally {
            conn.disconnect()
        }
    }.getOrNull()

    private fun isLegadoEmptyShelfResponse(rawJson: String): Boolean = runCatching {
        val root = JSONObject(rawJson)
        if (root.optBoolean("isSuccess", false)) {
            val arr = root.optJSONArray("data")
            arr != null && arr.length() == 0
        } else {
            val msg = root.optStringOrEmpty("errorMsg")
            msg.contains("还没有添加") || msg.contains("暂无")
        }
    }.getOrDefault(false)

    // -------------------------------------------------------------------------
    // Tier B — Exported ReaderProvider ContentProvider helpers
    // -------------------------------------------------------------------------

    private fun queryProviderBookshelf(pkg: String): String? {
        val uri = Uri.Builder()
            .scheme("content")
            .authority("$pkg.readerProvider")
            .appendPath("books")
            .appendPath("query")
            .build()
        return queryProviderResultColumn(uri)
    }

    private fun queryProviderChapterList(pkg: String, bookUrl: String): String? {
        val uri = Uri.Builder()
            .scheme("content")
            .authority("$pkg.readerProvider")
            .appendPath("book")
            .appendPath("chapter")
            .appendPath("query")
            .appendQueryParameter("url", bookUrl)
            .build()
        return queryProviderResultColumn(uri)
    }

    private fun queryProviderBookContent(pkg: String, bookUrl: String, index: Int): String? {
        val uri = Uri.Builder()
            .scheme("content")
            .authority("$pkg.readerProvider")
            .appendPath("book")
            .appendPath("content")
            .appendPath("query")
            .appendQueryParameter("url", bookUrl)
            .appendQueryParameter("index", index.toString())
            .build()
        return queryProviderResultColumn(uri)
    }

    private fun writeProviderProgress(
        pkg: String,
        book: LegadoBook,
        chapterIndex: Int,
        utf16Pos: Int,
        chapterTitle: String,
        timeMs: Long,
    ): Boolean {
        // B1: Try `book/progress/insert` first (supported by forks that wired SaveBookProgress URI;
        // harmless no-op returning null on upstream Legado / Legado-MD3 where only `book/insert` is registered).
        runCatching {
            val progressUri = Uri.Builder()
                .scheme("content")
                .authority("$pkg.readerProvider")
                .appendPath("book")
                .appendPath("progress")
                .appendPath("insert")
                .build()
            val progressValues = ContentValues().apply {
                put("json", buildSaveProgressJson(book, chapterIndex, utf16Pos, chapterTitle, timeMs))
            }
            context.contentResolver.insert(progressUri, progressValues)
        }

        // B2: Fetch the latest full Book JSON from `books/query` (falling back to cached rawBookJson),
        // patch only the 4 progress fields, and call `book/insert` (`BookController.saveBook`).
        val latestShelfJson = queryProviderBookshelf(pkg)
        val baseBookJson = latestShelfJson?.let { extractRawBookJsonFromShelf(it, book.bookUrl) }
            ?: book.rawBookJson
            ?: return false

        val patchedJson = patchBookJsonProgress(
            rawBookJson = baseBookJson,
            chapterIndex = chapterIndex,
            utf16Pos = utf16Pos,
            chapterTitle = chapterTitle,
            timeMs = timeMs,
        ) ?: return false

        val insertOk = runCatching {
            val bookInsertUri = Uri.Builder()
                .scheme("content")
                .authority("$pkg.readerProvider")
                .appendPath("book")
                .appendPath("insert")
                .build()
            val values = ContentValues().apply {
                put("json", patchedJson)
            }
            context.contentResolver.insert(bookInsertUri, values)
            true
        }.getOrDefault(false)
        if (!insertOk) return false

        // Verify persisted progress via a fast Binder read-back from `books/query`
        val verifyShelfJson = queryProviderBookshelf(pkg) ?: return true
        val verifiedBook = parseBookshelfReturnData(verifyShelfJson)
            .firstOrNull { it.bookUrl == book.bookUrl }
            ?: return true
        return verifiedBook.durChapterIndex == chapterIndex && verifiedBook.durChapterPos == utf16Pos
    }

    private fun queryProviderResultColumn(uri: Uri): String? = runCatching {
        context.contentResolver.query(uri, null, null, null, null)?.use { cursor ->
            if (!cursor.moveToFirst()) return@use null
            val colIdx = cursor.getColumnIndex("result").takeIf { it >= 0 } ?: 0
            cursor.getString(colIdx)
        }
    }.getOrNull()
}
