package com.rayneoorange.os.reader

import android.content.Context
import android.database.sqlite.SQLiteDatabase
import android.net.Uri
import android.os.Process
import com.rayneoorange.os.protocol.OrangeProtocol
import com.rayneoorange.os.root.RootPowerController
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.net.HttpURLConnection
import java.net.InetSocketAddress
import java.net.Socket
import java.net.URI
import java.net.URL
import java.net.URLEncoder
import java.nio.ByteBuffer
import java.nio.charset.Charset
import java.nio.charset.CodingErrorAction
import java.security.MessageDigest
import java.util.Locale
import java.util.concurrent.TimeUnit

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
)

data class LegadoChapter(
    val index: Int,
    val title: String,
    val url: String = "",
)

enum class LegadoSyncTier(val label: String) {
    WEB_SERVICE(LegadoBridge.SYNC_SOURCE_WEB_SERVICE),
    CONTENT_PROVIDER(LegadoBridge.SYNC_SOURCE_CONTENT_PROVIDER),
    ROOT_SQLITE(LegadoBridge.SYNC_SOURCE_ROOT_SQLITE),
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
 * 3-Tier bridge to Legado (`D:\legado-with-MD3` / upstream Legado) supporting:
 * - **Tier A**: Built-in WebService (`http://127.0.0.1:1122`) for read + live `ReadBook.webBookProgress` write-back.
 * - **Tier B**: Exported `ReaderProvider` ContentProvider (`content://<pkg>.readerProvider/...`) — zero-config, no Root, no WebService.
 * - **Tier C**: Root SQLite (`legado.db`) + `.nb` chapter cache fallback + Root SQLite `UPDATE books` write-back.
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
        const val SYNC_SOURCE_ROOT_SQLITE = "阅读 Root 书库"
        const val SYNC_SOURCE_NOT_INSTALLED = "未检测到阅读"
        const val SYNC_SOURCE_EMPTY = "阅读暂无书籍"

        private val LEGADO_FILE_NAME_REGEX = Regex("""[\\/:*?"<>|.]""")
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

        /** Lowercase 32-char hex MD5 matching Legado `MD5Utils.md5Encode`. */
        fun md5Encode32(input: String): String {
            val digest = MessageDigest.getInstance("MD5").digest(input.toByteArray(Charsets.UTF_8))
            val sb = StringBuilder(32)
            for (b in digest) {
                sb.append(String.format(Locale.US, "%02x", b.toInt() and 0xFF))
            }
            return sb.toString()
        }

        /** 16-char middle MD5 slice matching Legado `MD5Utils.md5Encode16`. */
        fun md5Encode16(input: String): String = md5Encode32(input).substring(8, 24)

        /**
         * Exact book cache folder formula matching `D:\legado-with-MD3` `Book.getFolderNameNoCache()`:
         * `name.replace(Regex("[\\\\/:*?\"<>|.]"), "").take(9) + md5Encode16(bookUrl)`.
         */
        fun computeBookFolder(bookName: String, bookUrl: String): String {
            val clean = bookName.replace(LEGADO_FILE_NAME_REGEX, "")
            val prefix = clean.take(9)
            return prefix + md5Encode16(bookUrl)
        }

        /**
         * Exact chapter cache stem matching `D:\legado-with-MD3` `BookChapter.getFileName()` without suffix:
         * `String.format(Locale.US, "%05d-%s", chapterIndex, md5Encode16(chapterTitle))`.
         */
        fun computeChapterStem(chapterIndex: Int, chapterTitle: String): String =
            String.format(Locale.US, "%05d-%s", chapterIndex, md5Encode16(chapterTitle))

        /**
         * Candidate `.nb` cache paths for a chapter (Legado-MD3 nested path first, legacy flat path second).
         */
        fun buildChapterCachePaths(
            packageName: String,
            bookName: String,
            bookUrl: String,
            chapterIndex: Int,
            chapterTitle: String,
        ): List<String> {
            val bookFolder = computeBookFolder(bookName, bookUrl)
            val stem = computeChapterStem(chapterIndex, chapterTitle)
            val base = "/storage/emulated/0/Android/data/$packageName/files/book_cache/$bookFolder"
            return listOf(
                "$base/$stem/$stem.nb",
                "$base/$stem.nb",
            )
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

        fun buildRootProgressUpdateSql(
            bookUrl: String,
            chapterIndex: Int,
            utf16Pos: Int,
            chapterTitle: String,
            timeMs: Long,
        ): String {
            val safeTitle = sqlEscape(chapterTitle)
            val safeUrl = sqlEscape(bookUrl)
            return "PRAGMA busy_timeout=3000; " +
                "UPDATE books SET " +
                "durChapterIndex=${chapterIndex.coerceAtLeast(0)}, " +
                "durChapterPos=${utf16Pos.coerceAtLeast(0)}, " +
                "durChapterTitle='$safeTitle', " +
                "durChapterTime=$timeMs " +
                "WHERE bookUrl='$safeUrl';"
        }

        private fun sqlEscape(value: String): String = value.replace("'", "''")

        private fun shellSingleQuote(value: String): String = value.replace("'", "'\\''")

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
     * Detects the first installed Legado package in priority order
     * (`io.legato.kazusa` -> `io.legato.kazusa.debug` -> upstream packages).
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

        if (tierRespondedEmpty) {
            return@withContext LegadoShelfResult(
                installedPackage = installedPkg,
                books = emptyList(),
                sourceLabel = SYNC_SOURCE_EMPTY,
                tier = LegadoSyncTier.EMPTY,
            )
        }

        // Tier C: Root SQLite fallback (/data/data/<pkg>/databases/legado.db)
        val rootBooks = queryRootBookshelf(installedPkg)
        if (rootBooks != null) {
            return@withContext if (rootBooks.isNotEmpty()) {
                onLog("[Legado] Root SQLite ($installedPkg) 同步书架成功 (${rootBooks.size} 本)")
                LegadoShelfResult(
                    installedPackage = installedPkg,
                    books = rootBooks,
                    sourceLabel = SYNC_SOURCE_ROOT_SQLITE,
                    tier = LegadoSyncTier.ROOT_SQLITE,
                )
            } else {
                LegadoShelfResult(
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
     * Loads the chapter table of contents for [book] via Tier A -> Tier B -> Tier C.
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

        // Tier C: Root SQLite
        queryRootChapterList(pkg, book.bookUrl).orEmpty()
    }

    /**
     * Loads the plain body text of [chapterIndex] for [book] via:
     * Tier A (`format=semantic` with plain-string fallback) -> Tier B (ReaderProvider) -> Tier C (`.nb` cache).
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
        val providerParsed = providerRaw?.let { parseContentReturnData(it) }
        if (!providerParsed.isNullOrBlank()) {
            return@withContext providerParsed
        }

        // Tier C: Root `.nb` cache fallback
        val resolvedTitle = chapterTitle.ifBlank {
            if (chapterIndex == book.durChapterIndex) book.durChapterTitle else ""
        }
        if (resolvedTitle.isNotBlank()) {
            val cached = readCachedNbFile(pkg, book, chapterIndex, resolvedTitle)
            if (!cached.isNullOrBlank()) {
                return@withContext normalizeChapterBody(cached)
            }
        }
        null
    }

    /**
     * Writes reading progress back to Legado:
     * 1. Tier A: `POST /saveBookProgress` (updates DB AND live `ReadBook.webBookProgress`).
     * 2. Tier C fallback: Root SQLite `UPDATE books SET ... WHERE bookUrl=...`.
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

        // Tier A: WebService POST /saveBookProgress
        if (isWebServiceReachable()) {
            val payload = buildSaveProgressJson(book, chapterIndex, utf16Pos, safeTitle, timeMs)
            val resp = httpPostJson("$webBaseUrl/saveBookProgress", payload)
            val ok = resp != null && runCatching { JSONObject(resp).optBoolean("isSuccess", false) }.getOrDefault(false)
            if (ok) {
                onLog("[Legado] 进度已回写 WebService: ${book.name} #${chapterIndex + 1} pos=$utf16Pos")
                return@withContext true
            }
        }

        // Tier C: Root SQLite UPDATE fallback
        val pkg = installedPkg ?: detectInstalledPackage() ?: return@withContext false
        val okRoot = writeRootProgress(pkg, book.bookUrl, chapterIndex, utf16Pos, safeTitle, timeMs)
        if (okRoot) {
            onLog("[Legado] 进度已回写 Root SQLite: ${book.name} #${chapterIndex + 1} pos=$utf16Pos")
        }
        okRoot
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

    private fun queryProviderResultColumn(uri: Uri): String? = runCatching {
        context.contentResolver.query(uri, null, null, null, null)?.use { cursor ->
            if (!cursor.moveToFirst()) return@use null
            val colIdx = cursor.getColumnIndex("result").takeIf { it >= 0 } ?: 0
            cursor.getString(colIdx)
        }
    }.getOrNull()

    // -------------------------------------------------------------------------
    // Tier C — Root SQLite snapshot & `.nb` cache helpers
    // -------------------------------------------------------------------------

    private fun <T> withRootDatabaseSnapshot(pkg: String, block: (SQLiteDatabase) -> T): T? {
        if (pkg !in RootPowerController.LEGADO_PACKAGES) return null
        val snapshotDir = File(context.cacheDir, "legado_db_snap").apply { mkdirs() }
        val snapDb = File(snapshotDir, "legado_${System.nanoTime()}.db")
        val snapWal = File("${snapDb.absolutePath}-wal")
        val snapShm = File("${snapDb.absolutePath}-shm")
        val srcDb = "/data/data/$pkg/databases/legado.db"
        val uid = Process.myUid()

        val copyCmd = buildString {
            append("cp -f '$srcDb' '${snapDb.absolutePath}' || exit 1; ")
            append("[ -f '${srcDb}-wal' ] && cp -f '${srcDb}-wal' '${snapWal.absolutePath}'; ")
            append("[ -f '${srcDb}-shm' ] && cp -f '${srcDb}-shm' '${snapShm.absolutePath}'; ")
            append("chown $uid:$uid '${snapDb.absolutePath}' && chmod 600 '${snapDb.absolutePath}'; ")
            append("[ -f '${snapWal.absolutePath}' ] && chown $uid:$uid '${snapWal.absolutePath}' && chmod 600 '${snapWal.absolutePath}'; ")
            append("[ -f '${snapShm.absolutePath}' ] && chown $uid:$uid '${snapShm.absolutePath}' && chmod 600 '${snapShm.absolutePath}'; ")
            append("exit 0")
        }

        return try {
            if (execSuExitCode(copyCmd, timeoutSec = 4) != 0 || !snapDb.exists()) {
                return null
            }
            // Open temp snapshot RW so SQLite can cleanly replay any copied -wal journal without touching Legado's live DB.
            val db = SQLiteDatabase.openDatabase(
                snapDb.absolutePath,
                null,
                SQLiteDatabase.OPEN_READWRITE,
            )
            db.use(block)
        } catch (_: Throwable) {
            null
        } finally {
            snapDb.delete()
            snapWal.delete()
            snapShm.delete()
        }
    }

    private fun queryRootBookshelf(pkg: String): List<LegadoBook>? = withRootDatabaseSnapshot(pkg) { db ->
        val list = mutableListOf<LegadoBook>()
        val sql = """
            SELECT bookUrl, name, author, durChapterIndex, durChapterPos,
                   durChapterTitle, durChapterTime, totalChapterNum,
                   origin, originName, charset, type
            FROM books
            WHERE (type & $NON_TEXT_BOOK_TYPE_MASK) = 0
            ORDER BY durChapterTime DESC
        """.trimIndent()
        db.rawQuery(sql, null).use { c ->
            while (c.moveToNext()) {
                val url = c.getString(0)?.trim().orEmpty()
                if (url.isEmpty()) continue
                list.add(
                    LegadoBook(
                        bookUrl = url,
                        name = c.getString(1)?.ifBlank { "未命名书籍" } ?: "未命名书籍",
                        author = c.getString(2).orEmpty(),
                        durChapterIndex = c.getInt(3).coerceAtLeast(0),
                        durChapterPos = c.getInt(4).coerceAtLeast(0),
                        durChapterTitle = c.getString(5).orEmpty(),
                        durChapterTime = c.getLong(6),
                        totalChapterNum = c.getInt(7).coerceAtLeast(0),
                        origin = c.getString(8).orEmpty(),
                        originName = c.getString(9).orEmpty(),
                        charset = c.getString(10)?.ifBlank { "UTF-8" } ?: "UTF-8",
                        type = c.getInt(11),
                    ),
                )
            }
        }
        list
    }

    private fun queryRootChapterList(pkg: String, bookUrl: String): List<LegadoChapter>? =
        withRootDatabaseSnapshot(pkg) { db ->
            val list = mutableListOf<LegadoChapter>()
            val sql = """
                SELECT "index", title, url
                FROM chapters
                WHERE bookUrl = ?
                ORDER BY "index" ASC
            """.trimIndent()
            db.rawQuery(sql, arrayOf(bookUrl)).use { c ->
                while (c.moveToNext()) {
                    val idx = c.getInt(0).coerceAtLeast(0)
                    val title = c.getString(1)?.ifBlank { "第 ${idx + 1} 章" } ?: "第 ${idx + 1} 章"
                    val url = c.getString(2).orEmpty()
                    list.add(LegadoChapter(index = idx, title = title, url = url))
                }
            }
            list
        }

    private fun readCachedNbFile(
        pkg: String,
        book: LegadoBook,
        chapterIndex: Int,
        chapterTitle: String,
    ): String? {
        val candidates = buildChapterCachePaths(pkg, book.name, book.bookUrl, chapterIndex, chapterTitle)
        for (path in candidates) {
            val direct = runCatching {
                val f = File(path)
                if (f.isFile && f.canRead()) f.readBytes() else null
            }.getOrNull()
            val rawBytes = direct ?: execSuReadBytes(
                "[ -f '${shellSingleQuote(path)}' ] && cat '${shellSingleQuote(path)}'",
                timeoutSec = 4,
            )
            if (rawBytes != null && rawBytes.isNotEmpty()) {
                val decoded = decodeBookBytes(rawBytes, book.charset)
                if (decoded.isNotBlank()) return decoded
            }
        }
        return null
    }

    private fun writeRootProgress(
        pkg: String,
        bookUrl: String,
        chapterIndex: Int,
        utf16Pos: Int,
        chapterTitle: String,
        timeMs: Long,
    ): Boolean {
        if (pkg !in RootPowerController.LEGADO_PACKAGES) return false
        val sql = buildRootProgressUpdateSql(bookUrl, chapterIndex, utf16Pos, chapterTitle, timeMs)
        val dbPath = "/data/data/$pkg/databases/legado.db"
        val runner = "for b in sqlite3 /system/bin/sqlite3 /system/xbin/sqlite3 /data/local/tmp/sqlite3; do " +
            "if command -v \$b >/dev/null 2>&1 || [ -x \$b ]; then exec \$b '$dbPath'; fi; done; exit 127"
        return runCatching {
            val proc = ProcessBuilder("su", "-c", runner)
                .redirectErrorStream(true)
                .start()
            proc.outputStream.use { out ->
                out.write(sql.toByteArray(Charsets.UTF_8))
                out.write('\n'.code)
                out.flush()
            }
            if (!proc.waitFor(5, TimeUnit.SECONDS)) {
                proc.destroyForcibly()
                return@runCatching false
            }
            proc.exitValue() == 0
        }.getOrDefault(false)
    }

    private fun decodeBookBytes(raw: ByteArray, preferredCharset: String): String {
        val utf8Decoder = Charsets.UTF_8.newDecoder()
            .onMalformedInput(CodingErrorAction.REPORT)
            .onUnmappableCharacter(CodingErrorAction.REPORT)
        return runCatching {
            utf8Decoder.decode(ByteBuffer.wrap(raw)).toString()
        }.getOrElse {
            runCatching {
                if (preferredCharset.isNotBlank() && !preferredCharset.equals("UTF-8", ignoreCase = true)) {
                    String(raw, Charset.forName(preferredCharset))
                } else {
                    String(raw, Charset.forName("GB18030"))
                }
            }.getOrElse {
                String(raw, Charsets.UTF_8)
            }
        }
    }

    private fun execSuExitCode(command: String, timeoutSec: Long): Int = runCatching {
        val proc = ProcessBuilder("su", "-c", command)
            .redirectErrorStream(true)
            .start()
        if (!proc.waitFor(timeoutSec, TimeUnit.SECONDS)) {
            proc.destroyForcibly()
            return -1
        }
        proc.exitValue()
    }.getOrDefault(-1)

    private fun execSuReadBytes(command: String, timeoutSec: Long): ByteArray? = runCatching {
        val proc = ProcessBuilder("su", "-c", command)
            .redirectErrorStream(false)
            .start()
        val bytes = proc.inputStream.use { it.readBytes() }
        if (!proc.waitFor(timeoutSec, TimeUnit.SECONDS)) {
            proc.destroyForcibly()
            return null
        }
        if (proc.exitValue() == 0 && bytes.isNotEmpty()) bytes else null
    }.getOrNull()
}
